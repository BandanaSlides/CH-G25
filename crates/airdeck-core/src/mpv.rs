use crate::error::{AirDeckError, Result};
use crate::mpv_ffi::{self as ffi, mpv_handle, mpv_render_context};
use libc::{c_char, c_double, c_int, c_void};
use parking_lot::Mutex;
use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::Arc;
use tracing::{debug, warn};

/// Video/audio output configuration for initializing libmpv.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MpvOutputMode {
    /// Embed OpenGL video inside a GUI widget (`vo=libmpv`, hardware decode `auto-safe`, PipeWire/PulseAudio).
    EmbeddedOpenGl,
    /// Audio-only playback for the terminal TUI (`vid=no`, `vo=null`, PipeWire/PulseAudio).
    HeadlessAudio,
    /// Completely silent/null output for automated integration tests (`vo=null`, `ao=null`).
    HeadlessNull,
}

/// Low-level playback events emitted by the backend to `AirDeckCore`.
#[derive(Debug, Clone)]
pub enum BackendEvent {
    FileStarted { path: Option<String> },
    FileLoaded { path: Option<String>, duration: Option<f64> },
    TimePos(f64),
    Duration(f64),
    Paused(bool),
    Muted(bool),
    Volume(f64),
    EndOfFile { error: Option<String> },
    PlaybackStopped,
    Shutdown,
}

/// Abstract playback backend so `AirDeckCore` can drive real `libmpv` or deterministic mocks in unit tests.
pub trait PlaybackBackend: Send + Sync {
    fn load_uri(&self, uri: &str, start_pos_secs: Option<f64>) -> Result<()>;
    /// Prefetch the next URI into the backend playlist for gapless transitions.
    fn set_gapless_next(&self, uri: Option<&str>) -> Result<()>;
    fn stop(&self) -> Result<()>;
    fn set_paused(&self, paused: bool) -> Result<()>;
    fn seek_absolute(&self, secs: f64) -> Result<()>;
    fn seek_relative(&self, delta_secs: f64) -> Result<()>;
    fn set_volume(&self, volume: f64) -> Result<()>;
    fn set_muted(&self, muted: bool) -> Result<()>;
    fn poll_event(&self, timeout_secs: f64) -> Option<BackendEvent>;
    fn wakeup(&self);
    /// Optional downcast hook for GTK4 to attach its OpenGL render context.
    fn as_mpv(&self) -> Option<&MpvBackend> {
        None
    }
}

struct RenderContextHolder {
    ctx: *mut mpv_render_context,
    /// Keeps the boxed Rust wakeup closure alive until render context is freed.
    _callback_box: Option<*mut Box<dyn Fn() + Send + Sync>>,
}

// Safety: mpv_render_context is only invoked on the GL thread; access is guarded by Mutex.
unsafe impl Send for RenderContextHolder {}
unsafe impl Sync for RenderContextHolder {}

/// Real native `libmpv` playback engine supporting hardware-accelerated OpenGL compositing,
/// gapless playlist handoffs, PipeWire/PulseAudio routing, and broad container/stream decoding.
pub struct MpvBackend {
    handle: *mut mpv_handle,
    cmd_lock: Mutex<()>,
    render_ctx: Mutex<Option<RenderContextHolder>>,
    prefetched_uri: Mutex<Option<String>>,
    api_version: u64,
}

// Safety: libmpv `mpv_handle` is explicitly documented as thread-safe across calls.
unsafe impl Send for MpvBackend {}
unsafe impl Sync for MpvBackend {}

impl MpvBackend {
    pub fn new(mode: MpvOutputMode) -> Result<Self> {
        unsafe {
            // libmpv requires LC_NUMERIC="C" (especially critical when hosted inside GTK4).
            let c_locale = CString::new("C").unwrap();
            libc::setlocale(libc::LC_NUMERIC, c_locale.as_ptr());

            let api_version = ffi::mpv_client_api_version();
            let handle = ffi::mpv_create();
            if handle.is_null() {
                return Err(AirDeckError::Mpv {
                    code: -1,
                    message: "mpv_create() returned null".to_string(),
                });
            }

            let backend = Self {
                handle,
                cmd_lock: Mutex::new(()),
                render_ctx: Mutex::new(None),
                prefetched_uri: Mutex::new(None),
                api_version,
            };

            // Core broadcast-tuned libmpv options
            backend.set_option_str("terminal", "no")?;
            backend.set_option_str("input-default-bindings", "no")?;
            backend.set_option_str("input-vo-keyboard", "no")?;
            backend.set_option_str("osc", "no")?;
            backend.set_option_str("osd-level", "0")?;
            backend.set_option_str("idle", "yes")?;
            backend.set_option_str("keep-open", "no")?;
            // Gapless audio + next-item prefetching for seamless segment/commercial handoffs
            backend.set_option_str("gapless-audio", "yes")?;
            backend.set_option_str("prefetch-playlist", "yes")?;
            backend.set_option_str("cache", "yes")?;
            backend.set_option_str("demuxer-max-bytes", "64MiB")?;
            backend.set_option_str("demuxer-readahead-secs", "12")?;

            match mode {
                MpvOutputMode::EmbeddedOpenGl => {
                    backend.set_option_str("vo", "libmpv")?;
                    backend.set_option_str("hwdec", "auto-safe")?;
                    backend.set_option_str("video-sync", "audio")?;
                    backend.set_option_str("ao", "pipewire,pulse,alsa,null")?;
                }
                MpvOutputMode::HeadlessAudio => {
                    backend.set_option_str("vid", "no")?;
                    backend.set_option_str("vo", "null")?;
                    backend.set_option_str("ao", "pipewire,pulse,alsa,null")?;
                }
                MpvOutputMode::HeadlessNull => {
                    backend.set_option_str("vid", "no")?;
                    backend.set_option_str("vo", "null")?;
                    backend.set_option_str("ao", "null")?;
                    backend.set_option_str("untimed", "no")?;
                }
            }

            let rc = ffi::mpv_initialize(handle);
            check_mpv(rc)?;

            // Observe key playback properties asynchronously
            backend.observe_property(1, "time-pos", ffi::MPV_FORMAT_DOUBLE)?;
            backend.observe_property(2, "duration", ffi::MPV_FORMAT_DOUBLE)?;
            backend.observe_property(3, "pause", ffi::MPV_FORMAT_FLAG)?;
            backend.observe_property(4, "mute", ffi::MPV_FORMAT_FLAG)?;
            backend.observe_property(5, "volume", ffi::MPV_FORMAT_DOUBLE)?;

            debug!(api_version = backend.api_version, ?mode, "libmpv initialized");
            Ok(backend)
        }
    }

    pub fn api_version(&self) -> u64 {
        self.api_version
    }

    pub fn current_prefetched_uri(&self) -> Option<String> {
        self.prefetched_uri.lock().clone()
    }

    fn set_option_str(&self, name: &str, value: &str) -> Result<()> {
        let c_name = CString::new(name).unwrap();
        let c_val = CString::new(value).unwrap();
        let rc = unsafe { ffi::mpv_set_option_string(self.handle, c_name.as_ptr(), c_val.as_ptr()) };
        if rc < 0 {
            warn!(option = name, value, rc, "libmpv ignored optional setting");
        }
        Ok(())
    }

    fn observe_property(&self, userdata: u64, name: &str, format: c_int) -> Result<()> {
        let c_name = CString::new(name).unwrap();
        let rc = unsafe { ffi::mpv_observe_property(self.handle, userdata, c_name.as_ptr(), format) };
        check_mpv(rc)
    }

    fn run_command(&self, args: &[&str]) -> Result<()> {
        let _guard = self.cmd_lock.lock();
        let c_args: Vec<CString> = args
            .iter()
            .map(|s| CString::new(*s).unwrap_or_else(|_| CString::new("").unwrap()))
            .collect();
        let mut ptrs: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(ptr::null());
        let rc = unsafe { ffi::mpv_command(self.handle, ptrs.as_ptr()) };
        check_mpv(rc)
    }

    pub fn get_property_string(&self, name: &str) -> Option<String> {
        let c_name = CString::new(name).ok()?;
        unsafe {
            let ptr = ffi::mpv_get_property_string(self.handle, c_name.as_ptr());
            if ptr.is_null() {
                return None;
            }
            let s = CStr::from_ptr(ptr).to_string_lossy().into_owned();
            ffi::mpv_free(ptr as *mut c_void);
            Some(s)
        }
    }

    pub fn get_property_f64(&self, name: &str) -> Option<f64> {
        let c_name = CString::new(name).ok()?;
        let mut val: c_double = 0.0;
        let rc = unsafe {
            ffi::mpv_get_property(
                self.handle,
                c_name.as_ptr(),
                ffi::MPV_FORMAT_DOUBLE,
                (&mut val as *mut c_double).cast(),
            )
        };
        if rc >= 0 {
            Some(val)
        } else {
            None
        }
    }

    /// Initialize libmpv's OpenGL render context on the active GL thread (e.g., inside `gtk4::GLArea::realize`).
    ///
    /// # Safety
    /// Must be called with a valid current OpenGL context.
    pub unsafe fn init_opengl_render_context(
        &self,
        get_proc_address: ffi::mpv_opengl_get_proc_addr_fn,
        get_proc_address_ctx: *mut c_void,
        on_update: Box<dyn Fn() + Send + Sync>,
    ) -> Result<()> {
        self.free_opengl_render_context();

        let api_type = CString::new("opengl").unwrap();
        let mut gl_init = ffi::mpv_opengl_init_params {
            get_proc_address,
            get_proc_address_ctx,
        };
        let mut params = [
            ffi::mpv_render_param {
                r#type: ffi::MPV_RENDER_PARAM_API_TYPE,
                data: api_type.as_ptr() as *mut c_void,
            },
            ffi::mpv_render_param {
                r#type: ffi::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: (&mut gl_init as *mut ffi::mpv_opengl_init_params).cast(),
            },
            ffi::mpv_render_param {
                r#type: ffi::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];

        let mut render_ctx: *mut mpv_render_context = ptr::null_mut();
        let rc = ffi::mpv_render_context_create(&mut render_ctx, self.handle, params.as_mut_ptr());
        check_mpv(rc)?;

        let cb_ptr = Box::into_raw(Box::new(on_update));
        ffi::mpv_render_context_set_update_callback(
            render_ctx,
            Some(trampoline_render_update),
            cb_ptr.cast(),
        );

        *self.render_ctx.lock() = Some(RenderContextHolder {
            ctx: render_ctx,
            _callback_box: Some(cb_ptr),
        });
        debug!("libmpv OpenGL render context initialized");
        Ok(())
    }

    /// Render the current video frame into the given OpenGL FBO.
    ///
    /// # Safety
    /// Must be called on the OpenGL context thread while the context is current.
    pub unsafe fn render_opengl_fbo(
        &self,
        fbo: i32,
        width: i32,
        height: i32,
        flip_y: bool,
    ) -> Result<bool> {
        let guard = self.render_ctx.lock();
        let Some(holder) = guard.as_ref() else {
            return Ok(false);
        };
        let _flags = ffi::mpv_render_context_update(holder.ctx);

        let mut opengl_fbo = ffi::mpv_opengl_fbo {
            fbo,
            w: width.max(1),
            h: height.max(1),
            internal_format: 0,
        };
        let mut flip: c_int = if flip_y { 1 } else { 0 };
        let mut block: c_int = 0;

        let mut params = [
            ffi::mpv_render_param {
                r#type: ffi::MPV_RENDER_PARAM_OPENGL_FBO,
                data: (&mut opengl_fbo as *mut ffi::mpv_opengl_fbo).cast(),
            },
            ffi::mpv_render_param {
                r#type: ffi::MPV_RENDER_PARAM_FLIP_Y,
                data: (&mut flip as *mut c_int).cast(),
            },
            ffi::mpv_render_param {
                r#type: ffi::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: (&mut block as *mut c_int).cast(),
            },
            ffi::mpv_render_param {
                r#type: ffi::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];

        let rc = ffi::mpv_render_context_render(holder.ctx, params.as_mut_ptr());
        check_mpv(rc)?;
        Ok(true)
    }

    pub fn report_opengl_swap(&self) {
        let guard = self.render_ctx.lock();
        if let Some(holder) = guard.as_ref() {
            unsafe {
                ffi::mpv_render_context_report_swap(holder.ctx);
            }
        }
    }

    /// Tear down the OpenGL render context (call from `GLArea::unrealize` while context is current).
    ///
    /// # Safety
    /// Must be called on the OpenGL context thread.
    pub unsafe fn free_opengl_render_context(&self) {
        let old = self.render_ctx.lock().take();
        if let Some(holder) = old {
            ffi::mpv_render_context_set_update_callback(holder.ctx, None, ptr::null_mut());
            ffi::mpv_render_context_free(holder.ctx);
            if let Some(cb_ptr) = holder._callback_box {
                drop(Box::from_raw(cb_ptr));
            }
        }
    }
}

unsafe extern "C" fn trampoline_render_update(cb_ctx: *mut c_void) {
    if cb_ctx.is_null() {
        return;
    }
    let cb = &*(cb_ctx as *const Box<dyn Fn() + Send + Sync>);
    cb();
}

impl PlaybackBackend for MpvBackend {
    fn load_uri(&self, uri: &str, start_pos_secs: Option<f64>) -> Result<()> {
        *self.prefetched_uri.lock() = None;
        // Clear any pending prefetched tail before replacing the active item.
        let _ = self.run_command(&["playlist-clear"]);
        if let Some(pos) = start_pos_secs.filter(|p| p.is_finite() && *p > 0.2) {
            let start_opt = format!("start={pos:.3}");
            // mpv 0.37+: loadfile <url> replace <index> <options> or via start property
            // Setting `start` option via loadfile options works across mpv 0.35-0.39 cleanly when
            // using `start` property before loadfile or seek after loadfile.
            let c_start = CString::new("start").unwrap();
            let c_val = CString::new(format!("{pos:.3}")).unwrap();
            unsafe {
                ffi::mpv_set_property_string(self.handle, c_start.as_ptr(), c_val.as_ptr());
            }
            let res = self.run_command(&["loadfile", uri, "replace"]);
            // Reset start option so subsequent files start at 0
            let c_none = CString::new("none").unwrap();
            unsafe {
                ffi::mpv_set_property_string(self.handle, c_start.as_ptr(), c_none.as_ptr());
            }
            let _ = start_opt;
            res
        } else {
            let c_start = CString::new("start").unwrap();
            let c_none = CString::new("none").unwrap();
            unsafe {
                ffi::mpv_set_property_string(self.handle, c_start.as_ptr(), c_none.as_ptr());
            }
            self.run_command(&["loadfile", uri, "replace"])
        }
    }

    fn set_gapless_next(&self, uri: Option<&str>) -> Result<()> {
        // Clear non-current playlist entries first so only the single desired next segment is prefetched.
        let _ = self.run_command(&["playlist-clear"]);
        if let Some(next_uri) = uri {
            self.run_command(&["loadfile", next_uri, "append"])?;
            *self.prefetched_uri.lock() = Some(next_uri.to_string());
        } else {
            *self.prefetched_uri.lock() = None;
        }
        Ok(())
    }

    fn stop(&self) -> Result<()> {
        *self.prefetched_uri.lock() = None;
        self.run_command(&["stop"])
    }

    fn set_paused(&self, paused: bool) -> Result<()> {
        let c_name = CString::new("pause").unwrap();
        let mut flag: c_int = if paused { 1 } else { 0 };
        let rc = unsafe {
            ffi::mpv_set_property(
                self.handle,
                c_name.as_ptr(),
                ffi::MPV_FORMAT_FLAG,
                (&mut flag as *mut c_int).cast(),
            )
        };
        check_mpv(rc)
    }

    fn seek_absolute(&self, secs: f64) -> Result<()> {
        let clamped = secs.max(0.0);
        let pos_str = format!("{clamped:.3}");
        self.run_command(&["seek", &pos_str, "absolute"])
    }

    fn seek_relative(&self, delta_secs: f64) -> Result<()> {
        let delta_str = format!("{delta_secs:.3}");
        self.run_command(&["seek", &delta_str, "relative"])
    }

    fn set_volume(&self, volume: f64) -> Result<()> {
        let c_name = CString::new("volume").unwrap();
        let mut val: c_double = volume.clamp(0.0, 150.0);
        let rc = unsafe {
            ffi::mpv_set_property(
                self.handle,
                c_name.as_ptr(),
                ffi::MPV_FORMAT_DOUBLE,
                (&mut val as *mut c_double).cast(),
            )
        };
        check_mpv(rc)
    }

    fn set_muted(&self, muted: bool) -> Result<()> {
        let c_name = CString::new("mute").unwrap();
        let mut flag: c_int = if muted { 1 } else { 0 };
        let rc = unsafe {
            ffi::mpv_set_property(
                self.handle,
                c_name.as_ptr(),
                ffi::MPV_FORMAT_FLAG,
                (&mut flag as *mut c_int).cast(),
            )
        };
        check_mpv(rc)
    }

    fn poll_event(&self, timeout_secs: f64) -> Option<BackendEvent> {
        unsafe {
            let ev_ptr = ffi::mpv_wait_event(self.handle, timeout_secs);
            if ev_ptr.is_null() {
                return None;
            }
            let ev = &*ev_ptr;
            match ev.event_id {
                ffi::MPV_EVENT_NONE => None,
                ffi::MPV_EVENT_SHUTDOWN => Some(BackendEvent::Shutdown),
                ffi::MPV_EVENT_START_FILE => {
                    let path = self.get_property_string("path");
                    Some(BackendEvent::FileStarted { path })
                }
                ffi::MPV_EVENT_FILE_LOADED => {
                    let path = self.get_property_string("path");
                    let duration = self.get_property_f64("duration");
                    Some(BackendEvent::FileLoaded { path, duration })
                }
                ffi::MPV_EVENT_END_FILE => {
                    if ev.data.is_null() {
                        return Some(BackendEvent::EndOfFile { error: None });
                    }
                    let end = &*(ev.data as *const ffi::mpv_event_end_file);
                    match end.reason {
                        ffi::MPV_END_FILE_REASON_EOF => Some(BackendEvent::EndOfFile { error: None }),
                        ffi::MPV_END_FILE_REASON_ERROR => {
                            let msg = mpv_error_str(end.error);
                            Some(BackendEvent::EndOfFile { error: Some(msg) })
                        }
                        ffi::MPV_END_FILE_REASON_STOP => Some(BackendEvent::PlaybackStopped),
                        ffi::MPV_END_FILE_REASON_QUIT => Some(BackendEvent::Shutdown),
                        _ => None,
                    }
                }
                ffi::MPV_EVENT_PROPERTY_CHANGE => {
                    if ev.data.is_null() {
                        return None;
                    }
                    let prop = &*(ev.data as *const ffi::mpv_event_property);
                    if prop.data.is_null() {
                        return None;
                    }
                    match ev.reply_userdata {
                        1 if prop.format == ffi::MPV_FORMAT_DOUBLE => {
                            let val = *(prop.data as *const c_double);
                            Some(BackendEvent::TimePos(val))
                        }
                        2 if prop.format == ffi::MPV_FORMAT_DOUBLE => {
                            let val = *(prop.data as *const c_double);
                            Some(BackendEvent::Duration(val))
                        }
                        3 if prop.format == ffi::MPV_FORMAT_FLAG => {
                            let flag = *(prop.data as *const c_int) != 0;
                            Some(BackendEvent::Paused(flag))
                        }
                        4 if prop.format == ffi::MPV_FORMAT_FLAG => {
                            let flag = *(prop.data as *const c_int) != 0;
                            Some(BackendEvent::Muted(flag))
                        }
                        5 if prop.format == ffi::MPV_FORMAT_DOUBLE => {
                            let val = *(prop.data as *const c_double);
                            Some(BackendEvent::Volume(val))
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        }
    }

    fn wakeup(&self) {
        unsafe {
            ffi::mpv_wakeup(self.handle);
        }
    }

    fn as_mpv(&self) -> Option<&MpvBackend> {
        Some(self)
    }
}

impl Drop for MpvBackend {
    fn drop(&mut self) {
        unsafe {
            self.free_opengl_render_context();
            if !self.handle.is_null() {
                ffi::mpv_terminate_destroy(self.handle);
                self.handle = ptr::null_mut();
            }
        }
    }
}

fn mpv_error_str(code: c_int) -> String {
    unsafe {
        let ptr = ffi::mpv_error_string(code);
        if ptr.is_null() {
            format!("unknown mpv error {code}")
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

fn check_mpv(code: c_int) -> Result<()> {
    if code >= 0 {
        Ok(())
    } else {
        Err(AirDeckError::Mpv {
            code,
            message: mpv_error_str(code),
        })
    }
}

/// Deterministic mock backend for fast unit testing of `AirDeckCore` without audio/video hardware.
#[derive(Default)]
pub struct MockPlaybackBackend {
    pub loaded: Mutex<Vec<(String, Option<f64>)>>,
    pub prefetched: Mutex<Option<String>>,
    pub paused: Mutex<bool>,
    pub muted: Mutex<bool>,
    pub volume: Mutex<f64>,
    pub events_tx: Option<crossbeam_channel::Sender<BackendEvent>>,
    pub events_rx: Option<crossbeam_channel::Receiver<BackendEvent>>,
}

impl MockPlaybackBackend {
    pub fn new() -> Arc<Self> {
        let (tx, rx) = crossbeam_channel::unbounded();
        Arc::new(Self {
            loaded: Mutex::new(Vec::new()),
            prefetched: Mutex::new(None),
            paused: Mutex::new(false),
            muted: Mutex::new(false),
            volume: Mutex::new(85.0),
            events_tx: Some(tx),
            events_rx: Some(rx),
        })
    }

    pub fn push_event(&self, ev: BackendEvent) {
        if let Some(tx) = &self.events_tx {
            let _ = tx.send(ev);
        }
    }
}

impl PlaybackBackend for MockPlaybackBackend {
    fn load_uri(&self, uri: &str, start_pos_secs: Option<f64>) -> Result<()> {
        self.loaded.lock().push((uri.to_string(), start_pos_secs));
        self.push_event(BackendEvent::FileStarted {
            path: Some(uri.to_string()),
        });
        self.push_event(BackendEvent::FileLoaded {
            path: Some(uri.to_string()),
            duration: Some(30.0),
        });
        Ok(())
    }

    fn set_gapless_next(&self, uri: Option<&str>) -> Result<()> {
        *self.prefetched.lock() = uri.map(str::to_string);
        Ok(())
    }

    fn stop(&self) -> Result<()> {
        self.push_event(BackendEvent::PlaybackStopped);
        Ok(())
    }

    fn set_paused(&self, paused: bool) -> Result<()> {
        *self.paused.lock() = paused;
        self.push_event(BackendEvent::Paused(paused));
        Ok(())
    }

    fn seek_absolute(&self, secs: f64) -> Result<()> {
        self.push_event(BackendEvent::TimePos(secs.max(0.0)));
        Ok(())
    }

    fn seek_relative(&self, _delta_secs: f64) -> Result<()> {
        Ok(())
    }

    fn set_volume(&self, volume: f64) -> Result<()> {
        *self.volume.lock() = volume;
        self.push_event(BackendEvent::Volume(volume));
        Ok(())
    }

    fn set_muted(&self, muted: bool) -> Result<()> {
        *self.muted.lock() = muted;
        self.push_event(BackendEvent::Muted(muted));
        Ok(())
    }

    fn poll_event(&self, timeout_secs: f64) -> Option<BackendEvent> {
        let rx = self.events_rx.as_ref()?;
        let dur = std::time::Duration::from_secs_f64(timeout_secs.max(0.01));
        rx.recv_timeout(dur).ok()
    }

    fn wakeup(&self) {}
}
