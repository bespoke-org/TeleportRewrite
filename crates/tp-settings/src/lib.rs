//! tp-settings stores settings in one atomically replaced file.
//!
//! Storage rules:
//!
//! 1. Settings fit in an editable JSON file without a database or schema migrations.
//! 2. Write to a temporary file in the same directory and rename it, so concurrent readers never see
//!    partial JSON.
//! 3. Default settings apply only to a missing file. For permission errors, invalid UTF-8, malformed
//!    JSON or wrong field types, return a concrete ErrorBody rather than silently clearing the
//!    user's settings (I3).

use std::io::{self, Write};
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tp_contract::error::{bad_request, internal, ErrorBody, ErrorCode};
use tp_contract::model::{
    LocalKind, LocalRule, LogLevel, NodeId, Route, SettingsPatch, SettingsView,
};

/// On disk, local rules share the atomic settings file. IPC exposes them through GetRouting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub kill_switch: bool,
    pub socks_listen: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_node: Option<NodeId>,
    pub log_level: LogLevel,
    #[serde(default, deserialize_with = "read_local_rules")]
    pub local_rules: Vec<LocalRule>,
}

// Migrate saved domain rules on the next settings write, not in the IPC decoder.
fn read_local_rules<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Vec<LocalRule>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged, deny_unknown_fields)]
    enum SavedRule {
        Current(LocalRule),
        Domain {
            domain: String,
            include_subdomains: bool,
            route: Route,
        },
    }
    Ok(Vec::<SavedRule>::deserialize(de)?
        .into_iter()
        .map(|rule| match rule {
            SavedRule::Current(rule) => rule,
            SavedRule::Domain {
                domain,
                include_subdomains,
                route,
            } => LocalRule {
                target: domain,
                kind: if include_subdomains {
                    LocalKind::Subdomains
                } else {
                    LocalKind::Exact
                },
                route,
            },
        })
        .collect())
}

impl Default for Settings {
    fn default() -> Self {
        let view = SettingsView::default();
        Self {
            kill_switch: view.kill_switch,
            socks_listen: view.socks_listen,
            selected_node: view.selected_node,
            log_level: view.log_level,
            local_rules: Vec::new(),
        }
    }
}

impl Settings {
    /// Build an IPC response directly from the stored values.
    pub fn view(&self) -> SettingsView {
        SettingsView {
            kill_switch: self.kill_switch,
            socks_listen: self.socks_listen.clone(),
            selected_node: self.selected_node.clone(),
            log_level: self.log_level,
        }
    }

    /// Patch settings as specified by SettingsPatch: None leaves a field untouched.
    pub fn apply_patch(&mut self, patch: &SettingsPatch) {
        if let Some(v) = patch.kill_switch {
            self.kill_switch = v;
        }
        if let Some(v) = &patch.socks_listen {
            self.socks_listen = v.clone();
        }
        if let Some(v) = &patch.selected_node {
            self.selected_node = Some(v.clone());
        }
        if let Some(v) = patch.log_level {
            self.log_level = v;
        }
    }
}

/// Read settings.
///
/// An absent file returns first-run defaults. Propagate every other failure without constructing defaults.
pub fn load(path: &Path) -> Result<Settings, ErrorBody> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(err) => {
            return Err(io_error("Failed to read settings file", path, &err));
        }
    };

    let text = String::from_utf8(bytes).map_err(|err| {
        bad_request("Settings file is not UTF-8").with_detail(detail(path, err.to_string()))
    })?;

    serde_json::from_str::<Settings>(&text).map_err(|err| {
        bad_request("Settings file is not valid JSON; existing settings were preserved")
            .with_detail(detail(path, err.to_string()))
    })
}

/// Write a temporary file in the same directory and rename it over the target.
///
/// The files must share a filesystem for an atomic rename.
pub fn save(path: &Path, settings: &Settings) -> Result<(), ErrorBody> {
    // Validate the listen address before saving so the user sees the offending value at the point of
    // configuration.
    settings
        .socks_listen
        .trim()
        .parse::<SocketAddr>()
        .map_err(|err| {
            bad_request("socks_listen is not a valid host:port address").with_detail(
                serde_json::json!({
                    "path": path.to_string_lossy(),
                    "socks_listen": settings.socks_listen,
                    "reason": err.to_string(),
                }),
            )
        })?;

    let bytes = serde_json::to_vec_pretty(settings)
        .map_err(|err| internal(format!("Failed to serialize settings: {err}")))?;
    write_private(path, |file| file.write_all(&bytes))
        .map_err(|err| io_error("Failed to save settings file", path, &err))
}

/// Replace a daemon state file without exposing partial contents or reusing an old inode.
pub fn write_private(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    // Exclusive creation also handles concurrent writers and leftovers from interrupted writes.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut attempt = 0;
    let (tmp, mut file) = loop {
        let tmp = path.with_extension(format!("teleport-{attempt}.tmp"));
        match options.open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
            Err(err) => return Err(err),
        }
    };
    let result = write(&mut file).and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

fn io_error(message: &str, path: &Path, err: &std::io::Error) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, format!("{message}: {err}")).with_detail(
        serde_json::json!({ "path": path.to_string_lossy(), "kind": format!("{:?}", err.kind()) }),
    )
}

fn detail(path: &Path, reason: String) -> serde_json::Value {
    serde_json::json!({ "path": path.to_string_lossy(), "reason": reason })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tp-settings-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temporary directory");
        dir
    }

    #[test]
    fn missing_file_means_first_run_defaults() {
        let dir = tmp_dir("missing");
        let settings =
            load(&dir.join("settings.json")).expect("missing settings should yield defaults");
        assert_eq!(settings, Settings::default());
    }

    /// Corrupt files must never silently reset to defaults.
    #[test]
    fn corrupt_file_is_reported_and_never_reset_to_defaults() {
        let dir = tmp_dir("corrupt");
        let path = dir.join("settings.json");
        std::fs::write(&path, b"{\"socks_listen\": \"127.0.0.1:1080\"")
            .expect("write corrupt file");

        let err = load(&path).expect_err("truncated JSON must fail");
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{err:?}");
        assert!(err.message.contains("not valid JSON"), "{err:?}");
        let detail = err.detail.expect("error must include path and cause");
        assert_eq!(detail["path"], serde_json::json!(path.to_string_lossy()));
        assert!(detail["reason"].as_str().is_some_and(|r| !r.is_empty()));

        // The original file remains untouched instead of being rewritten as valid JSON.
        assert_eq!(
            std::fs::read(&path).expect("read back"),
            b"{\"socks_listen\": \"127.0.0.1:1080\""
        );
    }

    /// A field of the wrong type also makes the file unreadable.
    #[test]
    fn wrong_typed_field_is_an_error() {
        let dir = tmp_dir("typed");
        let path = dir.join("settings.json");
        std::fs::write(&path, br#"{"socks_listen": 1080, "log_level": "info"}"#)
            .expect("write file");
        let err = load(&path).expect_err("wrong field type must fail");
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{err:?}");
    }

    #[test]
    fn only_missing_local_rules_default_to_empty() {
        let path = tmp_dir("local").join("settings.json");
        let mut json = serde_json::json!({"socks_listen":"127.0.0.1:2080", "log_level":"info"});
        std::fs::write(&path, json.to_string()).unwrap();
        assert!(load(&path).unwrap().local_rules.is_empty());

        for invalid in [
            serde_json::Value::Null,
            serde_json::json!([{"domain":"example.test"}]),
        ] {
            json["local_rules"] = invalid;
            let original = json.to_string();
            std::fs::write(&path, &original).unwrap();
            assert_eq!(load(&path).unwrap_err().code, ErrorCode::InvalidRequest);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
    }

    #[test]
    fn saved_domain_rules_keep_their_scope_route_and_order() {
        let path = tmp_dir("upgrade").join("settings.json");
        let original = serde_json::json!({
            "socks_listen": "127.0.0.1:2080", "log_level": "info", "kill_switch": true,
            "local_rules": [
                {"domain":"a.test","include_subdomains":true,"route":"block"},
                {"domain":"a.test","include_subdomains":false,"route":"selected_proxy"}
            ]
        })
        .to_string();
        std::fs::write(&path, &original).unwrap();
        let mut settings = load(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(settings.kill_switch);
        assert_eq!(
            settings.local_rules,
            [
                LocalRule {
                    target: "a.test".into(),
                    kind: LocalKind::Subdomains,
                    route: Route::Block
                },
                LocalRule {
                    target: "a.test".into(),
                    kind: LocalKind::Exact,
                    route: Route::SelectedProxy
                },
            ]
        );
        settings.local_rules.push(LocalRule {
            target: "private".into(),
            kind: LocalKind::Geoip,
            route: Route::Direct,
        });
        save(&path, &settings).unwrap();
        assert_eq!(load(&path).unwrap(), settings);
        assert!(!std::fs::read_to_string(&path)
            .unwrap()
            .contains("include_subdomains"));
    }

    #[test]
    fn valid_file_round_trips_without_loss() {
        let dir = tmp_dir("roundtrip");
        let path = dir.join("settings.json");
        let settings = Settings {
            kill_switch: true,
            socks_listen: "127.0.0.1:2080".into(),
            selected_node: Some(NodeId::new("aGVsbG8")),
            log_level: LogLevel::Debug,
            local_rules: vec![LocalRule {
                target: "example.test".into(),
                kind: LocalKind::Subdomains,
                route: tp_contract::model::Route::Block,
            }],
        };
        save(&path, &settings).expect("save");
        assert_eq!(load(&path).expect("read back"), settings);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn failed_write_discards_private_partial_file_and_keeps_original() {
        let dir = tmp_dir("partial");
        let path = dir.join("xray.json");
        std::fs::write(&path, b"complete").unwrap();
        let result = write_private(&path, |file| {
            assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
            file.write_all(b"partial")?;
            Err(io::Error::other("simulated write failure"))
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"complete");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_refuses_an_unusable_listen_address() {
        let dir = tmp_dir("badaddr");
        let path = dir.join("settings.json");
        let settings = Settings {
            kill_switch: true,
            socks_listen: "not-an-address".into(),
            ..Default::default()
        };
        let err = save(&path, &settings).expect_err("invalid address must be rejected");
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{err:?}");
        assert!(!path.exists(), "rejection must not leave a partial file");
    }

    #[test]
    fn patch_only_touches_given_fields() {
        let mut settings = Settings {
            selected_node: Some(NodeId::new("keep-me")),
            ..Default::default()
        };
        let patch = SettingsPatch {
            log_level: Some(LogLevel::Warn),
            ..Default::default()
        };
        settings.apply_patch(&patch);
        assert_eq!(settings.log_level, LogLevel::Warn);
        assert_eq!(settings.selected_node, Some(NodeId::new("keep-me")));
    }

    #[test]
    fn view_matches_persisted_fields() {
        let settings = Settings::default();
        let view = settings.view();
        assert_eq!(view.socks_listen, settings.socks_listen);
        assert_eq!(view.selected_node, settings.selected_node);
        assert_eq!(view.log_level, settings.log_level);
    }
}
