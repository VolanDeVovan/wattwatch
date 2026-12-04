//! Last known telemetry, kept across daemon restarts.
//!
//! Devices send a full report only when they connect to the broker, so a
//! daemon that starts later would otherwise show gaps until every field has
//! changed once. The file is a JSON object keyed by serial number.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::device::{Device, Fields};

/// Writes are at least this far apart, however often telemetry changes.
const SAVE_INTERVAL_SECS: u64 = 30;

#[derive(Serialize, Deserialize)]
struct Saved {
    fields: Fields,
    last_seen: Option<u64>,
}

pub struct StateFile {
    path: PathBuf,
    dirty: bool,
    saved_at: u64,
}

impl StateFile {
    pub fn new(path: PathBuf) -> Self {
        Self { path, dirty: false, saved_at: 0 }
    }

    /// Restores what was saved for each of `devices`. A missing file is
    /// normal, an unreadable one is ignored with a warning.
    pub fn load(&self, devices: &mut [Device]) {
        let Ok(text) = std::fs::read_to_string(&self.path) else { return };
        let Ok(mut saved) = serde_json::from_str::<BTreeMap<String, Saved>>(&text) else {
            warn!(path = %self.path.display(), "ignoring unreadable state file");
            return;
        };
        for device in devices {
            if let Some(saved) = saved.remove(device.serial()) {
                device.telemetry.fields = saved.fields;
                device.last_seen = saved.last_seen;
            }
        }
    }

    /// Notes that there is something new to save.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Saves if something changed and the last save is old enough.
    pub fn save_if_due(&mut self, devices: &[Device], now: u64) {
        if self.dirty && now.saturating_sub(self.saved_at) >= SAVE_INTERVAL_SECS {
            self.save(devices, now);
        }
    }

    /// Saves now. Failing to is logged, not fatal: the state is a convenience.
    pub fn save(&mut self, devices: &[Device], now: u64) {
        if let Err(e) = write(&self.path, devices) {
            warn!(path = %self.path.display(), "saving state: {e:#}");
        }
        (self.dirty, self.saved_at) = (false, now);
    }
}

fn write(path: &Path, devices: &[Device]) -> Result<()> {
    let saved: BTreeMap<&str, Saved> =
        devices.iter().map(|d| (d.serial(), Saved { fields: d.telemetry.fields.clone(), last_seen: d.last_seen })).collect();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Written beside the file and renamed over it, so a crash leaves the old one.
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(&saved)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::device::tests::ecoflow;

    /// A fresh directory per test, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("wattwatch-test-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn loads_the_format_in_the_field() {
        let dir = TempDir::new("load");
        let path = dir.0.join("state.json");
        // As written by 0.1.0, plus a device that is no longer configured.
        let text = r#"{"MR51X":{"fields":{"cms_batt_soc":99.09,"cms_chg_dsg_state":0},"last_seen":1796400000},"GONE":{"fields":{},"last_seen":null}}"#;
        std::fs::write(&path, text).unwrap();

        let mut devices = [ecoflow("pc", None, "MR51X"), ecoflow("router", None, "R631X")];
        StateFile::new(path).load(&mut devices);
        assert_eq!(devices[0].telemetry.fields["cms_batt_soc"], json!(99.09));
        assert_eq!(devices[0].last_seen, Some(1_796_400_000));
        assert!(devices[1].telemetry.fields.is_empty() && devices[1].last_seen.is_none());
    }

    #[test]
    fn writes_what_it_loads() {
        let dir = TempDir::new("roundtrip");
        // The directory is created on demand.
        let path = dir.0.join("nested/state.json");
        let mut devices = [ecoflow("pc", None, "MR51X"), ecoflow("router", None, "R631X")];
        devices[0].telemetry.fields.insert("cms_batt_soc".into(), json!(99.09));
        devices[0].telemetry.unknown.insert("32/2".into(), json!(1));
        devices[0].last_seen = Some(5);
        StateFile::new(path.clone()).save(&devices, 5);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"MR51X":{"fields":{"cms_batt_soc":99.09},"last_seen":5},"R631X":{"fields":{},"last_seen":null}}"#
        );

        let mut restored = [ecoflow("pc", None, "MR51X")];
        StateFile::new(path).load(&mut restored);
        assert_eq!(restored[0].telemetry.fields, devices[0].telemetry.fields);
        assert_eq!(restored[0].last_seen, Some(5));
        // Unknown fields are not kept.
        assert!(restored[0].telemetry.unknown.is_empty());
    }

    #[test]
    fn saves_only_changes_and_not_too_often() {
        let dir = TempDir::new("throttle");
        let path = dir.0.join("state.json");
        let devices = [ecoflow("pc", None, "MR51X")];
        let mut state = StateFile::new(path.clone());

        state.save_if_due(&devices, 1000);
        assert!(!path.exists(), "nothing changed yet");
        state.mark_dirty();
        state.save_if_due(&devices, 1000);
        assert!(path.exists(), "the first change is saved at once");

        std::fs::remove_file(&path).unwrap();
        state.mark_dirty();
        state.save_if_due(&devices, 1029);
        assert!(!path.exists(), "too soon after the last save");
        state.save_if_due(&devices, 1030);
        assert!(path.exists());
    }

    #[test]
    fn ignores_a_file_it_cannot_read() {
        let dir = TempDir::new("garbage");
        let path = dir.0.join("state.json");
        std::fs::write(&path, "not json").unwrap();
        let mut devices = [ecoflow("pc", None, "MR51X")];
        StateFile::new(path).load(&mut devices);
        assert!(devices[0].telemetry.fields.is_empty());
    }
}
