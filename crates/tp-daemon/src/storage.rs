//! Paths, the daemon directory lock and on-disk representations.
use crate::DaemonConfig;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::NodeId;
use tp_subs::ParsedNode;

impl DaemonConfig {
    /// Prefer the XDG data directory, then HOME, then the temporary directory. A working-directory
    /// default would change with the launch location.
    pub fn default_state_dir() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("teleport");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home).join(".local/share/teleport");
            }
        }
        std::env::temp_dir().join("teleport")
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
        tp_settings::write_private(&path, json.as_bytes()).map_err(|e| file_error(&path, e))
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
    // SAFETY: dir owns the descriptor until the lock is released by closing the file.
    if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(dir);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        return Err(tp_contract::error::conflict(format!(
            "Another daemon is using {}",
            path.display()
        )));
    }
    Err(file_error(path, error))
}

/// Existing custom directories may also contain unrelated data. Only the default directory
/// belongs to Teleport, but the daemon owns the same state files in either location.
pub(crate) fn protect_state(config: &DaemonConfig, dir: &File) -> io::Result<()> {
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
    if path == DaemonConfig::default_state_dir() {
        if metadata.mode() & 0o777 != 0o700 {
            dir.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    } else if metadata.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "Choose a state directory only you can write to",
        ));
    }

    let subscription = config.subscription_file.metadata().ok();
    let mut result = Ok(());
    for entry in fs::read_dir(path)? {
        // A failure on one file should not leave the other credentials exposed.
        if let Err(error) = entry.and_then(|e| protect_file(e, uid, subscription.as_ref())) {
            result = Err(error);
        }
    }
    result
}

fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn protect_file(
    entry: fs::DirEntry,
    uid: u32,
    subscription: Option<&fs::Metadata>,
) -> io::Result<()> {
    let name = entry.file_name();
    let Some(name) = name.to_str() else {
        return Ok(());
    };
    if !matches!(
        name,
        "settings.json"
            | "xray.json"
            | "subscriptions.json"
            | "imported-nodes.json"
            | "tun-session.json"
            | "subscriptions.json.tmp"
            | "imported-nodes.json.tmp"
            | "tun-session.json.tmp"
    ) && !old_settings_temp(name)
    {
        return Ok(());
    }
    let needs_protection = |m: &fs::Metadata| {
        m.is_file()
            && m.uid() == uid
            && m.nlink() == 1
            && m.mode() & 0o077 != 0
            && !subscription.is_some_and(|s| same_file(s, m))
    };
    let original = entry.metadata()?;
    if !needs_protection(&original) {
        return Ok(());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(entry.path())?;
    let metadata = file.metadata()?;
    if same_file(&original, &metadata) && needs_protection(&metadata) {
        file.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o600))?;
    }
    Ok(())
}

fn old_settings_temp(name: &str) -> bool {
    name.strip_prefix("settings.json.")
        .and_then(|s| s.strip_suffix(".tmp"))
        .and_then(|s| s.split_once('.'))
        .is_some_and(|(pid, seq)| pid.parse::<u32>().is_ok() && seq.parse::<u64>().is_ok())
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
    tp_settings::write_private(path, &bytes).map_err(|e| file_error(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_directory_keeps_its_mode_and_writes_replace_private_files() {
        let config = crate::helper::tests::daemon_config("private");
        let dir = &config.state_dir;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        let lock = lock_directory(dir).unwrap();
        let path = config.active_config_path();
        fs::write(&path, "original").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let stale = dir.join("subscriptions.json.tmp");
        fs::write(&stale, "old token").unwrap();
        fs::set_permissions(&stale, fs::Permissions::from_mode(0o644)).unwrap();
        protect_state(&config, &lock).unwrap();
        assert_eq!(lock.metadata().unwrap().mode() & 0o777, 0o755);
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        let old = File::open(&path).unwrap();
        config.write_xray_config("replacement").unwrap();
        assert_eq!(std::io::read_to_string(old).unwrap(), "original");
        assert_eq!(fs::read_to_string(&path).unwrap(), "replacement");
        write_json(&config.subscriptions_path(), &["new token"]).unwrap();
        assert_eq!(fs::read_to_string(stale).unwrap(), "old token");
        tp_settings::save(&config.settings_path(), &Default::default()).unwrap();
        for file in [path, config.subscriptions_path(), config.settings_path()] {
            assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn migration_leaves_linked_directories_and_subscription_aliases_alone() {
        use std::os::unix::fs::symlink;

        let mut config = crate::helper::tests::daemon_config("aliases");
        let root = config.state_dir.clone();
        let dir = root.join("state");
        let lock = lock_directory(&dir).unwrap();
        let source = dir.join("subscriptions.json.tmp");
        fs::write(&source, "local feed").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&dir, root.join("alias")).unwrap();
        config.state_dir = root.join("alias/.");
        assert!(protect_state(&config, &lock).is_err());
        assert_eq!(source.metadata().unwrap().mode() & 0o777, 0o644);

        config.state_dir = dir;
        symlink(&source, &config.subscription_file).unwrap();
        protect_state(&config, &lock).unwrap();
        assert_eq!(source.metadata().unwrap().mode() & 0o777, 0o644);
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
