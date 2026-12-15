//! Paths, the daemon directory lock and on-disk representations.
use crate::DaemonConfig;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::NodeId;

impl DaemonConfig {
    pub fn settings_path(&self) -> PathBuf {
        self.state_dir.join("settings.json")
    }
    pub fn active_config_path(&self) -> PathBuf {
        self.state_dir.join("xray.json")
    }
    // TODO: Write xray.json atomically with mode 0600 in a private state directory.
    pub(crate) fn write_xray_config(&self, json: &str) -> Result<(), ErrorBody> {
        let path = self.active_config_path();
        // Bootstrap already created and locked the directory. Finish this small write in
        // the session task so a cancelled startup cannot overwrite the next node's config.
        fs::write(&path, json).map_err(|e| file_error(&path, e))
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
    fs::create_dir_all(path).map_err(|e| file_error(path, e))?;
    let dir = File::open(path).map_err(|e| file_error(path, e))?;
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

/// On-disk representation of a manually imported node.
/// ParsedNode is parser output and implements only Serialize. Declare stored fields explicitly so
/// the disk format can evolve independently.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct StoredNode {
    id: String,
    name: String,
    protocol: String,
    endpoint: String,
    outbound: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_link: Option<String>,
}

impl From<&tp_subs::ParsedNode> for StoredNode {
    fn from(node: &tp_subs::ParsedNode) -> Self {
        Self {
            id: node.id.as_str().to_string(),
            name: node.name.clone(),
            protocol: node.protocol.clone(),
            endpoint: node.endpoint.clone(),
            outbound: node.outbound.clone(),
            original_link: node.original_link.clone(),
        }
    }
}

impl From<StoredNode> for tp_subs::ParsedNode {
    fn from(node: StoredNode) -> Self {
        Self {
            id: NodeId::new(node.id),
            name: node.name,
            protocol: node.protocol,
            endpoint: node.endpoint,
            outbound: node.outbound,
            original_link: node.original_link,
        }
    }
}

/// Keep the first occurrence of each ID and report only what this request inserted.
pub(crate) fn merge_imported(
    mut existing: Vec<StoredNode>,
    parsed: Vec<tp_subs::ParsedNode>,
) -> (Vec<StoredNode>, Vec<NodeId>) {
    let mut positions: std::collections::HashMap<_, _> = existing
        .iter()
        .enumerate()
        .map(|(index, node)| (node.id.clone(), index))
        .collect();
    let mut ids = Vec::new();
    for node in parsed {
        if let Some(&index) = positions.get(node.id.as_str()) {
            // Older records lack the URI. IDs exclude credentials, so compare the outbound too.
            let saved = &mut existing[index];
            if saved.original_link.is_none() && saved.outbound == node.outbound {
                saved.original_link = node.original_link;
            }
        } else {
            positions.insert(node.id.to_string(), existing.len());
            existing.push(StoredNode::from(&node));
            ids.push(node.id);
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
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| {
        tp_contract::error::internal(format!("Could not encode {}: {e}", path.display()))
    })?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| file_error(&tmp, e))?;
    let result = file.write_all(&bytes).and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| file_error(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn stored(id: &str) -> StoredNode {
        StoredNode {
            id: id.to_string(),
            name: format!("node-{id}"),
            protocol: "vless".to_string(),
            endpoint: "a.example.com:443".to_string(),
            outbound: serde_json::json!({ "protocol": "vless" }),
            original_link: None,
        }
    }

    /// Build nodes with the production parser so fixture shapes stay current.
    fn parsed(host: &str) -> tp_subs::ParsedNode {
        let line = format!("vless://uuid-{host}@{host}:443?encryption=none&security=none#{host}");
        tp_subs::parse_links(&line)
            .expect("create test node")
            .remove(0)
    }

    #[test]
    fn merge_imported_keeps_existing_and_dedupes_by_id() {
        let node = parsed("new.example.com");
        let (merged, added) = merge_imported(vec![stored("keep")], vec![node.clone()]);
        assert_eq!(added, std::slice::from_ref(&node.id));
        assert_eq!(merged.len(), 2, "previous imports must survive");

        // Importing an existing ID again does not duplicate it or count as an addition.
        let (again, added_again) = merge_imported(merged, vec![node.clone()]);
        assert!(added_again.is_empty());
        assert_eq!(again.len(), 2);
        assert!(again.iter().any(|n| n.id == node.id.as_str()));
        let one = parsed("one.example");
        let two = parsed("two.example");
        let (_, batch) = merge_imported(again, vec![two.clone(), node, one.clone(), two.clone()]);
        assert_eq!(batch, [two.id, one.id]);
    }

    #[test]
    fn only_a_matching_import_restores_a_missing_link() {
        let link = "trojan://fake@manual.example:443?extra=%2B#Manual";
        let old = tp_subs::parse_links(link).unwrap();
        let data = serde_json::to_vec(&old).unwrap();
        let legacy = serde_json::from_slice(&data).unwrap();
        let wrong = tp_subs::parse_import(&link.replace("fake", "other")).unwrap();
        let (unchanged, ids) = merge_imported(legacy, wrong.nodes);
        assert!(ids.is_empty());
        assert_eq!(unchanged, [StoredNode::from(&old[0])]);

        let nodes = tp_subs::parse_import(link).unwrap().nodes;
        let (restored, ids) = merge_imported(unchanged, nodes.clone());
        assert!(ids.is_empty());
        let data = serde_json::to_vec(&restored).unwrap();
        let [saved]: [StoredNode; 1] = serde_json::from_slice(&data).unwrap();
        assert_eq!(tp_subs::ParsedNode::from(saved), nodes[0]);
    }
}
