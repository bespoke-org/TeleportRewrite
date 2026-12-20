//! Separate from tun-session.json because a protected switch spans two tunnels.
//! Write ownership before sending a cancellable request. A lost reply is not proof
//! that the filter was installed or removed.

use crate::{helper::HelperClient, storage};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tp_contract::error::{conflict, internal, ErrorBody};
use tp_contract::model::KillSwitch;
use tp_helperproto::{Request, Response, SessionRef};

pub(crate) type Pins = BTreeMap<String, Vec<IpAddr>>;

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Record {
    owner: String,
    pins: Pins,
}

pub(super) struct Protection {
    pub state: KillSwitch,
    file: PathBuf,
    record: Record,
}

impl Protection {
    pub fn new(dir: &Path) -> Self {
        Self {
            state: KillSwitch::Off,
            file: dir.join("kill-switch.json"),
            record: Record::default(),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.state = if enabled {
            KillSwitch::Enabled
        } else {
            KillSwitch::Off
        };
    }

    pub async fn restore(&mut self, socket: &Path, enabled: bool) -> Result<(), ErrorBody> {
        if let Some(record) = storage::read_json(&self.file).await? {
            self.record = record;
            self.reconcile(socket).await;
        }
        if !self.state.requires_release() {
            self.set_enabled(enabled);
        }
        Ok(())
    }

    pub fn owner(&self) -> Option<String> {
        self.state
            .requires_release()
            .then(|| self.record.owner.clone())
    }

    pub fn pins(&self) -> Option<&Pins> {
        self.state.requires_release().then_some(&self.record.pins)
    }

    // A restart after saving the selection must be able to retry either portal
    // without direct DNS. arm() replaces these pins with the new portal alone.
    pub fn switch_pins(&self, pins: Pins) -> Pins {
        let mut merged = self.record.pins.clone();
        merged.extend(pins);
        merged
    }

    pub fn replace_pins(&mut self, pins: Pins) -> Result<Pins, ErrorBody> {
        if pins == self.record.pins {
            return Ok(pins);
        }
        let next = Record {
            owner: self.record.owner.clone(),
            pins,
        };
        storage::write_json(&self.file, &next)?;
        Ok(std::mem::replace(&mut self.record, next).pins)
    }

    pub async fn arm(
        &mut self,
        helper: &mut HelperClient,
        session: &SessionRef,
        peers: Vec<tp_contract::model::TunnelPeer>,
        pins: Pins,
    ) -> Result<(), ErrorBody> {
        if self.record.owner.is_empty() {
            self.record.owner = uuid::Uuid::new_v4().to_string();
        }
        self.record.pins = pins;
        storage::write_json(&self.file, &self.record)?;
        self.state = KillSwitch::Unknown;
        let request = Request::Protect {
            session: session.clone(),
            owner: self.record.owner.clone(),
            peers,
        };
        match tokio::time::timeout(Duration::from_secs(10), helper.exchange(request))
            .await
            .map_err(|_| conflict("Kill switch setup timed out"))??
        {
            Response::Ok => {
                self.state = KillSwitch::Armed;
                Ok(())
            }
            _ => Err(internal("Unexpected kill switch reply")),
        }
    }

    async fn request(&self, socket: &Path, request: Request) -> Result<Response, ErrorBody> {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (mut helper, _) = HelperClient::connect(socket).await?;
            helper.exchange(request).await
        })
        .await
        .map_err(|_| conflict("Kill switch helper timed out"))?
    }

    pub async fn reconcile(&mut self, socket: &Path) {
        let request = Request::CheckProtection {
            owner: self.record.owner.clone(),
        };
        self.state = KillSwitch::Unknown;
        match self.request(socket, request).await {
            Ok(Response::Protection { active: true }) => self.state = KillSwitch::Armed,
            Ok(Response::Protection { active: false }) => {
                // A failed removal leaves the record and status unknown for retry.
                let _ = self.clear();
            }
            _ => {}
        }
    }

    pub async fn release(&mut self, socket: &Path) -> Result<(), ErrorBody> {
        let request = Request::AllowDirect {
            owner: self.record.owner.clone(),
        };
        match self.request(socket, request).await? {
            Response::Ok => self.clear(),
            _ => Err(internal("Unexpected kill switch release reply")),
        }
    }

    fn clear(&mut self) -> Result<(), ErrorBody> {
        std::fs::remove_file(&self.file).map_err(|e| storage::file_error(&self.file, e))?;
        self.record = Record::default();
        self.state = KillSwitch::Enabled;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helper::tests::{
        accept_status, daemon_config, read_request_frame, write_response_frame,
    };
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn restart_checks_the_owner_and_never_assumes_a_saved_file_means_blocked() {
        let config = daemon_config("ks-restart");
        let dir = &config.state_dir;
        let file = dir.join("kill-switch.json");
        let socket = dir.join("h");
        let mut record = Record {
            owner: uuid::Uuid::new_v4().to_string(),
            ..Default::default()
        };
        record
            .pins
            .insert("portal.test".into(), vec!["192.0.2.1".parse().unwrap()]);
        storage::write_json(&file, &record).unwrap();
        let mut guard = Protection::new(dir);
        guard.restore(&socket, true).await.unwrap();
        assert_eq!(guard.state, KillSwitch::Unknown);
        assert!(file.exists());
        let listener = UnixListener::bind(&socket).unwrap();
        let next = Pins::from([("next.test".into(), vec!["192.0.2.2".parse().unwrap()])]);
        guard.replace_pins(guard.switch_pins(next.clone())).unwrap();
        record.pins.extend(next);
        let mut guard = Protection::new(dir);
        for active in [true, false] {
            let helper = async {
                let mut stream = accept_status(&listener, None).await;
                assert_eq!(
                    read_request_frame(&mut stream).await,
                    Request::CheckProtection {
                        owner: record.owner.clone()
                    }
                );
                write_response_frame(&mut stream, &Response::Protection { active }).await;
            };
            let (restore, ()) = tokio::join!(guard.restore(&socket, true), helper);
            restore.unwrap();
            assert_eq!(
                guard.state,
                if active {
                    KillSwitch::Armed
                } else {
                    KillSwitch::Enabled
                }
            );
            assert_eq!(guard.pins(), active.then_some(&record.pins));
            assert_eq!(file.exists(), active);
        }
        std::fs::write(&file, b"null").unwrap();
        assert!(guard.restore(&socket, false).await.is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"null");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
