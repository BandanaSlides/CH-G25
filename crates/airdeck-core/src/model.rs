use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const SCHEDULE_SCHEMA_VERSION: u32 = 1;

/// Operating mode for the desktop player and TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OperatingMode {
    /// Standard Media Player Mode: open, drop, or queue local files and stream URLs.
    Standard,
    /// Channel / Rundown Mode: ordered broadcast schedule with automated transitions and break pods.
    #[default]
    Channel,
}

impl OperatingMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Standard => Self::Channel,
            Self::Channel => Self::Standard,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "PLAYER",
            Self::Channel => "CHANNEL",
        }
    }
}

/// Editorial role of a segment in a channel broadcast.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    #[default]
    Program,
    Commercial,
    Interlude,
}

impl SegmentKind {
    pub fn is_break_content(self) -> bool {
        matches!(self, Self::Commercial | Self::Interlude)
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Program => "PROGRAM",
            Self::Commercial => "COMMERCIAL",
            Self::Interlude => "INTERLUDE",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Program => Self::Commercial,
            Self::Commercial => Self::Interlude,
            Self::Interlude => Self::Program,
        }
    }
}

/// Underlying media reference for a segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MediaSource {
    LocalFile {
        /// Resolved absolute path on the local filesystem.
        path: PathBuf,
        /// Path relative to the indexed media folder for portable re-binding.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relative_path: Option<PathBuf>,
        /// Original filename used as fallback during startup re-binding.
        filename: String,
    },
    StreamUrl {
        url: String,
    },
}

impl MediaSource {
    pub fn from_local_path(path: PathBuf, root: Option<&Path>) -> Self {
        let filename = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string());
        let relative_path = root
            .and_then(|r| path.strip_prefix(r).ok())
            .map(Path::to_path_buf);
        Self::LocalFile {
            path,
            relative_path,
            filename,
        }
    }

    pub fn from_stream_url(url: impl Into<String>) -> Self {
        Self::StreamUrl { url: url.into() }
    }

    /// URI string suitable for passing to libmpv `loadfile`.
    pub fn playback_uri(&self) -> String {
        match self {
            Self::LocalFile { path, .. } => path.to_string_lossy().to_string(),
            Self::StreamUrl { url } => url.clone(),
        }
    }

    pub fn display_location(&self) -> String {
        match self {
            Self::LocalFile {
                relative_path: Some(rel),
                ..
            } => rel.to_string_lossy().to_string(),
            Self::LocalFile { filename, .. } => filename.clone(),
            Self::StreamUrl { url } => url.clone(),
        }
    }

    pub fn is_stream(&self) -> bool {
        matches!(self, Self::StreamUrl { .. })
    }
}

/// Runtime availability status computed during startup re-binding and folder indexing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Availability {
    #[default]
    Available,
    Missing {
        last_known_path: String,
    },
    Stream,
}

impl Availability {
    pub fn is_playable(&self) -> bool {
        matches!(self, Self::Available | Self::Stream)
    }
}

/// A single playable item in the rundown queue, commercial pool, or standard playlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub id: Uuid,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub source: MediaSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
    #[serde(default)]
    pub kind: SegmentKind,
    /// Marks whether this segment participates in commercial break pods.
    #[serde(default)]
    pub is_commercial_pod_clip: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod_group: Option<String>,
    #[serde(default)]
    pub availability: Availability,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl Segment {
    pub fn new_local(
        path: PathBuf,
        root: Option<&Path>,
        kind: SegmentKind,
        duration_secs: Option<f64>,
    ) -> Self {
        let title = path
            .file_stem()
            .map(|s| prettify_title(&s.to_string_lossy()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| path.to_string_lossy().to_string());
        let exists = path.exists();
        let source = MediaSource::from_local_path(path.clone(), root);
        let availability = if exists {
            Availability::Available
        } else {
            Availability::Missing {
                last_known_path: path.to_string_lossy().to_string(),
            }
        };
        Self {
            id: Uuid::new_v4(),
            title,
            subtitle: root.and_then(|r| {
                path.parent()
                    .and_then(|p| p.strip_prefix(r).ok())
                    .map(|p| p.to_string_lossy().to_string())
                    .filter(|s| !s.is_empty())
            }),
            source,
            duration_secs,
            kind,
            is_commercial_pod_clip: kind.is_break_content(),
            pod_group: None,
            availability,
            tags: Vec::new(),
        }
    }

    pub fn new_stream(url: impl Into<String>, title: Option<String>, kind: SegmentKind) -> Self {
        let url_str = url.into();
        let derived_title = title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| derive_stream_title(&url_str));
        Self {
            id: Uuid::new_v4(),
            title: derived_title,
            subtitle: Some("LIVE / NETWORK STREAM".to_string()),
            source: MediaSource::from_stream_url(url_str),
            duration_secs: None,
            kind,
            is_commercial_pod_clip: kind.is_break_content(),
            pod_group: None,
            availability: Availability::Stream,
            tags: vec!["stream".to_string()],
        }
    }

    pub fn is_playable(&self) -> bool {
        self.availability.is_playable()
    }
}

/// Selectable opacity levels for the corner Channel Bug / Mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BugOpacity {
    #[default]
    Full70,
    Subtle30,
    Off,
}

impl BugOpacity {
    pub fn cycle(self) -> Self {
        match self {
            Self::Full70 => Self::Subtle30,
            Self::Subtle30 => Self::Off,
            Self::Off => Self::Full70,
        }
    }

    pub fn alpha(self) -> f64 {
        match self {
            Self::Full70 => 0.70,
            Self::Subtle30 => 0.30,
            Self::Off => 0.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Full70 => "70%",
            Self::Subtle30 => "30%",
            Self::Off => "OFF",
        }
    }
}

/// Intensity modes for the hardware-accelerated CRT / Scanline shader layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CrtMode {
    Full,
    #[default]
    Subtle,
    Off,
}

impl CrtMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Full => Self::Subtle,
            Self::Subtle => Self::Off,
            Self::Off => Self::Full,
        }
    }

    /// Shader uniform value (0.0 = off, 0.45 = subtle, 1.0 = full).
    pub fn shader_intensity(self) -> f32 {
        match self {
            Self::Full => 1.0,
            Self::Subtle => 0.45,
            Self::Off => 0.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Full => "FULL",
            Self::Subtle => "SUBTLE",
            Self::Off => "OFF",
        }
    }
}

/// Broadcast overlay configuration persisted per channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BroadcastOverlaysConfig {
    #[serde(default)]
    pub bug_opacity: BugOpacity,
    #[serde(default)]
    pub crt_mode: CrtMode,
    #[serde(default = "default_true")]
    pub chyron_enabled: bool,
    #[serde(default = "default_chyron_secs")]
    pub chyron_duration_secs: f64,
    #[serde(default = "default_hud_timeout_secs")]
    pub hud_timeout_secs: f64,
    /// When casting to an external display/TV, automatically use OFF or SUBTLE CRT for crispness.
    #[serde(default = "default_true")]
    pub clean_external_display_feed: bool,
}

impl Default for BroadcastOverlaysConfig {
    fn default() -> Self {
        Self {
            bug_opacity: BugOpacity::Full70,
            crt_mode: CrtMode::Subtle,
            chyron_enabled: true,
            chyron_duration_secs: 4.0,
            hud_timeout_secs: 2.5,
            clean_external_display_feed: true,
        }
    }
}

/// Scheduling and duration policy for commercial break pods.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BreakPolicy {
    /// Enable automatic scheduled breaks after `interval_secs` of program playback.
    #[serde(default = "default_true")]
    pub auto_breaks_enabled: bool,
    /// Program playback duration between scheduled breaks (default 15 minutes = 900s).
    #[serde(default = "default_break_interval_secs")]
    pub interval_secs: f64,
    /// Maximum total duration for a multi-clip commercial pod (default 90s = 01:30).
    #[serde(default = "default_max_pod_secs")]
    pub max_pod_duration_secs: f64,
    /// Minimum clips to pack when available (subject to max_pod_duration_secs).
    #[serde(default = "default_min_pod_clips")]
    pub min_clips_per_pod: usize,
    /// Hard cap on clips in a single break pod.
    #[serde(default = "default_max_pod_clips")]
    pub max_clips_per_pod: usize,
    /// If true, scheduled breaks wait until the current segment finishes before airing.
    #[serde(default = "default_true")]
    pub wait_for_segment_boundary: bool,
}

impl Default for BreakPolicy {
    fn default() -> Self {
        Self {
            auto_breaks_enabled: true,
            interval_secs: 900.0,
            max_pod_duration_secs: 90.0,
            min_clips_per_pod: 1,
            max_clips_per_pod: 6,
            wait_for_segment_boundary: true,
        }
    }
}

/// Active state of the Lower-Third Chyron overlay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChyronState {
    pub visible: bool,
    pub title: String,
    pub subtitle: String,
    pub badge: String,
    pub remaining_secs: f64,
}

impl Default for ChyronState {
    fn default() -> Self {
        Self {
            visible: false,
            title: String::new(),
            subtitle: String::new(),
            badge: "PROGRAM".to_string(),
            remaining_secs: 0.0,
        }
    }
}

/// Top-level broadcast air/playback indicator for header bar and TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AirStatus {
    #[default]
    Standby,
    OnAir,
    AdBreak,
    Paused,
    Casting,
}

impl AirStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Standby => "STANDBY",
            Self::OnAir => "ON AIR",
            Self::AdBreak => "AD BREAK",
            Self::Paused => "PAUSED",
            Self::Casting => "CASTING",
        }
    }
}

/// Persisted channel schedule and local player configuration (JSON on disk).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RundownSchedule {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_channel_label")]
    pub channel_label: String,
    #[serde(default)]
    pub mode: OperatingMode,
    #[serde(default)]
    pub indexed_folders: Vec<PathBuf>,
    #[serde(default)]
    pub rundown: Vec<Segment>,
    #[serde(default)]
    pub commercial_pool: Vec<Segment>,
    #[serde(default)]
    pub standard_queue: Vec<Segment>,
    #[serde(default)]
    pub break_policy: BreakPolicy,
    #[serde(default)]
    pub overlays: BroadcastOverlaysConfig,
    #[serde(default = "default_volume")]
    pub volume: f64,
    #[serde(default)]
    pub muted: bool,
    #[serde(default = "Utc::now")]
    pub updated_at: DateTime<Utc>,
}

impl Default for RundownSchedule {
    fn default() -> Self {
        Self {
            schema_version: SCHEDULE_SCHEMA_VERSION,
            channel_label: default_channel_label(),
            mode: OperatingMode::Channel,
            indexed_folders: Vec::new(),
            rundown: Vec::new(),
            commercial_pool: Vec::new(),
            standard_queue: Vec::new(),
            break_policy: BreakPolicy::default(),
            overlays: BroadcastOverlaysConfig::default(),
            volume: 85.0,
            muted: false,
            updated_at: Utc::now(),
        }
    }
}

/// Format seconds as `MM:SS` or `HH:MM:SS` broadcast timecode.
pub fn format_timecode(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "00:00".to_string();
    }
    let total = secs.floor() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

fn prettify_title(raw: &str) -> String {
    let cleaned = raw.replace(['_', '.'], " ");
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn derive_stream_title(url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(seg) = parsed
            .path_segments()
            .and_then(|mut s| s.rfind(|p| !p.is_empty()))
        {
            let clean = prettify_title(seg);
            if !clean.is_empty() {
                return clean;
            }
        }
        if let Some(host) = parsed.host_str() {
            return format!("Stream ({host})");
        }
    }
    "Network Stream".to_string()
}

fn default_true() -> bool {
    true
}
fn default_chyron_secs() -> f64 {
    4.0
}
fn default_hud_timeout_secs() -> f64 {
    2.5
}
fn default_break_interval_secs() -> f64 {
    900.0
}
fn default_max_pod_secs() -> f64 {
    90.0
}
fn default_min_pod_clips() -> usize {
    1
}
fn default_max_pod_clips() -> usize {
    6
}
fn default_schema_version() -> u32 {
    SCHEDULE_SCHEMA_VERSION
}
fn default_channel_label() -> String {
    "CH-01 • AIRDECK TV".to_string()
}
fn default_volume() -> f64 {
    85.0
}
