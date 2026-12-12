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
    // TODO: Write xray.json and imported-nodes.json atomically with mode 0600 in a private state directory.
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
}

impl From<&tp_subs::ParsedNode> for StoredNode {
    fn from(node: &tp_subs::ParsedNode) -> Self {
        Self {
            id: node.id.as_str().to_string(),
            name: node.name.clone(),
            protocol: node.protocol.clone(),
            endpoint: node.endpoint.clone(),
            outbound: node.outbound.clone(),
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
        }
    }
}

/// Merge by node ID, keeping the first occurrence, and return the merged list and number of
/// additions. Pure for unit tests.
pub(crate) fn merge_imported(
    existing: Vec<StoredNode>,
    parsed: Vec<tp_subs::ParsedNode>,
) -> (Vec<StoredNode>, usize) {
    let mut seen: std::collections::HashSet<String> =
        existing.iter().map(|node| node.id.clone()).collect();
    let mut merged = existing;
    let mut added = 0usize;
    for node in parsed {
        if seen.insert(node.id.as_str().to_string()) {
            merged.push(StoredNode::from(&node));
            added += 1;
        }
    }
    (merged, added)
}

/// Read manual imports. A missing file is normal on first startup. A corrupt file starts empty and
/// logs an error without preventing startup.
pub(crate) async fn read_imported_nodes(path: &Path) -> Vec<StoredNode> {
    match tokio::fs::read(path).await {
        Ok(bytes) => match serde_json::from_slice::<Vec<StoredNode>>(&bytes) {
            Ok(nodes) => nodes,
            Err(error) => {
                tracing::error!(
                    error = %error,
                    path = %path.display(),
                    "Manual node file is corrupt. Starting with an empty manual list. Importing again will overwrite the file."
                );
                Vec::new()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            tracing::error!(error = %error, path = %path.display(), "Could not read manual node file");
            Vec::new()
        }
    }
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
    file.write_all(&bytes).map_err(|e| file_error(&tmp, e))?;
    fs::rename(&tmp, path).map_err(|e| file_error(path, e))
}

/// Write to a temporary file and rename atomically so a crash cannot leave partial JSON.
pub(crate) async fn save_imported_nodes(
    path: &Path,
    nodes: &[StoredNode],
) -> Result<(), ErrorBody> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|error| {
            ErrorBody::new(
                ErrorCode::Io,
                format!(
                    "Could not create state directory {}: {error}",
                    dir.display()
                ),
            )
        })?;
    }
    let body = serde_json::to_vec_pretty(nodes).map_err(|error| {
        ErrorBody::new(
            ErrorCode::Internal,
            format!("Could not serialize imported nodes: {error}"),
        )
    })?;
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, &body).await.map_err(|error| {
        ErrorBody::new(
            ErrorCode::Io,
            format!("Could not write {}: {error}", tmp.display()),
        )
    })?;
    tokio::fs::rename(&tmp, path).await.map_err(|error| {
        ErrorBody::new(
            ErrorCode::Io,
            format!("Could not atomically replace {}: {error}", path.display()),
        )
    })?;
    Ok(())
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
        assert_eq!(added, 1, "new node must count as an addition");
        assert_eq!(merged.len(), 2, "previous imports must survive");

        // Importing an existing ID again does not duplicate it or count as an addition.
        let (again, added_again) = merge_imported(merged, vec![node.clone()]);
        assert_eq!(
            added_again, 0,
            "repeat import must not count as an addition"
        );
        assert_eq!(again.len(), 2);
        assert!(again.iter().any(|n| n.id == node.id.as_str()));
    }

    #[test]
    fn stored_node_round_trips_through_parsed_node() {
        let node = parsed("roundtrip.example.com");
        let back = tp_subs::ParsedNode::from(StoredNode::from(&node));
        assert_eq!(back.id, node.id);
        assert_eq!(back.name, node.name);
        assert_eq!(back.protocol, node.protocol);
        assert_eq!(back.endpoint, node.endpoint);
        assert_eq!(back.outbound, node.outbound);
    }
}
