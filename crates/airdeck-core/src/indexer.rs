use crate::model::{Availability, MediaSource, RundownSchedule, Segment, SegmentKind};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::{debug, info, warn};
use walkdir::WalkDir;

const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "webm", "mov", "avi", "m4v", "ts", "m2ts", "mpg", "mpeg", "flv", "wmv", "ogv",
    "mp3", "flac", "ogg", "opus", "wav", "m4a", "aac", "m3u8",
];

const COMMERCIAL_DIR_HINTS: &[&str] = &["commercial", "commercials", "ads", "spots", "promos"];
const INTERLUDE_DIR_HINTS: &[&str] = &["interlude", "interludes", "bumper", "bumpers", "station_id", "idents"];

/// Indexed file entry discovered in a local media folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexedMediaItem {
    pub path: PathBuf,
    pub root: PathBuf,
    pub relative_path: PathBuf,
    pub filename: String,
    pub suggested_kind: SegmentKind,
    pub duration_secs: Option<f64>,
    pub size_bytes: u64,
}

impl IndexedMediaItem {
    pub fn to_segment(&self, kind_override: Option<SegmentKind>) -> Segment {
        let kind = kind_override.unwrap_or(self.suggested_kind);
        Segment::new_local(self.path.clone(), Some(&self.root), kind, self.duration_secs)
    }
}

/// Summary returned after startup re-binding of persisted schedule entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebindReport {
    pub total_local_segments: usize,
    pub available_count: usize,
    pub rebound_count: usize,
    pub missing_count: usize,
    pub missing_titles: Vec<String>,
}

/// Pure-Rust zero-cloud local directory indexer with optional `ffprobe` duration lookup.
#[derive(Debug, Clone, Default)]
pub struct LocalIndexer {
    pub probe_durations: bool,
}

impl LocalIndexer {
    pub fn new(probe_durations: bool) -> Self {
        Self { probe_durations }
    }

    pub fn is_supported_media(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|ext| MEDIA_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
            .unwrap_or(false)
    }

    /// Recursively scan a local directory for playable media files.
    pub fn scan_directory(&self, root: &Path) -> Vec<IndexedMediaItem> {
        if !root.exists() || !root.is_dir() {
            warn!(root = %root.display(), "indexed folder missing or not a directory");
            return Vec::new();
        }
        let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let mut items = Vec::new();

        for entry in WalkDir::new(&canonical_root)
            .follow_links(true)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path().to_path_buf();
            if !Self::is_supported_media(&path) {
                continue;
            }
            let relative_path = path
                .strip_prefix(&canonical_root)
                .unwrap_or(&path)
                .to_path_buf();
            let filename = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let suggested_kind = classify_media_path(&relative_path, &filename);
            let duration_secs = if self.probe_durations {
                probe_duration_ffprobe(&path)
            } else {
                None
            };

            items.push(IndexedMediaItem {
                path,
                root: canonical_root.clone(),
                relative_path,
                filename,
                suggested_kind,
                duration_secs,
                size_bytes,
            });
        }

        items.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        debug!(root = %canonical_root.display(), count = items.len(), "directory scan complete");
        items
    }

    /// Scan all configured local folders.
    pub fn scan_all(&self, roots: &[PathBuf]) -> Vec<IndexedMediaItem> {
        let mut all = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for root in roots {
            for item in self.scan_directory(root) {
                if seen.insert(item.path.clone()) {
                    all.push(item);
                }
            }
        }
        all
    }

    /// Startup re-binding & missing-file guard:
    /// Resolves relative paths and moved filenames against the indexed media directories,
    /// automatically re-binding playable items and clearly flagging missing local files.
    pub fn rebind_schedule(
        &self,
        schedule: &mut RundownSchedule,
        indexed: &[IndexedMediaItem],
    ) -> RebindReport {
        let mut by_relative: HashMap<PathBuf, &IndexedMediaItem> = HashMap::new();
        let mut by_filename: HashMap<String, Vec<&IndexedMediaItem>> = HashMap::new();

        for item in indexed {
            by_relative.insert(item.relative_path.clone(), item);
            by_filename
                .entry(item.filename.to_ascii_lowercase())
                .or_default()
                .push(item);
        }

        let mut report = RebindReport::default();
        let roots = schedule.indexed_folders.clone();

        let rebind_slice = |segments: &mut [Segment], report: &mut RebindReport| {
            for seg in segments.iter_mut() {
                match &mut seg.source {
                    MediaSource::StreamUrl { .. } => {
                        seg.availability = Availability::Stream;
                    }
                    MediaSource::LocalFile {
                        path,
                        relative_path,
                        filename,
                    } => {
                        report.total_local_segments += 1;

                        // 1. Exact path still exists on disk
                        if path.exists() && path.is_file() {
                            seg.availability = Availability::Available;
                            report.available_count += 1;
                            if relative_path.is_none() {
                                for r in &roots {
                                    if let Ok(rel) = path.strip_prefix(r) {
                                        *relative_path = Some(rel.to_path_buf());
                                        break;
                                    }
                                }
                            }
                            continue;
                        }

                        // 2. Try resolving stored relative_path against indexed roots or map
                        let mut resolved: Option<(PathBuf, PathBuf, Option<f64>)> = None;
                        if let Some(rel) = relative_path.as_ref() {
                            if let Some(hit) = by_relative.get(rel) {
                                resolved = Some((
                                    hit.path.clone(),
                                    hit.relative_path.clone(),
                                    hit.duration_secs,
                                ));
                            } else {
                                for r in &roots {
                                    let candidate = r.join(rel);
                                    if candidate.exists() && candidate.is_file() {
                                        resolved = Some((candidate, rel.clone(), None));
                                        break;
                                    }
                                }
                            }
                        }

                        // 3. Fallback: match by filename inside indexed directories (handles moved files)
                        if resolved.is_none() {
                            let key = filename.to_ascii_lowercase();
                            if let Some(matches) = by_filename.get(&key) {
                                if let Some(hit) = matches.first() {
                                    resolved = Some((
                                        hit.path.clone(),
                                        hit.relative_path.clone(),
                                        hit.duration_secs,
                                    ));
                                }
                            }
                        }

                        if let Some((new_path, new_rel, dur)) = resolved {
                            info!(
                                title = %seg.title,
                                from = %path.display(),
                                to = %new_path.display(),
                                "re-bound moved/relative media segment"
                            );
                            *path = new_path;
                            *relative_path = Some(new_rel);
                            if seg.duration_secs.is_none() {
                                seg.duration_secs = dur;
                            }
                            seg.availability = Availability::Available;
                            report.available_count += 1;
                            report.rebound_count += 1;
                        } else {
                            let last_known = path.to_string_lossy().to_string();
                            seg.availability = Availability::Missing {
                                last_known_path: last_known,
                            };
                            report.missing_count += 1;
                            report.missing_titles.push(seg.title.clone());
                        }
                    }
                }
            }
        };

        rebind_slice(&mut schedule.rundown, &mut report);
        rebind_slice(&mut schedule.commercial_pool, &mut report);
        rebind_slice(&mut schedule.standard_queue, &mut report);

        report
    }
}

fn classify_media_path(relative_path: &Path, filename: &str) -> SegmentKind {
    let lower_name = filename.to_ascii_lowercase();
    for comp in relative_path.components() {
        let part = comp.as_os_str().to_string_lossy().to_ascii_lowercase();
        if INTERLUDE_DIR_HINTS.iter().any(|h| part == *h) {
            return SegmentKind::Interlude;
        }
        if COMMERCIAL_DIR_HINTS.iter().any(|h| part == *h) {
            return SegmentKind::Commercial;
        }
    }
    if lower_name.contains("[interlude]")
        || lower_name.contains("bumper")
        || lower_name.contains("station_id")
    {
        return SegmentKind::Interlude;
    }
    if lower_name.contains("[ad]")
        || lower_name.contains("[commercial]")
        || lower_name.starts_with("ad_")
        || lower_name.starts_with("commercial_")
    {
        return SegmentKind::Commercial;
    }
    SegmentKind::Program
}

/// Fast non-fatal duration probe using `ffprobe` if installed on the system.
pub fn probe_duration_ffprobe(path: &Path) -> Option<f64> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|d| d.is_finite() && *d > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn scans_classifies_and_rebinds_moved_and_missing_files() {
        let dir = TempDir::new().unwrap();
        let shows_dir = dir.path().join("shows");
        let ads_dir = dir.path().join("commercials");
        let moved_dir = dir.path().join("archive");
        fs::create_dir_all(&shows_dir).unwrap();
        fs::create_dir_all(&ads_dir).unwrap();
        fs::create_dir_all(&moved_dir).unwrap();

        let show1 = shows_dir.join("pilot_ep01.mp4");
        let ad1 = ads_dir.join("retro_soda.mp4");
        let moved_show = moved_dir.join("ep02_moved.mkv");
        fs::write(&show1, b"fake mp4").unwrap();
        fs::write(&ad1, b"fake ad").unwrap();
        fs::write(&moved_show, b"fake mkv").unwrap();

        let indexer = LocalIndexer::new(false);
        let items = indexer.scan_directory(dir.path());
        assert_eq!(items.len(), 3);
        assert!(items
            .iter()
            .any(|i| i.filename == "retro_soda.mp4" && i.suggested_kind == SegmentKind::Commercial));

        // Simulate persisted schedule where ep02 was previously in shows/ and ep03 was deleted
        let old_ep02_path = shows_dir.join("ep02_moved.mkv");
        let deleted_ep03 = shows_dir.join("ep03_deleted.mp4");
        let mut schedule = RundownSchedule {
            indexed_folders: vec![dir.path().to_path_buf()],
            rundown: vec![
                Segment::new_local(show1.clone(), Some(dir.path()), SegmentKind::Program, None),
                Segment::new_local(
                    old_ep02_path,
                    Some(dir.path()),
                    SegmentKind::Program,
                    None,
                ),
                Segment::new_local(
                    deleted_ep03,
                    Some(dir.path()),
                    SegmentKind::Program,
                    None,
                ),
            ],
            ..Default::default()
        };

        let report = indexer.rebind_schedule(&mut schedule, &items);
        assert_eq!(report.total_local_segments, 3);
        assert_eq!(report.available_count, 2);
        assert_eq!(report.rebound_count, 1);
        assert_eq!(report.missing_count, 1);
        assert!(schedule.rundown[0].is_playable());
        assert!(schedule.rundown[1].is_playable());
        assert!(!schedule.rundown[2].is_playable());
        match &schedule.rundown[1].source {
            MediaSource::LocalFile { path, .. } => assert_eq!(path.file_name().unwrap(), "ep02_moved.mkv"),
            _ => panic!("expected local file"),
        }
    }
}
