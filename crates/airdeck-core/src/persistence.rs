use crate::error::Result;
use crate::model::{RundownSchedule, SCHEDULE_SCHEMA_VERSION};
use chrono::Utc;
use directories::ProjectDirs;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{debug, info};

/// Manages XDG local JSON configuration and rundown schedule import/export.
#[derive(Debug, Clone)]
pub struct ScheduleStore {
    config_dir: PathBuf,
    schedule_path: PathBuf,
}

impl ScheduleStore {
    /// Resolve config directory via `AIRDECK_CONFIG_DIR` override or XDG `~/.config/airdeck`.
    pub fn default_store() -> Self {
        let config_dir = if let Ok(custom) = std::env::var("AIRDECK_CONFIG_DIR") {
            PathBuf::from(custom)
        } else if let Some(dirs) = ProjectDirs::from("org", "airdeck", "airdeck") {
            dirs.config_dir().to_path_buf()
        } else {
            PathBuf::from(".airdeck")
        };
        Self::with_dir(config_dir)
    }

    pub fn with_dir(config_dir: PathBuf) -> Self {
        let schedule_path = config_dir.join("schedule.json");
        Self {
            config_dir,
            schedule_path,
        }
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn schedule_path(&self) -> &Path {
        &self.schedule_path
    }

    /// Load persisted schedule from disk, or return a fresh default schedule on first launch.
    pub fn load(&self) -> Result<RundownSchedule> {
        if !self.schedule_path.exists() {
            debug!(path = %self.schedule_path.display(), "no persisted schedule yet; using defaults");
            return Ok(RundownSchedule::default());
        }
        let raw = fs::read_to_string(&self.schedule_path)?;
        let mut schedule: RundownSchedule = serde_json::from_str(&raw)?;
        schedule.schema_version = SCHEDULE_SCHEMA_VERSION;
        info!(
            path = %self.schedule_path.display(),
            rundown = schedule.rundown.len(),
            ads = schedule.commercial_pool.len(),
            "loaded persisted schedule"
        );
        Ok(schedule)
    }

    /// Atomically persist the schedule to disk (temp file + rename).
    pub fn save(&self, schedule: &RundownSchedule) -> Result<()> {
        fs::create_dir_all(&self.config_dir)?;
        let mut to_save = schedule.clone();
        to_save.schema_version = SCHEDULE_SCHEMA_VERSION;
        to_save.updated_at = Utc::now();

        let json = serde_json::to_string_pretty(&to_save)?;
        let tmp_path = self.schedule_path.with_extension("json.tmp");
        fs::write(&tmp_path, json)?;
        fs::rename(&tmp_path, &self.schedule_path)?;
        debug!(path = %self.schedule_path.display(), "saved schedule");
        Ok(())
    }

    /// Export schedule JSON to an arbitrary user-chosen file path.
    pub fn export_to(&self, schedule: &RundownSchedule, dest: &Path) -> Result<()> {
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut to_save = schedule.clone();
        to_save.schema_version = SCHEDULE_SCHEMA_VERSION;
        to_save.updated_at = Utc::now();
        let json = serde_json::to_string_pretty(&to_save)?;
        fs::write(dest, json)?;
        info!(dest = %dest.display(), "exported rundown schedule");
        Ok(())
    }

    /// Import schedule JSON from an arbitrary file path.
    pub fn import_from(&self, src: &Path) -> Result<RundownSchedule> {
        let raw = fs::read_to_string(src)?;
        let mut schedule: RundownSchedule = serde_json::from_str(&raw)?;
        schedule.schema_version = SCHEDULE_SCHEMA_VERSION;
        info!(src = %src.display(), "imported rundown schedule");
        Ok(schedule)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Segment, SegmentKind};
    use tempfile::TempDir;

    #[test]
    fn roundtrip_save_load_and_export_import() {
        let tmp = TempDir::new().unwrap();
        let store = ScheduleStore::with_dir(tmp.path().join("cfg"));

        let mut sched = RundownSchedule::default();
        sched.channel_label = "CH-09 • SCI-FI LATE".to_string();
        sched.rundown.push(Segment::new_stream(
            "https://streams.example.org/channel.m3u8",
            Some("Midnight Broadcast".to_string()),
            SegmentKind::Program,
        ));
        store.save(&sched).unwrap();

        let loaded = store.load().unwrap();
        assert_eq!(loaded.channel_label, "CH-09 • SCI-FI LATE");
        assert_eq!(loaded.rundown.len(), 1);

        let export_path = tmp.path().join("exports/my_channel.json");
        store.export_to(&loaded, &export_path).unwrap();
        let imported = store.import_from(&export_path).unwrap();
        assert_eq!(imported.channel_label, loaded.channel_label);
        assert_eq!(imported.rundown[0].title, "Midnight Broadcast");
    }
}
