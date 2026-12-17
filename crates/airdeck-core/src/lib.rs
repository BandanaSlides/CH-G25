//! `airdeck-core` — Pure-Rust headless broadcast media engine.
//!
//! Zero UI dependencies. Powers both the native GTK4 desktop player (`airdeck-gtk`)
//! and the lightweight Ratatui terminal frontend (`airdeck-tui`) over the same
//! state snapshot, command interface, and broadcast event bus.

pub mod cast;
pub mod commercial;
pub mod engine;
pub mod error;
pub mod indexer;
pub mod model;
pub mod mpv;
pub mod mpv_ffi;
pub mod persistence;
pub mod rundown;

pub use cast::{CastManager, CastState, CastTarget, CastTargetKind};
pub use commercial::{BreakStatusSnapshot, CommercialPodMachine, ReturnTarget};
pub use engine::{AirDeckCore, CoreCommand, CoreEvent, CoreSnapshot, ToastLevel};
pub use error::{AirDeckError, Result};
pub use indexer::{IndexedMediaItem, LocalIndexer, RebindReport};
pub use model::{
    format_timecode, AirStatus, Availability, BreakPolicy, BroadcastOverlaysConfig, BugOpacity,
    ChyronState, CrtMode, MediaSource, OperatingMode, RundownSchedule, Segment, SegmentKind,
};
pub use mpv::{BackendEvent, MockPlaybackBackend, MpvBackend, MpvOutputMode, PlaybackBackend};
pub use persistence::ScheduleStore;
pub use rundown::RundownScheduler;
