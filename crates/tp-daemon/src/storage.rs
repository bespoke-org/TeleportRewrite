//! Paths, the daemon directory lock and on-disk representations.
use crate::DaemonConfig;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::NodeId;
use tp_subs::ParsedNode;

impl DaemonConfig {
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
    let dir = File::open(path).map_err(|e| file_error(path, e))?;
    match dir.try_lock() {
        Ok(()) => Ok(dir),
        Err(fs::TryLockError::WouldBlock) => Err(tp_contract::error::conflict(format!(
            "Another daemon is using {}",
            path.display()
        ))),
        Err(fs::TryLockError::Error(e)) => Err(file_error(path, e)),
    }
}

/// Keep the first occurrence of each ID and report only what this request inserted.
pub(crate) fn merge_imported(
    mut existing: Vec<ParsedNode>,
    parsed: Vec<ParsedNode>,
) -> Result<(Vec<ParsedNode>, Vec<NodeId>), ErrorBody> {
    let mut seen: std::collections::HashMap<_, _> = existing
        .iter()
        .enumerate()
        .map(|(index, node)| (node.id.clone(), index))
        .collect();
    let mut ids = Vec::new();
    for node in parsed {
        if let Some(&index) = seen.get(&node.id) {
            if existing[index].dns != node.dns {
                return Err(tp_contract::error::conflict(
                    "A saved portal has different DNS settings. Remove it before importing the replacement. No portals were added.",
                ));
            }
        } else {
            seen.insert(node.id.clone(), existing.len());
            ids.push(node.id.clone());
            existing.push(node);
        }
    }
    Ok((existing, ids))
}

pub(super) async fn read_records<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Vec<T>, ErrorBody> {
    Ok(read_json(path).await?.unwrap_or_default())
}

/// Only a missing file means there is no saved data. Never overwrite an unreadable record.
pub(super) async fn read_json<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, ErrorBody> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(file_error(path, error)),
    };
    // A decoding error can include the provider's raw data.
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| file_error(path, "Invalid saved data"))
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
    fn new_state_is_private_and_xray_replacement_is_atomic() {
        use std::os::unix::fs::MetadataExt;

        let mut config = crate::helper::tests::daemon_config("private");
        let root = config.state_dir.clone();
        config.state_dir = root.join("state");
        let dir = lock_directory(&config.state_dir).unwrap();
        assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);

        let path = config.active_config_path();
        config.write_xray_config("original").unwrap();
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
        let (merged, added) =
            merge_imported(vec![parsed("keep.example.com")], vec![node.clone()]).unwrap();
        assert_eq!(added, std::slice::from_ref(&node.id));
        assert_eq!(merged.len(), 2, "previous imports must survive");

        // Importing an existing ID again does not duplicate it or count as an addition.
        let (again, added_again) = merge_imported(merged, vec![node.clone()]).unwrap();
        assert!(added_again.is_empty());
        assert_eq!(again.len(), 2);
        assert!(again.iter().any(|n| n.id == node.id));
        let one = parsed("one.example");
        let two = parsed("two.example");
        let (_, batch) =
            merge_imported(again, vec![two.clone(), node, one.clone(), two.clone()]).unwrap();
        assert_eq!(batch, [two.id, one.id]);
    }

    #[test]
    fn manual_import_rejects_dns_changes_including_legacy_records() {
        let old = parsed("portal.test");
        let mut new = old.clone();
        new.dns = Some(
            serde_json::from_value(serde_json::json!({
                "servers":["https://one.test/private","https://two.test/b"]
            }))
            .unwrap(),
        );
        for (saved, incoming) in [(&old, &new), (&new, &old)] {
            let error = merge_imported(
                vec![saved.clone()],
                vec![parsed("other.test"), incoming.clone()],
            )
            .unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
            assert!(!format!("{error:?}").contains("private"));
        }
        assert!(merge_imported(vec![new.clone()], vec![new])
            .unwrap()
            .1
            .is_empty());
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
