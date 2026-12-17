use crate::cast::{CastManager, CastState, CastTarget};
use crate::commercial::{BreakStatusSnapshot, CommercialPodMachine, PodAdvanceResult, ReturnTarget};
use crate::error::Result;
use crate::indexer::{IndexedMediaItem, LocalIndexer, RebindReport};
use crate::model::{
    AirStatus, BreakPolicy, BroadcastOverlaysConfig, BugOpacity, ChyronState, CrtMode,
    OperatingMode, RundownSchedule, Segment, SegmentKind,
};
use crate::mpv::{BackendEvent, MpvBackend, MpvOutputMode, PlaybackBackend};
use crate::persistence::ScheduleStore;
use crate::rundown::RundownScheduler;
use crossbeam_channel::{Receiver, Sender};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToastLevel {
    Info,
    Warning,
    Error,
}

/// Events broadcast from `AirDeckCore` to all connected UI/TUI frontends.
#[derive(Debug, Clone)]
pub enum CoreEvent {
    StateChanged,
    SegmentChanged {
        segment: Segment,
        is_break_clip: bool,
    },
    ChyronShown(ChyronState),
    ChyronDismissed,
    BreakStarted {
        clip_count: usize,
        total_secs: f64,
    },
    BreakEnded,
    CastStateChanged(CastState),
    LibraryIndexed {
        item_count: usize,
        rebind: RebindReport,
    },
    Toast {
        level: ToastLevel,
        message: String,
    },
}

/// Commands dispatched by any frontend (GTK4 desktop player, Ratatui TUI, CLI) into `AirDeckCore`.
#[derive(Debug, Clone)]
pub enum CoreCommand {
    PlayPause,
    SetPaused(bool),
    Stop,
    SeekAbsolute(f64),
    SeekRelative(f64),
    SetVolume(f64),
    ToggleMute,
    SetMuted(bool),

    SetMode(OperatingMode),
    ToggleMode,
    SetChannelLabel(String),

    OpenLocalFile {
        path: PathBuf,
        play_immediately: bool,
    },
    OpenStreamUrl {
        url: String,
        title: Option<String>,
        play_immediately: bool,
    },

    TakeSegment(Uuid),
    TakeIndex(usize),
    NextSegment,
    PrevSegment,
    AddToRundown(Segment),
    AddToCommercialPool(Segment),
    RemoveSegment(Uuid),
    RemoveCommercialClip(Uuid),
    MoveSegment {
        from: usize,
        to: usize,
    },
    MoveSegmentUp(Uuid),
    MoveSegmentDown(Uuid),
    CycleSegmentKind(Uuid),

    TriggerBreakNow {
        max_duration_secs: Option<f64>,
    },
    ReturnFromBreak,
    ToggleBreak,
    UpdateBreakPolicy(BreakPolicy),

    CycleBugOpacity,
    SetBugOpacity(BugOpacity),
    CycleCrtMode,
    SetCrtMode(CrtMode),
    ToggleChyronEnabled,
    ShowChyronNow,
    SetCleanExternalFeed(bool),

    AddIndexedFolder(PathBuf),
    RemoveIndexedFolder(PathBuf),
    RescanLibrary,
    SaveSchedule,
    ExportSchedule(PathBuf),
    ImportSchedule(PathBuf),

    UpdateDetectedDisplays(Vec<CastTarget>),
    DiscoverCastTargets,
    ConnectCastTarget(String),
    DisconnectCast,
}

/// Immutable snapshot of all core state consumed by frontends.
#[derive(Debug, Clone)]
pub struct CoreSnapshot {
    pub channel_label: String,
    pub mode: OperatingMode,
    pub air_status: AirStatus,
    pub paused: bool,
    pub muted: bool,
    pub volume: f64,
    pub time_pos: f64,
    pub duration: f64,
    pub now_playing: Option<Segment>,
    pub active_index: Option<usize>,
    pub rundown: Vec<Segment>,
    pub commercial_pool: Vec<Segment>,
    pub standard_queue: Vec<Segment>,
    pub indexed_folders: Vec<PathBuf>,
    pub library_items: Vec<IndexedMediaItem>,
    pub break_status: BreakStatusSnapshot,
    pub break_policy: BreakPolicy,
    pub overlays: BroadcastOverlaysConfig,
    pub chyron: ChyronState,
    pub cast_state: CastState,
    pub cast_targets: Vec<CastTarget>,
    pub rebind_report: RebindReport,
    pub missing_count: usize,
    pub last_status_message: Option<String>,
}

impl CoreSnapshot {
    pub fn active_queue(&self) -> &[Segment] {
        match self.mode {
            OperatingMode::Channel => &self.rundown,
            OperatingMode::Standard => &self.standard_queue,
        }
    }
}

struct EngineState {
    channel_label: String,
    mode: OperatingMode,
    scheduler: RundownScheduler,
    commercial_pool: Vec<Segment>,
    commercials: CommercialPodMachine,
    break_policy: BreakPolicy,
    overlays: BroadcastOverlaysConfig,
    indexed_folders: Vec<PathBuf>,
    library_items: Vec<IndexedMediaItem>,
    rebind_report: RebindReport,
    cast: CastManager,
    indexer: LocalIndexer,
    store: ScheduleStore,

    // Live playback state
    now_playing: Option<Segment>,
    paused: bool,
    muted: bool,
    volume: f64,
    time_pos: f64,
    duration: f64,
    last_time_pos: f64,
    chyron: ChyronState,
    chyron_started_at: Option<Instant>,
    last_status_message: Option<String>,
    /// Tracks URI prefetched into libmpv for gapless handoff recognition.
    prefetched_next_uri: Option<String>,
    /// True if we explicitly initiated a load and expect a STOP/START pair.
    suppress_next_eof: bool,
}

impl EngineState {
    fn from_schedule(schedule: RundownSchedule, store: ScheduleStore, probe_durations: bool) -> Self {
        let indexer = LocalIndexer::new(probe_durations);
        let mut sched = schedule;
        let library_items = indexer.scan_all(&sched.indexed_folders);
        let rebind_report = indexer.rebind_schedule(&mut sched, &library_items);

        let scheduler = RundownScheduler::new(sched.rundown, sched.standard_queue);
        let cast = CastManager::new();

        Self {
            channel_label: sched.channel_label,
            mode: sched.mode,
            scheduler,
            commercial_pool: sched.commercial_pool,
            commercials: CommercialPodMachine::new(),
            break_policy: sched.break_policy,
            overlays: sched.overlays,
            indexed_folders: sched.indexed_folders,
            library_items,
            rebind_report,
            cast,
            indexer,
            store,
            now_playing: None,
            paused: false,
            muted: sched.muted,
            volume: sched.volume,
            time_pos: 0.0,
            duration: 0.0,
            last_time_pos: 0.0,
            chyron: ChyronState::default(),
            chyron_started_at: None,
            last_status_message: None,
            prefetched_next_uri: None,
            suppress_next_eof: false,
        }
    }

    fn to_schedule(&self) -> RundownSchedule {
        RundownSchedule {
            schema_version: crate::model::SCHEDULE_SCHEMA_VERSION,
            channel_label: self.channel_label.clone(),
            mode: self.mode,
            indexed_folders: self.indexed_folders.clone(),
            rundown: self.scheduler.rundown.clone(),
            commercial_pool: self.commercial_pool.clone(),
            standard_queue: self.scheduler.standard_queue.clone(),
            break_policy: self.break_policy.clone(),
            overlays: self.overlays.clone(),
            volume: self.volume,
            muted: self.muted,
            updated_at: chrono::Utc::now(),
        }
    }

    fn compute_air_status(&self) -> AirStatus {
        if self.cast.state.is_casting() {
            if self.commercials.is_in_break() {
                return AirStatus::AdBreak;
            }
            if self.paused {
                return AirStatus::Paused;
            }
            return AirStatus::Casting;
        }
        if self.now_playing.is_none() {
            return AirStatus::Standby;
        }
        if self.paused {
            return AirStatus::Paused;
        }
        if self.commercials.is_in_break() {
            return AirStatus::AdBreak;
        }
        AirStatus::OnAir
    }

    fn snapshot(&self) -> CoreSnapshot {
        CoreSnapshot {
            channel_label: self.channel_label.clone(),
            mode: self.mode,
            air_status: self.compute_air_status(),
            paused: self.paused,
            muted: self.muted,
            volume: self.volume,
            time_pos: self.time_pos,
            duration: self.duration,
            now_playing: self.now_playing.clone(),
            active_index: self.scheduler.active_index(self.mode),
            rundown: self.scheduler.rundown.clone(),
            commercial_pool: self.commercial_pool.clone(),
            standard_queue: self.scheduler.standard_queue.clone(),
            indexed_folders: self.indexed_folders.clone(),
            library_items: self.library_items.clone(),
            break_status: self.commercials.snapshot(&self.break_policy),
            break_policy: self.break_policy.clone(),
            overlays: self.overlays.clone(),
            chyron: self.chyron.clone(),
            cast_state: self.cast.state.clone(),
            cast_targets: self.cast.all_targets(),
            rebind_report: self.rebind_report.clone(),
            missing_count: self.scheduler.missing_count(self.mode),
            last_status_message: self.last_status_message.clone(),
        }
    }

    /// Collect all commercial/interlude candidates from the dedicated pool plus any commercial-flagged rundown clips.
    fn effective_commercial_pool(&self) -> Vec<Segment> {
        let mut pool = self.commercial_pool.clone();
        for seg in &self.scheduler.rundown {
            if (seg.kind.is_break_content() || seg.is_commercial_pod_clip)
                && !pool.iter().any(|c| c.id == seg.id)
            {
                pool.push(seg.clone());
            }
        }
        pool
    }

    fn trigger_chyron_for(&mut self, segment: &Segment, is_break: bool) -> Option<ChyronState> {
        if !self.overlays.chyron_enabled {
            return None;
        }
        let subtitle = segment
            .subtitle
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if is_break {
                    format!("{} • COMMERCIAL BREAK", self.channel_label)
                } else {
                    self.channel_label.clone()
                }
            });
        let chyron = ChyronState {
            visible: true,
            title: segment.title.clone(),
            subtitle,
            badge: if is_break {
                "AD BREAK".to_string()
            } else {
                segment.kind.badge().to_string()
            },
            remaining_secs: self.overlays.chyron_duration_secs.max(1.0),
        };
        self.chyron = chyron.clone();
        self.chyron_started_at = Some(Instant::now());
        Some(chyron)
    }

    /// Compute the URI that libmpv should prefetch for gapless handoff when the current clip finishes.
    fn compute_gapless_prefetch_uri(&self) -> Option<String> {
        if let Some(pod) = self.commercials.active_pod() {
            if let Some(next_clip) = pod.next_clip() {
                return Some(next_clip.source.playback_uri());
            }
            // End of pod: prefetch the return program segment if resuming/advancing
            match &pod.return_target {
                ReturnTarget::AdvanceToNextSegment => {
                    return self
                        .scheduler
                        .peek_next_playable(self.mode)
                        .map(|(_, s)| s.source.playback_uri());
                }
                ReturnTarget::ResumeSegment { .. } => {
                    // Resuming mid-segment requires a timestamp seek, so do not blind-prefetch at 0:00
                    return None;
                }
            }
        }

        if self.mode == OperatingMode::Channel
            && self.commercials.should_fire_at_boundary(&self.break_policy)
        {
            // A scheduled break will fire at the end of this segment; avoid prefetching the next show segment.
            return None;
        }

        self.scheduler
            .peek_next_playable(self.mode)
            .map(|(_, s)| s.source.playback_uri())
    }
}

/// Decoupled, thread-safe headless AirDeck Core Engine.
/// Drives both the GTK4 desktop player and the Ratatui terminal frontend against identical state and events.
pub struct AirDeckCore {
    backend: Arc<dyn PlaybackBackend>,
    state: Arc<RwLock<EngineState>>,
    subscribers: Arc<Mutex<Vec<Sender<CoreEvent>>>>,
    running: Arc<AtomicBool>,
    event_thread: Mutex<Option<JoinHandle<()>>>,
}

impl AirDeckCore {
    /// Start a production core engine backed by native `libmpv`.
    pub fn start_with_mpv(mode: MpvOutputMode, store: ScheduleStore) -> Result<Arc<Self>> {
        let mpv = Arc::new(MpvBackend::new(mode)?);
        Self::start_with_backend(mpv, store, true)
    }

    /// Start the core engine with any `PlaybackBackend` (used for real libmpv or mock unit tests).
    pub fn start_with_backend(
        backend: Arc<dyn PlaybackBackend>,
        store: ScheduleStore,
        probe_durations: bool,
    ) -> Result<Arc<Self>> {
        let schedule = store.load().unwrap_or_else(|err| {
            warn!(error = %err, "failed to load schedule.json; starting with defaults");
            RundownSchedule::default()
        });

        let initial_volume = schedule.volume;
        let initial_muted = schedule.muted;
        let engine_state = EngineState::from_schedule(schedule, store, probe_durations);

        let _ = backend.set_volume(initial_volume);
        let _ = backend.set_muted(initial_muted);

        let core = Arc::new(Self {
            backend,
            state: Arc::new(RwLock::new(engine_state)),
            subscribers: Arc::new(Mutex::new(Vec::new())),
            running: Arc::new(AtomicBool::new(true)),
            event_thread: Mutex::new(None),
        });

        // Launch unified backend-event + timer loop
        let weak_core = Arc::downgrade(&core);
        let handle = thread::Builder::new()
            .name("airdeck-core-loop".to_string())
            .spawn(move || {
                let mut last_tick = Instant::now();
                while let Some(core) = weak_core.upgrade() {
                    if !core.running.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Some(ev) = core.backend.poll_event(0.1) {
                        core.handle_backend_event(ev);
                    }
                    if last_tick.elapsed() >= Duration::from_millis(200) {
                        core.handle_timer_tick();
                        last_tick = Instant::now();
                    }
                }
            })?;

        *core.event_thread.lock() = Some(handle);
        info!("AirDeckCore started");
        Ok(core)
    }

    /// Access the underlying `MpvBackend` (used exclusively by the GTK4 GLArea OpenGL stage).
    pub fn mpv_backend(&self) -> Option<&MpvBackend> {
        self.backend.as_mpv()
    }

    /// Subscribe to the live core event bus.
    pub fn subscribe(&self) -> Receiver<CoreEvent> {
        let (tx, rx) = crossbeam_channel::unbounded();
        self.subscribers.lock().push(tx);
        rx
    }

    /// Read a consistent snapshot of all core state.
    pub fn snapshot(&self) -> CoreSnapshot {
        self.state.read().snapshot()
    }

    fn emit(&self, event: CoreEvent) {
        let mut subs = self.subscribers.lock();
        subs.retain(|tx| tx.send(event.clone()).is_ok());
    }

    fn toast(&self, level: ToastLevel, message: impl Into<String>) {
        let msg = message.into();
        self.state.write().last_status_message = Some(msg.clone());
        self.emit(CoreEvent::Toast { level, message: msg });
    }

    /// Execute a command from any frontend (GTK4, Ratatui, CLI).
    pub fn dispatch(&self, cmd: CoreCommand) -> Result<()> {
        match cmd {
            CoreCommand::PlayPause => {
                let (has_media, paused, active_seg) = {
                    let st = self.state.read();
                    (
                        st.now_playing.is_some(),
                        st.paused,
                        st.scheduler.active_segment(st.mode).cloned(),
                    )
                };
                if !has_media {
                    if let Some(seg) = active_seg {
                        if seg.is_playable() {
                            self.load_and_play_segment(seg, None, false)?;
                            return Ok(());
                        }
                    }
                    self.toast(
                        ToastLevel::Warning,
                        "No playable media loaded — open a file, stream URL, or add a folder",
                    );
                    return Ok(());
                }
                let new_paused = !paused;
                self.backend.set_paused(new_paused)?;
                {
                    let mut st = self.state.write();
                    st.paused = new_paused;
                    st.cast.sync_pause(new_paused);
                }
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::SetPaused(p) => {
                self.backend.set_paused(p)?;
                {
                    let mut st = self.state.write();
                    st.paused = p;
                    st.cast.sync_pause(p);
                }
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::Stop => {
                {
                    let mut st = self.state.write();
                    st.suppress_next_eof = true;
                    st.now_playing = None;
                    st.paused = false;
                    st.time_pos = 0.0;
                    st.duration = 0.0;
                    st.prefetched_next_uri = None;
                    st.commercials.cancel_break();
                    st.chyron.visible = false;
                    st.chyron_started_at = None;
                }
                self.backend.stop()?;
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::SeekAbsolute(secs) => {
                self.backend.seek_absolute(secs)?;
                self.state.write().time_pos = secs.max(0.0);
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::SeekRelative(delta) => {
                self.backend.seek_relative(delta)?;
            }
            CoreCommand::SetVolume(vol) => {
                let clamped = vol.clamp(0.0, 150.0);
                self.backend.set_volume(clamped)?;
                self.state.write().volume = clamped;
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::ToggleMute => {
                let next_muted = !self.state.read().muted;
                self.backend.set_muted(next_muted)?;
                self.state.write().muted = next_muted;
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::SetMuted(muted) => {
                self.backend.set_muted(muted)?;
                self.state.write().muted = muted;
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::SetMode(mode) => {
                self.state.write().mode = mode;
                self.persist_quiet();
                self.toast(ToastLevel::Info, format!("Switched to {} mode", mode.label()));
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::ToggleMode => {
                let next = {
                    let mut st = self.state.write();
                    st.mode = st.mode.toggle();
                    st.mode
                };
                self.persist_quiet();
                self.toast(ToastLevel::Info, format!("Switched to {} mode", next.label()));
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::SetChannelLabel(label) => {
                let trimmed = label.trim().to_string();
                if !trimmed.is_empty() {
                    self.state.write().channel_label = trimmed;
                    self.persist_quiet();
                    self.emit(CoreEvent::StateChanged);
                }
            }
            CoreCommand::OpenLocalFile {
                path,
                play_immediately,
            } => {
                let seg = {
                    let mut st = self.state.write();
                    let root = st
                        .indexed_folders
                        .iter()
                        .find(|r| path.starts_with(r))
                        .cloned();
                    let dur = if st.indexer.probe_durations {
                        crate::indexer::probe_duration_ffprobe(&path)
                    } else {
                        None
                    };
                    let seg = Segment::new_local(
                        path,
                        root.as_deref(),
                        SegmentKind::Program,
                        dur,
                    );
                    let mode = st.mode;
                    let idx = st.scheduler.add_segment(mode, seg.clone());
                    if play_immediately {
                        let _ = st.scheduler.take_index(mode, idx);
                    }
                    seg
                };
                self.persist_quiet();
                if play_immediately && seg.is_playable() {
                    self.load_and_play_segment(seg, None, false)?;
                } else {
                    self.refresh_gapless_prefetch();
                    self.emit(CoreEvent::StateChanged);
                }
            }
            CoreCommand::OpenStreamUrl {
                url,
                title,
                play_immediately,
            } => {
                let trimmed = url.trim().to_string();
                if url::Url::parse(&trimmed).is_err() {
                    self.toast(ToastLevel::Error, format!("Invalid stream URL: {trimmed}"));
                    return Err(crate::error::AirDeckError::InvalidUrl(trimmed));
                }
                let seg = Segment::new_stream(trimmed, title, SegmentKind::Program);
                {
                    let mut st = self.state.write();
                    let mode = st.mode;
                    let idx = st.scheduler.add_segment(mode, seg.clone());
                    if play_immediately {
                        let _ = st.scheduler.take_index(mode, idx);
                    }
                }
                self.persist_quiet();
                if play_immediately {
                    self.load_and_play_segment(seg, None, false)?;
                } else {
                    self.refresh_gapless_prefetch();
                    self.emit(CoreEvent::StateChanged);
                }
            }
            CoreCommand::TakeSegment(id) => {
                let seg = {
                    let mut st = self.state.write();
                    st.commercials.cancel_break();
                    let mode = st.mode;
                    st.scheduler.take_segment(mode, id)
                };
                match seg {
                    Ok(segment) => {
                        self.load_and_play_segment(segment, None, false)?;
                    }
                    Err(err) => {
                        self.toast(ToastLevel::Warning, format!("Cannot TAKE segment: {err}"));
                        return Err(err);
                    }
                }
            }
            CoreCommand::TakeIndex(idx) => {
                let seg = {
                    let mut st = self.state.write();
                    st.commercials.cancel_break();
                    let mode = st.mode;
                    st.scheduler.take_index(mode, idx)
                };
                if let Ok(segment) = seg {
                    self.load_and_play_segment(segment, None, false)?;
                }
            }
            CoreCommand::NextSegment => {
                self.advance_next_manual()?;
            }
            CoreCommand::PrevSegment => {
                let prev = {
                    let mut st = self.state.write();
                    st.commercials.cancel_break();
                    let mode = st.mode;
                    st.scheduler.step_prev(mode)
                };
                if let Some(seg) = prev {
                    self.load_and_play_segment(seg, None, false)?;
                }
            }
            CoreCommand::AddToRundown(seg) => {
                {
                    let mut st = self.state.write();
                    let mode = st.mode;
                    st.scheduler.add_segment(mode, seg);
                }
                self.refresh_gapless_prefetch();
                self.persist_quiet();
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::AddToCommercialPool(mut seg) => {
                if !seg.kind.is_break_content() {
                    seg.kind = SegmentKind::Commercial;
                }
                seg.is_commercial_pod_clip = true;
                self.state.write().commercial_pool.push(seg);
                self.persist_quiet();
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::RemoveSegment(id) => {
                let mode = self.state.read().mode;
                self.state.write().scheduler.remove_segment(mode, id)?;
                self.refresh_gapless_prefetch();
                self.persist_quiet();
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::RemoveCommercialClip(id) => {
                self.state.write().commercial_pool.retain(|s| s.id != id);
                self.persist_quiet();
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::MoveSegment { from, to } => {
                let mode = self.state.read().mode;
                if self.state.write().scheduler.move_segment(mode, from, to) {
                    self.refresh_gapless_prefetch();
                    self.persist_quiet();
                    self.emit(CoreEvent::StateChanged);
                }
            }
            CoreCommand::MoveSegmentUp(id) => {
                let mode = self.state.read().mode;
                if self.state.write().scheduler.move_up(mode, id) {
                    self.refresh_gapless_prefetch();
                    self.persist_quiet();
                    self.emit(CoreEvent::StateChanged);
                }
            }
            CoreCommand::MoveSegmentDown(id) => {
                let mode = self.state.read().mode;
                if self.state.write().scheduler.move_down(mode, id) {
                    self.refresh_gapless_prefetch();
                    self.persist_quiet();
                    self.emit(CoreEvent::StateChanged);
                }
            }
            CoreCommand::CycleSegmentKind(id) => {
                let mode = self.state.read().mode;
                if self.state.write().scheduler.cycle_segment_kind(mode, id).is_some() {
                    self.persist_quiet();
                    self.emit(CoreEvent::StateChanged);
                }
            }
            CoreCommand::TriggerBreakNow { max_duration_secs } => {
                self.start_commercial_break(max_duration_secs, false)?;
            }
            CoreCommand::ReturnFromBreak => {
                self.return_from_break_now()?;
            }
            CoreCommand::ToggleBreak => {
                if self.state.read().commercials.is_in_break() {
                    self.return_from_break_now()?;
                } else {
                    self.start_commercial_break(None, false)?;
                }
            }
            CoreCommand::UpdateBreakPolicy(policy) => {
                self.state.write().break_policy = policy;
                self.persist_quiet();
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::CycleBugOpacity => {
                let next = {
                    let mut st = self.state.write();
                    st.overlays.bug_opacity = st.overlays.bug_opacity.cycle();
                    st.overlays.bug_opacity
                };
                self.persist_quiet();
                self.toast(ToastLevel::Info, format!("Channel Bug: {}", next.label()));
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::SetBugOpacity(op) => {
                self.state.write().overlays.bug_opacity = op;
                self.persist_quiet();
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::CycleCrtMode => {
                let next = {
                    let mut st = self.state.write();
                    st.overlays.crt_mode = st.overlays.crt_mode.cycle();
                    st.overlays.crt_mode
                };
                self.persist_quiet();
                self.toast(ToastLevel::Info, format!("CRT / Scanlines: {}", next.label()));
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::SetCrtMode(mode) => {
                self.state.write().overlays.crt_mode = mode;
                self.persist_quiet();
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::ToggleChyronEnabled => {
                let enabled = {
                    let mut st = self.state.write();
                    st.overlays.chyron_enabled = !st.overlays.chyron_enabled;
                    if !st.overlays.chyron_enabled {
                        st.chyron.visible = false;
                    }
                    st.overlays.chyron_enabled
                };
                self.persist_quiet();
                self.toast(
                    ToastLevel::Info,
                    format!("Lower-Third Chyron: {}", if enabled { "ON" } else { "OFF" }),
                );
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::ShowChyronNow => {
                let shown = {
                    let mut st = self.state.write();
                    let is_break = st.commercials.is_in_break();
                    if let Some(seg) = st.now_playing.clone() {
                        let prev = st.overlays.chyron_enabled;
                        st.overlays.chyron_enabled = true;
                        let c = st.trigger_chyron_for(&seg, is_break);
                        st.overlays.chyron_enabled = prev;
                        c
                    } else {
                        None
                    }
                };
                if let Some(chyron) = shown {
                    self.emit(CoreEvent::ChyronShown(chyron));
                    self.emit(CoreEvent::StateChanged);
                }
            }
            CoreCommand::SetCleanExternalFeed(clean) => {
                self.state.write().overlays.clean_external_display_feed = clean;
                self.persist_quiet();
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::AddIndexedFolder(folder) => {
                let canonical = folder.canonicalize().unwrap_or(folder);
                {
                    let mut st = self.state.write();
                    if !st.indexed_folders.contains(&canonical) {
                        st.indexed_folders.push(canonical);
                    }
                }
                self.rescan_and_rebind(true);
            }
            CoreCommand::RemoveIndexedFolder(folder) => {
                self.state.write().indexed_folders.retain(|f| f != &folder);
                self.rescan_and_rebind(false);
            }
            CoreCommand::RescanLibrary => {
                self.rescan_and_rebind(false);
            }
            CoreCommand::SaveSchedule => {
                let (store, sched) = {
                    let st = self.state.read();
                    (st.store.clone(), st.to_schedule())
                };
                store.save(&sched)?;
                self.toast(ToastLevel::Info, "Saved schedule to local config");
            }
            CoreCommand::ExportSchedule(dest) => {
                let (store, sched) = {
                    let st = self.state.read();
                    (st.store.clone(), st.to_schedule())
                };
                store.export_to(&sched, &dest)?;
                self.toast(
                    ToastLevel::Info,
                    format!("Exported schedule to {}", dest.display()),
                );
            }
            CoreCommand::ImportSchedule(src) => {
                let imported = self.state.read().store.import_from(&src)?;
                let (item_count, rebind) = {
                    let mut st = self.state.write();
                    let mut sched = imported;
                    let items = st.indexer.scan_all(&sched.indexed_folders);
                    let rebind = st.indexer.rebind_schedule(&mut sched, &items);
                    st.channel_label = sched.channel_label;
                    st.mode = sched.mode;
                    st.indexed_folders = sched.indexed_folders;
                    st.scheduler = RundownScheduler::new(sched.rundown, sched.standard_queue);
                    st.commercial_pool = sched.commercial_pool;
                    st.break_policy = sched.break_policy;
                    st.overlays = sched.overlays;
                    st.library_items = items;
                    st.rebind_report = rebind.clone();
                    (st.library_items.len(), rebind)
                };
                self.persist_quiet();
                self.emit(CoreEvent::LibraryIndexed {
                    item_count,
                    rebind: rebind.clone(),
                });
                if rebind.missing_count > 0 {
                    self.toast(
                        ToastLevel::Warning,
                        format!(
                            "Imported schedule ({} re-bound, {} missing files flagged)",
                            rebind.rebound_count, rebind.missing_count
                        ),
                    );
                } else {
                    self.toast(ToastLevel::Info, "Imported rundown schedule");
                }
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::UpdateDetectedDisplays(displays) => {
                let cast_state = {
                    let mut st = self.state.write();
                    st.cast.set_displays(displays);
                    st.cast.state.clone()
                };
                self.emit(CoreEvent::CastStateChanged(cast_state));
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::DiscoverCastTargets => {
                {
                    let mut st = self.state.write();
                    st.cast.state = CastState::Discovering;
                }
                self.emit(CoreEvent::CastStateChanged(CastState::Discovering));
                self.emit(CoreEvent::StateChanged);

                let targets = self.state.write().cast.discover(900);
                let new_state = self.state.read().cast.state.clone();
                self.emit(CoreEvent::CastStateChanged(new_state));
                self.toast(
                    ToastLevel::Info,
                    format!("Cast scan found {} target(s)", targets.len()),
                );
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::ConnectCastTarget(target_id) => {
                let res = {
                    let mut st = self.state.write();
                    let active = st.now_playing.clone();
                    let paused = st.paused;
                    st.cast.connect(&target_id, active.as_ref(), paused)
                };
                let cast_state = self.state.read().cast.state.clone();
                self.emit(CoreEvent::CastStateChanged(cast_state.clone()));
                match res {
                    Ok(_) => self.toast(ToastLevel::Info, cast_state.summary_text()),
                    Err(_) => self.toast(ToastLevel::Warning, cast_state.summary_text()),
                }
                self.emit(CoreEvent::StateChanged);
            }
            CoreCommand::DisconnectCast => {
                self.state.write().cast.disconnect();
                self.emit(CoreEvent::CastStateChanged(CastState::Idle));
                self.toast(ToastLevel::Info, "Stopped TV casting");
                self.emit(CoreEvent::StateChanged);
            }
        }
        Ok(())
    }

    fn load_and_play_segment(
        &self,
        segment: Segment,
        resume_pos: Option<f64>,
        is_break_clip: bool,
    ) -> Result<()> {
        let uri = segment.source.playback_uri();
        let chyron = {
            let mut st = self.state.write();
            st.suppress_next_eof = st.now_playing.is_some();
            st.now_playing = Some(segment.clone());
            st.paused = false;
            st.time_pos = resume_pos.unwrap_or(0.0);
            st.last_time_pos = st.time_pos;
            st.duration = segment.duration_secs.unwrap_or(0.0);
            st.prefetched_next_uri = None;
            let _ = st.cast.sync_segment(&segment, false);
            st.trigger_chyron_for(&segment, is_break_clip)
        };

        self.backend.load_uri(&uri, resume_pos)?;
        let _ = self.backend.set_paused(false);
        self.refresh_gapless_prefetch();

        self.emit(CoreEvent::SegmentChanged {
            segment,
            is_break_clip,
        });
        if let Some(c) = chyron {
            self.emit(CoreEvent::ChyronShown(c));
        }
        self.emit(CoreEvent::StateChanged);
        Ok(())
    }

    fn refresh_gapless_prefetch(&self) {
        let next_uri = {
            let mut st = self.state.write();
            let next = st.compute_gapless_prefetch_uri();
            st.prefetched_next_uri = next.clone();
            next
        };
        if let Err(err) = self.backend.set_gapless_next(next_uri.as_deref()) {
            debug!(error = %err, "gapless prefetch update skipped");
        }
    }

    fn start_commercial_break(
        &self,
        max_duration_override: Option<f64>,
        at_segment_boundary: bool,
    ) -> Result<()> {
        let (first_clip, clip_count, total_secs) = {
            let mut st = self.state.write();
            let pool = st.effective_commercial_pool();
            let policy = st.break_policy.clone();
            let return_target = if at_segment_boundary {
                ReturnTarget::AdvanceToNextSegment
            } else if let Some(active) = st.now_playing.as_ref() {
                ReturnTarget::ResumeSegment {
                    segment_id: active.id,
                    position_secs: st.time_pos,
                }
            } else {
                ReturnTarget::AdvanceToNextSegment
            };
            let first = match st.commercials.start_break_pod(
                &pool,
                &policy,
                return_target,
                max_duration_override,
            ) {
                Ok(c) => c,
                Err(err) => {
                    drop(st);
                    self.toast(
                        ToastLevel::Warning,
                        "No commercial/interlude clips available — add clips to the Ad Pool",
                    );
                    return Err(err);
                }
            };
            let snap = st.commercials.snapshot(&policy);
            (first, snap.clip_count, snap.total_secs)
        };

        self.emit(CoreEvent::BreakStarted {
            clip_count,
            total_secs,
        });
        self.toast(
            ToastLevel::Info,
            format!(
                "Entering AD BREAK ({clip_count} clip(s), {})",
                crate::model::format_timecode(total_secs)
            ),
        );
        self.load_and_play_segment(first_clip, None, true)?;
        Ok(())
    }

    fn return_from_break_now(&self) -> Result<()> {
        let target = self.state.write().commercials.cancel_break();
        let Some(return_target) = target else {
            return Ok(());
        };
        self.emit(CoreEvent::BreakEnded);
        self.toast(ToastLevel::Info, "Returning to broadcast program");
        self.execute_return_target(return_target)
    }

    fn execute_return_target(&self, return_target: ReturnTarget) -> Result<()> {
        match return_target {
            ReturnTarget::ResumeSegment {
                segment_id,
                position_secs,
            } => {
                let seg = {
                    let mut st = self.state.write();
                    let mode = st.mode;
                    st.scheduler
                        .take_segment(mode, segment_id)
                        .ok()
                        .or_else(|| st.scheduler.advance_next(mode))
                };
                if let Some(segment) = seg {
                    self.load_and_play_segment(segment, Some(position_secs), false)?;
                }
            }
            ReturnTarget::AdvanceToNextSegment => {
                let next = {
                    let mut st = self.state.write();
                    let mode = st.mode;
                    st.scheduler.advance_next(mode)
                };
                if let Some(segment) = next {
                    self.load_and_play_segment(segment, None, false)?;
                }
            }
        }
        Ok(())
    }

    fn advance_next_manual(&self) -> Result<()> {
        let in_break = self.state.read().commercials.is_in_break();
        if in_break {
            let res = self.state.write().commercials.advance_pod_clip();
            if let Some(PodAdvanceResult::NextClip(clip)) = res {
                return self.load_and_play_segment(clip, None, true);
            } else if let Some(PodAdvanceResult::ReturnToProgram(target)) = res {
                self.emit(CoreEvent::BreakEnded);
                return self.execute_return_target(target);
            }
        }

        let next = {
            let mut st = self.state.write();
            let mode = st.mode;
            st.scheduler.advance_next(mode)
        };
        if let Some(seg) = next {
            self.load_and_play_segment(seg, None, false)?;
        }
        Ok(())
    }

    fn rescan_and_rebind(&self, populate_if_empty: bool) {
        let (item_count, rebind) = {
            let mut st = self.state.write();
            let items = st.indexer.scan_all(&st.indexed_folders);
            let mut sched = st.to_schedule();
            let rebind = st.indexer.rebind_schedule(&mut sched, &items);
            st.scheduler.rundown = sched.rundown;
            st.scheduler.standard_queue = sched.standard_queue;
            st.commercial_pool = sched.commercial_pool;

            if populate_if_empty {
                for item in &items {
                    let already_in_rundown = st
                        .scheduler
                        .rundown
                        .iter()
                        .any(|s| s.source.playback_uri() == item.path.to_string_lossy());
                    let already_in_ads = st
                        .commercial_pool
                        .iter()
                        .any(|s| s.source.playback_uri() == item.path.to_string_lossy());
                    if item.suggested_kind.is_break_content() {
                        if !already_in_ads {
                            st.commercial_pool.push(item.to_segment(None));
                        }
                    } else if !already_in_rundown {
                        st.scheduler
                            .add_segment(OperatingMode::Channel, item.to_segment(None));
                    }
                }
            }

            st.library_items = items;
            st.rebind_report = rebind.clone();
            (st.library_items.len(), rebind)
        };

        self.persist_quiet();
        self.emit(CoreEvent::LibraryIndexed {
            item_count,
            rebind: rebind.clone(),
        });
        if rebind.missing_count > 0 {
            self.toast(
                ToastLevel::Warning,
                format!(
                    "Indexed {item_count} media files ({} re-bound, {} missing)",
                    rebind.rebound_count, rebind.missing_count
                ),
            );
        } else {
            self.toast(
                ToastLevel::Info,
                format!("Indexed {item_count} local media file(s)"),
            );
        }
        self.emit(CoreEvent::StateChanged);
    }

    fn handle_backend_event(&self, event: BackendEvent) {
        match event {
            BackendEvent::FileStarted { path } => {
                // Detect whether libmpv automatically performed a gapless handoff to our prefetched URI!
                let gapless_hit = {
                    let st = self.state.read();
                    match (&path, &st.prefetched_next_uri) {
                        (Some(p), Some(pref)) => p == pref,
                        _ => false,
                    }
                };
                if gapless_hit {
                    self.commit_gapless_transition();
                }
            }
            BackendEvent::FileLoaded { duration, .. } => {
                if let Some(dur) = duration.filter(|d| d.is_finite() && *d > 0.0) {
                    let mut st = self.state.write();
                    st.duration = dur;
                    if let Some(active_id) = st.now_playing.as_ref().map(|s| s.id) {
                        st.scheduler.update_duration(active_id, dur);
                        if let Some(np) = st.now_playing.as_mut() {
                            np.duration_secs = Some(dur);
                        }
                    }
                    let pos = st.time_pos;
                    st.commercials.update_clip_progress(pos, Some(dur));
                }
                self.emit(CoreEvent::StateChanged);
            }
            BackendEvent::TimePos(pos) => {
                let trigger_immediate_break = {
                    let mut st = self.state.write();
                    let delta = if pos >= st.last_time_pos && (pos - st.last_time_pos) < 5.0 {
                        pos - st.last_time_pos
                    } else {
                        0.0
                    };
                    st.time_pos = pos;
                    st.last_time_pos = pos;

                    if st.commercials.is_in_break() {
                        let dur = (st.duration > 0.0).then_some(st.duration);
                        st.commercials.update_clip_progress(pos, dur);
                        false
                    } else if st.mode == OperatingMode::Channel && !st.paused {
                        let policy = st.break_policy.clone();
                        let should_fire = st.commercials.record_program_progress(delta, &policy);
                        if should_fire && !st.effective_commercial_pool().is_empty() {
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };

                if trigger_immediate_break {
                    let _ = self.start_commercial_break(None, false);
                } else {
                    self.emit(CoreEvent::StateChanged);
                }
            }
            BackendEvent::Duration(dur) => {
                let mut st = self.state.write();
                st.duration = dur;
                if let Some(active_id) = st.now_playing.as_ref().map(|s| s.id) {
                    st.scheduler.update_duration(active_id, dur);
                }
                self.emit(CoreEvent::StateChanged);
            }
            BackendEvent::Paused(paused) => {
                self.state.write().paused = paused;
                self.emit(CoreEvent::StateChanged);
            }
            BackendEvent::Muted(muted) => {
                self.state.write().muted = muted;
                self.emit(CoreEvent::StateChanged);
            }
            BackendEvent::Volume(vol) => {
                self.state.write().volume = vol;
                self.emit(CoreEvent::StateChanged);
            }
            BackendEvent::EndOfFile { error } => {
                if let Some(err_msg) = error {
                    self.toast(ToastLevel::Warning, format!("Playback error: {err_msg}"));
                }
                let suppressed = {
                    let mut st = self.state.write();
                    let sup = st.suppress_next_eof;
                    st.suppress_next_eof = false;
                    sup
                };
                if suppressed {
                    return;
                }
                // If libmpv already has a prefetched URI queued, wait briefly for FileStarted gapless handoff;
                // if there's no prefetched URI (e.g., break boundary or mock backend), handle EOF transition now.
                let has_prefetch = self.state.read().prefetched_next_uri.is_some();
                if !has_prefetch {
                    self.handle_eof_transition();
                }
            }
            BackendEvent::PlaybackStopped => {
                let mut st = self.state.write();
                st.suppress_next_eof = false;
            }
            BackendEvent::Shutdown => {
                self.running.store(false, Ordering::Relaxed);
            }
        }
    }

    /// Invoked when libmpv gaplessly switches to the already-prefetched next entry in its playlist.
    fn commit_gapless_transition(&self) {
        let transition_info = {
            let mut st = self.state.write();
            st.prefetched_next_uri = None;
            st.time_pos = 0.0;
            st.last_time_pos = 0.0;
            let paused = st.paused;

            if st.commercials.is_in_break() {
                match st.commercials.advance_pod_clip() {
                    Some(PodAdvanceResult::NextClip(clip)) => {
                        st.now_playing = Some(clip.clone());
                        st.duration = clip.duration_secs.unwrap_or(0.0);
                        let _ = st.cast.sync_segment(&clip, paused);
                        let chyron = st.trigger_chyron_for(&clip, true);
                        Some((clip, true, false, chyron))
                    }
                    Some(PodAdvanceResult::ReturnToProgram(_)) => {
                        let mode = st.mode;
                        if let Some(seg) = st.scheduler.advance_next(mode) {
                            st.now_playing = Some(seg.clone());
                            st.duration = seg.duration_secs.unwrap_or(0.0);
                            let _ = st.cast.sync_segment(&seg, paused);
                            let chyron = st.trigger_chyron_for(&seg, false);
                            Some((seg, false, true, chyron))
                        } else {
                            None
                        }
                    }
                    None => None,
                }
            } else {
                let mode = st.mode;
                if let Some(seg) = st.scheduler.advance_next(mode) {
                    st.now_playing = Some(seg.clone());
                    st.duration = seg.duration_secs.unwrap_or(0.0);
                    let _ = st.cast.sync_segment(&seg, paused);
                    let chyron = st.trigger_chyron_for(&seg, false);
                    Some((seg, false, false, chyron))
                } else {
                    None
                }
            }
        };

        if let Some((segment, is_break_clip, ended_break, chyron)) = transition_info {
            self.refresh_gapless_prefetch();
            if ended_break {
                self.emit(CoreEvent::BreakEnded);
            }
            self.emit(CoreEvent::SegmentChanged {
                segment,
                is_break_clip,
            });
            if let Some(c) = chyron {
                self.emit(CoreEvent::ChyronShown(c));
            }
            self.emit(CoreEvent::StateChanged);
        }
    }

    /// Invoked on EOF when transitioning across a break boundary or non-prefetched handoff.
    fn handle_eof_transition(&self) {
        let in_break = self.state.read().commercials.is_in_break();
        if in_break {
            let res = self.state.write().commercials.advance_pod_clip();
            match res {
                Some(PodAdvanceResult::NextClip(clip)) => {
                    let _ = self.load_and_play_segment(clip, None, true);
                    return;
                }
                Some(PodAdvanceResult::ReturnToProgram(target)) => {
                    self.emit(CoreEvent::BreakEnded);
                    let _ = self.execute_return_target(target);
                    return;
                }
                None => {}
            }
        }

        // Check if a scheduled break is pending at this segment boundary in Channel mode
        let should_break = {
            let st = self.state.read();
            st.mode == OperatingMode::Channel
                && st.commercials.should_fire_at_boundary(&st.break_policy)
                && !st.effective_commercial_pool().is_empty()
        };
        if should_break {
            let _ = self.start_commercial_break(None, true);
            return;
        }

        let next = {
            let mut st = self.state.write();
            let mode = st.mode;
            st.scheduler.advance_next(mode)
        };
        if let Some(seg) = next {
            let _ = self.load_and_play_segment(seg, None, false);
        } else {
            self.state.write().now_playing = None;
            self.emit(CoreEvent::StateChanged);
        }
    }

    fn handle_timer_tick(&self) {
        let dismissed = {
            let mut st = self.state.write();
            if st.chyron.visible {
                if let Some(started) = st.chyron_started_at {
                    let elapsed = started.elapsed().as_secs_f64();
                    let dur = st.overlays.chyron_duration_secs.max(1.0);
                    if elapsed >= dur {
                        st.chyron.visible = false;
                        st.chyron.remaining_secs = 0.0;
                        st.chyron_started_at = None;
                        true
                    } else {
                        st.chyron.remaining_secs = (dur - elapsed).max(0.0);
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            }
        };

        if dismissed {
            self.emit(CoreEvent::ChyronDismissed);
            self.emit(CoreEvent::StateChanged);
        }
    }

    fn persist_quiet(&self) {
        let (store, sched) = {
            let st = self.state.read();
            (st.store.clone(), st.to_schedule())
        };
        if let Err(err) = store.save(&sched) {
            warn!(error = %err, "failed to persist schedule");
        }
    }

    pub fn shutdown(&self) {
        self.persist_quiet();
        self.state.write().cast.disconnect();
        self.running.store(false, Ordering::Relaxed);
        self.backend.wakeup();
        if let Some(handle) = self.event_thread.lock().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AirDeckCore {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        self.backend.wakeup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mpv::MockPlaybackBackend;
    use tempfile::TempDir;

    #[test]
    fn core_engine_drives_rundown_breaks_overlays_and_chyron() {
        let tmp = TempDir::new().unwrap();
        let store = ScheduleStore::with_dir(tmp.path().to_path_buf());
        let mock = MockPlaybackBackend::new();
        let core = AirDeckCore::start_with_backend(mock.clone(), store, false).unwrap();

        let seg1 = Segment::new_stream(
            "https://example.com/show1.mp4",
            Some("Midnight Feature".to_string()),
            SegmentKind::Program,
        );
        let seg2 = Segment::new_stream(
            "https://example.com/show2.mp4",
            Some("Late News".to_string()),
            SegmentKind::Program,
        );
        let mut ad1 = Segment::new_stream(
            "https://example.com/ad1.mp4",
            Some("Retro Synth Spot".to_string()),
            SegmentKind::Commercial,
        );
        ad1.duration_secs = Some(20.0);

        core.dispatch(CoreCommand::AddToRundown(seg1.clone())).unwrap();
        core.dispatch(CoreCommand::AddToRundown(seg2.clone())).unwrap();
        core.dispatch(CoreCommand::AddToCommercialPool(ad1.clone())).unwrap();

        // Direct TAKE on show1 triggers playback, chyron, and gapless prefetch of show2
        core.dispatch(CoreCommand::TakeSegment(seg1.id)).unwrap();
        let snap = core.snapshot();
        assert_eq!(snap.air_status, AirStatus::OnAir);
        assert_eq!(snap.now_playing.as_ref().unwrap().id, seg1.id);
        assert!(snap.chyron.visible);
        assert_eq!(
            mock.prefetched.lock().as_deref(),
            Some("https://example.com/show2.mp4")
        );

        // Trigger on-demand commercial break
        core.dispatch(CoreCommand::TriggerBreakNow {
            max_duration_secs: Some(90.0),
        })
        .unwrap();
        let snap = core.snapshot();
        assert_eq!(snap.air_status, AirStatus::AdBreak);
        assert!(snap.break_status.in_break);
        assert_eq!(snap.now_playing.as_ref().unwrap().title, "Retro Synth Spot");

        // Return from break resumes Midnight Feature
        core.dispatch(CoreCommand::ReturnFromBreak).unwrap();
        let snap = core.snapshot();
        assert_eq!(snap.air_status, AirStatus::OnAir);
        assert_eq!(snap.now_playing.as_ref().unwrap().id, seg1.id);

        // Cycle overlays
        core.dispatch(CoreCommand::CycleBugOpacity).unwrap();
        assert_eq!(core.snapshot().overlays.bug_opacity, BugOpacity::Subtle30);
        core.dispatch(CoreCommand::CycleCrtMode).unwrap();
        assert_eq!(core.snapshot().overlays.crt_mode, CrtMode::Off);

        core.shutdown();
    }
}
