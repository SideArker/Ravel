use crate::{
    geometry::Layout,
    identity::{atomic_private, read_private},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffSettings {
    pub push_distance: f64,
    pub timeout_ms: u64,
}
impl Default for HandoffSettings {
    fn default() -> Self {
        Self {
            push_distance: 192.,
            timeout_ms: 1500,
        }
    }
}
impl HandoffSettings {
    pub fn validate(self) -> Result<Self> {
        ensure!(
            self.push_distance.is_finite() && (8. ..=512.).contains(&self.push_distance),
            "Push strength must be between 8 and 512"
        );
        ensure!(
            (250..=5000).contains(&self.timeout_ms),
            "Push time must be between 250 and 5000 ms"
        );
        Ok(self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedPeer {
    pub name: String,
    pub layout: Layout,
    #[serde(default)]
    pub clipboard_sync: bool,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    peers: BTreeMap<String, TrustedPeer>,
    #[serde(default)]
    handoff: HandoffSettings,
    #[serde(default)]
    monitor: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    hide_tray: bool,
    #[serde(default)]
    autostart_prompted: bool,
}
pub struct Store {
    path: PathBuf,
    data: Data,
    clipboard_revision: u64,
}
impl Store {
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("peers.json");
        let data: Data = if path.try_exists()? {
            serde_json::from_slice(&read_private(&path)?)?
        } else {
            Data::default()
        };
        data.handoff.validate()?;
        ensure!(data.peers.len() <= 32, "Too many trusted peers");
        if let Some(id) = &data.monitor {
            validate_monitor_id(id)?;
        }
        if let Some(name) = &data.name {
            validate_name(name)?;
        }
        for (fp, peer) in &data.peers {
            validate_fingerprint(fp)?;
            validate_name(&peer.name)?;
            peer.layout.validate()?;
        }
        Ok(Self {
            path,
            data,
            clipboard_revision: 0,
        })
    }
    pub fn peers(&self) -> BTreeMap<String, TrustedPeer> {
        self.data.peers.clone()
    }
    pub fn handoff_settings(&self) -> HandoffSettings {
        self.data.handoff
    }
    pub fn set_handoff_settings(&mut self, settings: HandoffSettings) -> Result<()> {
        settings.validate()?;
        let mut next = self.data.clone();
        next.handoff = settings;
        self.save(next)
    }
    pub fn monitor(&self) -> Option<&str> {
        self.data.monitor.as_deref()
    }
    pub fn name(&self) -> Option<&str> {
        self.data.name.as_deref()
    }
    pub fn hide_tray(&self) -> bool {
        self.data.hide_tray
    }
    pub fn set_hide_tray(&mut self, hide: bool) -> Result<()> {
        let mut next = self.data.clone();
        next.hide_tray = hide;
        self.save(next)
    }
    pub fn autostart_prompted(&self) -> bool {
        self.data.autostart_prompted
    }
    pub fn set_autostart_prompted(&mut self, prompted: bool) -> Result<()> {
        let mut next = self.data.clone();
        next.autostart_prompted = prompted;
        self.save(next)
    }
    pub fn set_name(&mut self, name: String) -> Result<()> {
        validate_name(&name)?;
        let mut next = self.data.clone();
        next.name = Some(name);
        self.save(next)
    }
    pub fn set_monitor(&mut self, id: String) -> Result<()> {
        validate_monitor_id(&id)?;
        let mut next = self.data.clone();
        next.monitor = Some(id);
        self.save(next)
    }
    pub fn trusted(&self, fp: &str) -> bool {
        self.data.peers.contains_key(fp)
    }
    pub fn layout(&self, fp: &str) -> Layout {
        self.data
            .peers
            .get(fp)
            .map(|p| p.layout)
            .unwrap_or_default()
    }
    pub fn trust(&mut self, fp: String, name: String) -> Result<()> {
        validate_fingerprint(&fp)?;
        validate_name(&name)?;
        ensure!(
            self.data.peers.len() < 32 || self.trusted(&fp),
            "Trust list full; revoke a device first"
        );
        let mut next = self.data.clone();
        next.peers.insert(
            fp,
            TrustedPeer {
                name,
                layout: Layout::default(),
                clipboard_sync: false,
            },
        );
        self.save(next)
    }
    pub fn clipboard_revision(&self) -> u64 {
        self.clipboard_revision
    }
    pub fn clipboard_sync(&self, fp: &str) -> bool {
        self.data
            .peers
            .get(fp)
            .is_some_and(|peer| peer.clipboard_sync)
    }
    pub fn set_clipboard_sync(&mut self, fp: &str, enabled: bool) -> Result<()> {
        let mut next = self.data.clone();
        let peer = next
            .peers
            .get_mut(fp)
            .ok_or_else(|| anyhow::anyhow!("Peer is not trusted"))?;
        peer.clipboard_sync = enabled;
        self.save(next)?;
        self.clipboard_revision = self.clipboard_revision.wrapping_add(1);
        Ok(())
    }
    pub fn set_peer_name(&mut self, fp: &str, name: String) -> Result<()> {
        validate_name(&name)?;
        let mut next = self.data.clone();
        let peer = next
            .peers
            .get_mut(fp)
            .ok_or_else(|| anyhow::anyhow!("Peer is not trusted"))?;
        if peer.name == name {
            return Ok(());
        }
        peer.name = name;
        self.save(next)
    }
    pub fn revoke(&mut self, fp: &str) -> Result<()> {
        let mut next = self.data.clone();
        next.peers.remove(fp);
        self.save(next)?;
        self.clipboard_revision = self.clipboard_revision.wrapping_add(1);
        Ok(())
    }
    pub fn set_layout(&mut self, fp: &str, layout: Layout) -> Result<()> {
        layout.validate()?;
        let mut next = self.data.clone();
        let peer = next
            .peers
            .get_mut(fp)
            .ok_or_else(|| anyhow::anyhow!("Peer is not trusted"))?;
        peer.layout = layout;
        self.save(next)
    }
    fn save(&mut self, next: Data) -> Result<()> {
        atomic_private(&self.path, &serde_json::to_vec_pretty(&next)?, true)?;
        self.data = next;
        Ok(())
    }
}
fn validate_monitor_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control),
        "Invalid monitor identifier"
    );
    Ok(())
}
pub fn validate_fingerprint(fp: &str) -> Result<()> {
    ensure!(
        fp.len() == 64
            && fp
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "Invalid fingerprint"
    );
    Ok(())
}
pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && name.len() <= 64 && name.chars().all(|c| !c.is_control()),
        "Invalid device name"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trust_revocation_and_layout_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let fp = "ab".repeat(32);
        let mut s = Store::load(dir.path()).unwrap();
        s.trust(fp.clone(), "Laptop".into()).unwrap();
        let layout = Layout {
            transfer: crate::geometry::TransferMode::SendOnly,
            alignment: 0.2,
            ..Layout::default()
        };
        s.set_layout(&fp, layout).unwrap();
        s.set_monitor("DISPLAY2".into()).unwrap();
        s.set_name("My Ravel laptop".into()).unwrap();
        s.set_peer_name(&fp, "Renamed peer".into()).unwrap();
        let mut s = Store::load(dir.path()).unwrap();
        assert_eq!(s.layout(&fp), layout);
        assert_eq!(s.monitor(), Some("DISPLAY2"));
        assert_eq!(s.name(), Some("My Ravel laptop"));
        assert_eq!(s.peers()[&fp].name, "Renamed peer");
        assert!(s.set_name(String::new()).is_err());
        assert!(!s.trusted(&"cd".repeat(32)));
        s.revoke(&fp).unwrap();
        assert!(!Store::load(dir.path()).unwrap().trusted(&fp));
    }

    #[test]
    fn handoff_settings_validate_and_persist_without_changing_trust() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::load(dir.path()).unwrap();
        assert_eq!(store.handoff_settings(), HandoffSettings::default());
        assert_eq!(store.handoff_settings().push_distance, 192.);
        let fp = "ef".repeat(32);
        store.trust(fp.clone(), "Keep paired".into()).unwrap();
        let settings = HandoffSettings {
            push_distance: 32.,
            timeout_ms: 2500,
        };
        store.set_handoff_settings(settings).unwrap();
        for invalid in [
            HandoffSettings {
                push_distance: f64::NAN,
                ..settings
            },
            HandoffSettings {
                push_distance: 0.,
                ..settings
            },
            HandoffSettings {
                timeout_ms: 0,
                ..settings
            },
        ] {
            assert!(store.set_handoff_settings(invalid).is_err());
        }
        let loaded = Store::load(dir.path()).unwrap();
        assert_eq!(loaded.handoff_settings(), settings);
        assert!(loaded.trusted(&fp));
    }

    #[test]
    fn clipboard_opt_in_requires_trust_defaults_off_and_is_removed_on_revoke() {
        let dir = tempfile::tempdir().unwrap();
        let fp = "ab".repeat(32);
        let other = "cd".repeat(32);
        let mut store = Store::load(dir.path()).unwrap();
        assert!(store.set_clipboard_sync(&fp, true).is_err());
        store.trust(fp.clone(), "Peer".into()).unwrap();
        store.trust(other.clone(), "Other".into()).unwrap();
        assert!(!store.clipboard_sync(&fp));
        // Existing v6 trust files have no clipboard setting.
        let mut old: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("peers.json")).unwrap()).unwrap();
        old["peers"][&fp]
            .as_object_mut()
            .unwrap()
            .remove("clipboard_sync");
        atomic_private(
            &dir.path().join("peers.json"),
            &serde_json::to_vec(&old).unwrap(),
            true,
        )
        .unwrap();
        let mut store = Store::load(dir.path()).unwrap();
        assert!(!store.clipboard_sync(&fp));
        store.set_clipboard_sync(&fp, true).unwrap();
        assert!(!store.clipboard_sync(&other));
        let mut store = Store::load(dir.path()).unwrap();
        assert!(store.clipboard_sync(&fp));
        store.set_clipboard_sync(&fp, false).unwrap();
        assert!(!Store::load(dir.path()).unwrap().clipboard_sync(&fp));
        store.revoke(&fp).unwrap();
        store.trust(fp.clone(), "Repaired peer".into()).unwrap();
        assert!(!store.clipboard_sync(&fp));
    }

    #[test]
    fn preferences_default_off_and_persist() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::load(dir.path()).unwrap();
        assert!(!s.hide_tray());
        assert!(!s.autostart_prompted());
        s.set_hide_tray(true).unwrap();
        s.set_autostart_prompted(true).unwrap();
        let s = Store::load(dir.path()).unwrap();
        assert!(s.hide_tray());
        assert!(s.autostart_prompted());
    }
}
