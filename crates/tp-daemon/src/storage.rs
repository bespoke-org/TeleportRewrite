//! Paths, the daemon directory lock and on-disk representations.
use crate::DaemonConfig;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::NodeId;
use tp_subs::ParsedNode;

impl DaemonConfig {
    /// Prefer the XDG data directory, then HOME, then the temporary directory. A working-directory
    /// default would change with the launch location.
    pub fn default_state_dir() -> PathBuf {
        let env = |key| std::env::var(key).ok().filter(|v| !v.is_empty());
        env("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| env("HOME").map(|home| PathBuf::from(home).join(".local/share")))
            .unwrap_or_else(std::env::temp_dir)
            .join("teleport")
    }

    pub fn settings_path(&self) -> PathBuf {
        self.state_dir.join("settings.json")
    }
    pub fn active_config_path(&self) -> PathBuf {
        self.state_dir.join("xray.json")
    }
    pub(crate) fn write_xray_config(&self, json: &str) -> Result<(), ErrorBody> {
        let path = self.active_config_path();
        // Bootstrap already created and locked the directory. Finish this small write in
        // the session task so a cancelled startup cannot overwrite the next node's config.
        tp_settings::write_private(&path, |file| file.write_all(json.as_bytes()))
            .map_err(|e| file_error(&path, e))
    }

    /// File for manually imported nodes from Request::ImportNodes.
    /// Keep manual imports separate from subscription records so a bad source does not affect the
    /// other. The catalog distinguishes NodeSource::Subscription from NodeSource::Manual.
    pub fn imported_nodes_path(&self) -> PathBuf {
        self.state_dir.join("imported-nodes.json")
    }
    /// Subscription state contains full URL tokens. write_json writes it with mode 0600.
    pub fn subscriptions_path(&self) -> PathBuf {
        self.state_dir.join("subscriptions.json")
    }
}

/// Hold this descriptor for the daemon's lifetime so two daemons cannot use the same state.
pub(crate) fn lock_directory(path: &Path) -> Result<File, ErrorBody> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|e| file_error(path, e))?;
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(path)
        .map_err(|e| file_error(path, e))?;
    match dir.try_lock() {
        Ok(()) => Ok(dir),
        Err(fs::TryLockError::WouldBlock) => Err(tp_contract::error::conflict(format!(
            "Another daemon is using {}",
            path.display()
        ))),
        Err(fs::TryLockError::Error(e)) => Err(file_error(path, e)),
    }
}

/// Existing custom directories may also contain unrelated data. Only the default directory
/// belongs to Teleport, but the daemon owns the same state files in either location.
pub(crate) fn protect_state(
    config: &DaemonConfig,
    dir: &File,
    default_dir: &Path,
) -> io::Result<()> {
    let metadata = dir.metadata()?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if metadata.uid() != uid {
        return Err(io::Error::other("State directory belongs to another user"));
    }
    // A trailing slash or /. makes lstat follow the final symlink. Recheck the locked
    // directory after waiting for tunnel cleanup before changing any permissions.
    let path: PathBuf = config.state_dir.components().collect();
    let current = path.symlink_metadata()?;
    if !current.is_dir() || !same_file(&metadata, &current) {
        return Err(io::Error::other(
            "State directory is a symlink or changed during startup",
        ));
    }
    if path == default_dir {
        if metadata.mode() & 0o777 != 0o700 {
            dir.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    } else if metadata.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "Choose a state directory only you can write to",
        ));
    }

    // Only the old catalog and recovery writers left fixed temporary files. Don't
    // infer ownership of other files in a custom directory from their names.
    let subscription = config.subscription_file.metadata().ok();
    let mut result = Ok(());
    for name in [
        "xray.json",
        "subscriptions.json",
        "subscriptions.json.tmp",
        "imported-nodes.json",
        "imported-nodes.json.tmp",
        "settings.json",
        "tun-session.json",
        "tun-session.json.tmp",
    ] {
        if let Err(error) = protect_file(&path.join(name), uid, subscription.as_ref()) {
            if error.kind() != io::ErrorKind::NotFound {
                // Still protect the remaining files if one fails.
                result = Err(error);
            }
        }
    }
    result
}

fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn protect_file(path: &Path, uid: u32, subscription: Option<&fs::Metadata>) -> io::Result<()> {
    let needs_protection = |m: &fs::Metadata| {
        m.is_file()
            && m.uid() == uid
            && m.nlink() == 1
            && m.mode() & 0o077 != 0
            && !subscription.is_some_and(|s| same_file(s, m))
    };
    let original = path.symlink_metadata()?;
    if !needs_protection(&original) {
        return Ok(());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if same_file(&original, &metadata) && needs_protection(&metadata) {
        file.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o600))?;
    }
    Ok(())
}

/// Keep the first occurrence of each ID and report only what this request inserted.
pub(crate) fn merge_imported(
    mut existing: Vec<ParsedNode>,
    parsed: Vec<ParsedNode>,
) -> (Vec<ParsedNode>, Vec<NodeId>) {
    let mut seen: std::collections::HashSet<_> =
        existing.iter().map(|node| node.id.clone()).collect();
    let mut ids = Vec::new();
    for node in parsed {
        if seen.insert(node.id.clone()) {
            ids.push(node.id.clone());
            existing.push(node);
        }
    }
    (existing, ids)
}

/// Only a missing file means there is no saved data. Never overwrite an unreadable list.
pub(super) async fn read_records<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Vec<T>, ErrorBody> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(file_error(path, error)),
    };
    // A decoding error can include the provider's raw data.
    serde_json::from_slice(&bytes).map_err(|_| file_error(path, "Invalid saved portal data"))
}

pub(crate) fn file_error(path: &Path, error: impl std::fmt::Display) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, format!("{}: {error}", path.display()))
}

/// Replace a private JSON file atomically. The state directory lock serializes daemon processes.
pub(crate) fn write_json(
    path: &Path,
    value: &(impl serde::Serialize + ?Sized),
) -> Result<(), ErrorBody> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| {
        tp_contract::error::internal(format!("Could not encode {}: {e}", path.display()))
    })?;
    tp_settings::write_private(path, |file| file.write_all(&bytes)).map_err(|e| file_error(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_state_is_private_on_creation_and_upgrade() {
        let mut config = crate::helper::tests::daemon_config("upgrade");
        let root = config.state_dir.clone();
        let dir = root.join("teleport");
        config.state_dir = dir.clone();
        let lock = lock_directory(&dir).unwrap();
        assert_eq!(lock.metadata().unwrap().mode() & 0o777, 0o700);

        lock.set_permissions(fs::Permissions::from_mode(0o755))
            .unwrap();
        let files = [
            ("settings.json", 0o644, 0o600),
            ("subscriptions.json", 0o644, 0o600),
            ("imported-nodes.json", 0o644, 0o600),
            ("subscriptions.json.tmp", 0o644, 0o600),
            ("tun-session.json.tmp", 0o000, 0o000),
            ("subscription.txt", 0o644, 0o644),
        ];
        for (name, before, _) in files {
            fs::write(dir.join(name), "synthetic-token").unwrap();
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(before)).unwrap();
        }
        std::os::unix::fs::symlink("subscription.txt", dir.join("imported-nodes.json.tmp"))
            .unwrap();

        protect_state(&config, &lock, &dir).unwrap();
        assert_eq!(lock.metadata().unwrap().mode() & 0o777, 0o700);
        for (name, _, after) in files {
            let path = dir.join(name);
            assert_eq!(path.metadata().unwrap().mode() & 0o777, after, "{name}");
            if after != 0 {
                assert_eq!(fs::read_to_string(path).unwrap(), "synthetic-token");
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn custom_state_protects_only_daemon_files_and_replaces_xray_atomically() {
        use std::os::unix::fs::symlink;

        let mut config = crate::helper::tests::daemon_config("private");
        let root = config.state_dir.clone();
        let dir = root.join("state");
        let lock = lock_directory(&dir).unwrap();
        lock.set_permissions(fs::Permissions::from_mode(0o755))
            .unwrap();
        let path = dir.join("xray.json");
        fs::write(&path, "original").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&dir, root.join("alias")).unwrap();
        config.state_dir = root.join("alias/.");
        assert!(protect_state(&config, &lock, &root).is_err());
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o644);

        let source = dir.join("subscriptions.json.tmp");
        fs::write(&source, "local feed").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&source, &config.subscription_file).unwrap();
        config.state_dir = dir;
        protect_state(&config, &lock, &root).unwrap();
        assert_eq!(source.metadata().unwrap().mode() & 0o777, 0o644);
        assert_eq!(lock.metadata().unwrap().mode() & 0o777, 0o755);
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);

        let old = File::open(&path).unwrap();
        config.write_xray_config("replacement").unwrap();
        assert_eq!(std::io::read_to_string(old).unwrap(), "original");
        assert_eq!(fs::read_to_string(&path).unwrap(), "replacement");
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        fs::remove_dir_all(root).unwrap();
    }

    /// Build nodes with the production parser so fixture shapes stay current.
    fn parsed(host: &str) -> ParsedNode {
        let line = format!("vless://uuid-{host}@{host}:443?encryption=none&security=none#{host}");
        tp_subs::parse_links(&line)
            .expect("create test node")
            .remove(0)
    }

    #[test]
    fn merge_imported_keeps_existing_and_dedupes_by_id() {
        let node = parsed("new.example.com");
        let (merged, added) = merge_imported(vec![parsed("keep.example.com")], vec![node.clone()]);
        assert_eq!(added, std::slice::from_ref(&node.id));
        assert_eq!(merged.len(), 2, "previous imports must survive");

        // Importing an existing ID again does not duplicate it or count as an addition.
        let (again, added_again) = merge_imported(merged, vec![node.clone()]);
        assert!(added_again.is_empty());
        assert_eq!(again.len(), 2);
        assert!(again.iter().any(|n| n.id == node.id));
        let one = parsed("one.example");
        let two = parsed("two.example");
        let (_, batch) = merge_imported(again, vec![two.clone(), node, one.clone(), two.clone()]);
        assert_eq!(batch, [two.id, one.id]);
    }

    #[test]
    fn saved_nodes_keep_their_disk_format_with_or_without_a_link() {
        let mut record = serde_json::json!({
            "id": "test", "name": "Demo", "protocol": "trojan",
            "endpoint": "demo.example:443", "outbound": {"protocol": "trojan"}
        });
        for link in [None, Some("trojan://fake@demo.example:443#Demo")] {
            if let Some(link) = link {
                record["original_link"] = link.into();
            }
            let node: ParsedNode = serde_json::from_value(record.clone()).unwrap();
            assert_eq!(node.original_link.as_deref(), link);
            assert_eq!(serde_json::to_value(node).unwrap(), record);
        }
    }
}
