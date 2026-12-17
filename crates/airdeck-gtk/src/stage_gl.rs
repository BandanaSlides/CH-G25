use airdeck_core::{AirDeckCore, CrtMode};
use glow::HasContext;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::GLArea;
use libc::{c_char, c_void};
use parking_lot::Mutex;
use std::cell::RefCell;
use std::ffi::CString;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use tracing::{debug, error, warn};

const VERTEX_SHADER_GL33: &str = r#"#version 330 core
out vec2 v_uv;
void main() {
    vec2 pos = vec2(float((gl_VertexID & 1) << 2) - 1.0, float((gl_VertexID & 2) << 1) - 1.0);
    v_uv = pos * 0.5 + 0.5;
    gl_Position = vec4(pos, 0.0, 1.0);
}
"#;

const FRAGMENT_SHADER_GL33: &str = r#"#version 330 core
in vec2 v_uv;
out vec4 frag_color;
uniform sampler2D u_tex;
uniform vec2 u_resolution;
uniform float u_intensity;

void main() {
    vec2 uv = v_uv;
    // Gentle barrel micro-curvature only when FULL CRT mode is active
    if (u_intensity > 0.7) {
        vec2 centered = uv * 2.0 - 1.0;
        float r2 = dot(centered, centered);
        centered *= 1.0 + 0.025 * r2 * u_intensity;
        uv = centered * 0.5 + 0.5;
        if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0) {
            frag_color = vec4(0.02, 0.025, 0.035, 1.0);
            return;
        }
    }

    vec3 col = texture(u_tex, uv).rgb;

    if (u_intensity > 0.01) {
        // Horizontal CRT scanlines scaled nicely to output vertical resolution
        float line_density = max(240.0, min(u_resolution.y * 0.5, 540.0));
        float scan = sin(uv.y * line_density * 3.14159265 * 2.0);
        float scan_weight = mix(0.0, 0.16, u_intensity);
        col *= 1.0 - scan_weight * (0.5 - 0.5 * scan);

        // Subtle RGB aperture grille micro-texture in FULL mode
        if (u_intensity > 0.7) {
            float sub = mod(gl_FragCoord.x, 3.0);
            vec3 mask = vec3(
                sub < 1.0 ? 1.04 : 0.96,
                (sub >= 1.0 && sub < 2.0) ? 1.04 : 0.96,
                sub >= 2.0 ? 1.04 : 0.96
            );
            col *= mix(vec3(1.0), mask, 0.45 * u_intensity);
        }

        // Soft broadcast vignette
        vec2 vig_uv = uv * (1.0 - uv.yx);
        float vig = pow(max(vig_uv.x * vig_uv.y * 15.0, 0.0), 0.18 * u_intensity);
        col *= mix(1.0, clamp(vig, 0.65, 1.0), u_intensity * 0.85);
    }

    frag_color = vec4(col, 1.0);
}
"#;

const VERTEX_SHADER_ES3: &str = r#"#version 300 es
precision highp float;
out vec2 v_uv;
void main() {
    vec2 pos = vec2(float((gl_VertexID & 1) << 2) - 1.0, float((gl_VertexID & 2) << 1) - 1.0);
    v_uv = pos * 0.5 + 0.5;
    gl_Position = vec4(pos, 0.0, 1.0);
}
"#;

const FRAGMENT_SHADER_ES3: &str = r#"#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 frag_color;
uniform sampler2D u_tex;
uniform vec2 u_resolution;
uniform float u_intensity;

void main() {
    vec2 uv = v_uv;
    if (u_intensity > 0.7) {
        vec2 centered = uv * 2.0 - 1.0;
        float r2 = dot(centered, centered);
        centered *= 1.0 + 0.025 * r2 * u_intensity;
        uv = centered * 0.5 + 0.5;
        if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0) {
            frag_color = vec4(0.02, 0.025, 0.035, 1.0);
            return;
        }
    }

    vec3 col = texture(u_tex, uv).rgb;
    if (u_intensity > 0.01) {
        float line_density = max(240.0, min(u_resolution.y * 0.5, 540.0));
        float scan = sin(uv.y * line_density * 3.14159265 * 2.0);
        float scan_weight = mix(0.0, 0.16, u_intensity);
        col *= 1.0 - scan_weight * (0.5 - 0.5 * scan);

        vec2 vig_uv = uv * (1.0 - uv.yx);
        float vig = pow(max(vig_uv.x * vig_uv.y * 15.0, 0.0), 0.18 * u_intensity);
        col *= mix(1.0, clamp(vig, 0.65, 1.0), u_intensity * 0.85);
    }
    frag_color = vec4(col, 1.0);
}
"#;

struct GlPipeline {
    gl: glow::Context,
    program: glow::Program,
    vao: glow::VertexArray,
    fbo: glow::Framebuffer,
    tex: glow::Texture,
    tex_w: i32,
    tex_h: i32,
    u_tex: Option<glow::UniformLocation>,
    u_resolution: Option<glow::UniformLocation>,
    u_intensity: Option<glow::UniformLocation>,
}

impl GlPipeline {
    unsafe fn new(is_es: bool) -> Option<Self> {
        let gl = glow::Context::from_loader_function(|name| {
            let Ok(c_name) = CString::new(name) else {
                return std::ptr::null();
            };
            resolve_gl_proc_address(std::ptr::null_mut(), c_name.as_ptr()) as *const _
        });

        let (vs_src, fs_src) = if is_es {
            (VERTEX_SHADER_ES3, FRAGMENT_SHADER_ES3)
        } else {
            (VERTEX_SHADER_GL33, FRAGMENT_SHADER_GL33)
        };

        let program = gl.create_program().ok()?;
        let vs = compile_shader(&gl, glow::VERTEX_SHADER, vs_src)?;
        let fs = compile_shader(&gl, glow::FRAGMENT_SHADER, fs_src)?;
        gl.attach_shader(program, vs);
        gl.attach_shader(program, fs);
        gl.link_program(program);
        gl.delete_shader(vs);
        gl.delete_shader(fs);

        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            warn!(log = %log, "CRT shader link failed; falling back to direct FBO passthrough");
            gl.delete_program(program);
            return None;
        }

        let vao = gl.create_vertex_array().ok()?;
        let fbo = gl.create_framebuffer().ok()?;
        let tex = gl.create_texture().ok()?;

        let u_tex = gl.get_uniform_location(program, "u_tex");
        let u_resolution = gl.get_uniform_location(program, "u_resolution");
        let u_intensity = gl.get_uniform_location(program, "u_intensity");

        debug!(is_es, "compiled hardware CRT/scanline OpenGL shader");
        Some(Self {
            gl,
            program,
            vao,
            fbo,
            tex,
            tex_w: 0,
            tex_h: 0,
            u_tex,
            u_resolution,
            u_intensity,
        })
    }

    unsafe fn ensure_fbo_size(&mut self, w: i32, h: i32) {
        if self.tex_w == w && self.tex_h == h {
            return;
        }
        self.gl.bind_texture(glow::TEXTURE_2D, Some(self.tex));
        self.gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w,
            h,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            None,
        );
        self.gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR as i32,
        );
        self.gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR as i32,
        );
        self.gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        self.gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
        self.gl
            .bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
        self.gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(self.tex),
            0,
        );
        self.tex_w = w;
        self.tex_h = h;
    }

    unsafe fn fbo_raw_id(&self) -> i32 {
        self.fbo.0.get() as i32
    }

    unsafe fn draw_crt_pass(&self, target_fbo: u32, w: i32, h: i32, intensity: f32) {
        let target = std::num::NonZeroU32::new(target_fbo).map(glow::NativeFramebuffer);
        self.gl.bind_framebuffer(glow::FRAMEBUFFER, target);
        self.gl.viewport(0, 0, w, h);
        self.gl.disable(glow::DEPTH_TEST);
        self.gl.disable(glow::BLEND);
        self.gl.use_program(Some(self.program));
        self.gl.active_texture(glow::TEXTURE0);
        self.gl.bind_texture(glow::TEXTURE_2D, Some(self.tex));
        if let Some(loc) = &self.u_tex {
            self.gl.uniform_1_i32(Some(loc), 0);
        }
        if let Some(loc) = &self.u_resolution {
            self.gl.uniform_2_f32(Some(loc), w as f32, h as f32);
        }
        if let Some(loc) = &self.u_intensity {
            self.gl.uniform_1_f32(Some(loc), intensity);
        }
        self.gl.bind_vertex_array(Some(self.vao));
        self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
        self.gl.bind_vertex_array(None);
        self.gl.use_program(None);
    }

    unsafe fn destroy(&self) {
        self.gl.delete_texture(self.tex);
        self.gl.delete_framebuffer(self.fbo);
        self.gl.delete_vertex_array(self.vao);
        self.gl.delete_program(self.program);
    }
}

unsafe fn compile_shader(
    gl: &glow::Context,
    shader_type: u32,
    src: &str,
) -> Option<glow::Shader> {
    let shader = gl.create_shader(shader_type).ok()?;
    gl.shader_source(shader, src);
    gl.compile_shader(shader);
    if !gl.get_shader_compile_status(shader) {
        let log = gl.get_shader_info_log(shader);
        warn!(shader_type, log = %log, "GLSL shader compile warning");
        gl.delete_shader(shader);
        return None;
    }
    Some(shader)
}

/// Hardware-accelerated libmpv + GLSL CRT/scanline OpenGL stage widget.
#[derive(Clone)]
pub struct BroadcastStage {
    pub gl_area: GLArea,
    crt_mode_atomic: Arc<AtomicU8>,
}

impl BroadcastStage {
    pub fn new(core: Arc<AirDeckCore>) -> Self {
        let gl_area = GLArea::new();
        gl_area.set_hexpand(true);
        gl_area.set_vexpand(true);
        gl_area.set_auto_render(false);
        gl_area.set_has_depth_buffer(false);
        gl_area.set_has_stencil_buffer(false);

        let initial_crt = encode_crt_mode(core.snapshot().overlays.crt_mode);
        let crt_mode_atomic = Arc::new(AtomicU8::new(initial_crt));
        let frame_dirty = Arc::new(AtomicBool::new(false));
        let pipeline: Rc<RefCell<Option<GlPipeline>>> = Rc::new(RefCell::new(None));

        // Realize: attach libmpv OpenGL render context and compile CRT shader
        {
            let core_r = Arc::clone(&core);
            let dirty_r = Arc::clone(&frame_dirty);
            let pipe_r = Rc::clone(&pipeline);
            gl_area.connect_realize(move |area| {
                area.make_current();
                if let Some(err) = area.error() {
                    error!(error = %err, "GLArea failed to create OpenGL context");
                    return;
                }

                let is_es = area
                    .context()
                    .map(|c| c.uses_es())
                    .unwrap_or(false);
                unsafe {
                    *pipe_r.borrow_mut() = GlPipeline::new(is_es);
                }

                if let Some(mpv) = core_r.mpv_backend() {
                    let dirty_cb = Arc::clone(&dirty_r);
                    let res = unsafe {
                        mpv.init_opengl_render_context(
                            resolve_gl_proc_address,
                            std::ptr::null_mut(),
                            Box::new(move || {
                                dirty_cb.store(true, Ordering::Release);
                            }),
                        )
                    };
                    if let Err(err) = res {
                        error!(error = %err, "failed to initialize libmpv OpenGL render context");
                    }
                }
            });
        }

        // VSync-synced frame clock pump: triggers GLArea redraw only when libmpv signals a new frame
        {
            let dirty_tick = Arc::clone(&frame_dirty);
            gl_area.add_tick_callback(move |area, _clock| {
                if dirty_tick.swap(false, Ordering::AcqRel) && area.is_realized() {
                    area.queue_render();
                }
                glib::ControlFlow::Continue
            });
        }

        // Unrealize: release GL pipeline & libmpv render context cleanly
        {
            let core_u = Arc::clone(&core);
            let pipe_u = Rc::clone(&pipeline);
            gl_area.connect_unrealize(move |area| {
                area.make_current();
                if let Some(mpv) = core_u.mpv_backend() {
                    unsafe {
                        mpv.free_opengl_render_context();
                    }
                }
                if let Some(pipe) = pipe_u.borrow_mut().take() {
                    unsafe {
                        pipe.destroy();
                    }
                }
            });
        }

        // Render: render libmpv frame directly (CRT OFF) or through GLSL CRT/Scanline FBO pass
        {
            let core_draw = Arc::clone(&core);
            let crt_atomic = Arc::clone(&crt_mode_atomic);
            let pipe_draw = Rc::clone(&pipeline);
            gl_area.connect_render(move |area, _ctx| {
                let scale = area.scale_factor().max(1);
                let width = (area.width() * scale).max(1);
                let height = (area.height() * scale).max(1);

                let crt_mode = decode_crt_mode(crt_atomic.load(Ordering::Relaxed));
                let intensity = crt_mode.shader_intensity();

                let mut gtk_fbo: i32 = 0;
                unsafe {
                    if let Some(pipe) = pipe_draw.borrow().as_ref() {
                        gtk_fbo = pipe.gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING);
                    }
                }

                if let Some(mpv) = core_draw.mpv_backend() {
                    let use_crt_pass = intensity > 0.01 && pipe_draw.borrow().is_some();
                    if use_crt_pass {
                        let mut pipe_mut = pipe_draw.borrow_mut();
                        if let Some(pipe) = pipe_mut.as_mut() {
                            unsafe {
                                pipe.ensure_fbo_size(width, height);
                                let offscreen_fbo = pipe.fbo_raw_id();
                                // Render libmpv in OpenGL bottom-up orientation into our offscreen texture FBO
                                let _ = mpv.render_opengl_fbo(offscreen_fbo, width, height, true);
                                // Composite CRT / Scanlines into GTK4's bound FBO
                                pipe.draw_crt_pass(gtk_fbo as u32, width, height, intensity);
                                mpv.report_opengl_swap();
                            }
                        }
                    } else {
                        unsafe {
                            let _ = mpv.render_opengl_fbo(gtk_fbo, width, height, true);
                            mpv.report_opengl_swap();
                        }
                    }
                }
                glib::Propagation::Stop
            });
        }

        Self {
            gl_area,
            crt_mode_atomic,
        }
    }

    pub fn set_crt_mode(&self, mode: CrtMode) {
        self.crt_mode_atomic
            .store(encode_crt_mode(mode), Ordering::Relaxed);
        if self.gl_area.is_realized() {
            self.gl_area.queue_render();
        }
    }
}

fn encode_crt_mode(mode: CrtMode) -> u8 {
    match mode {
        CrtMode::Off => 0,
        CrtMode::Subtle => 1,
        CrtMode::Full => 2,
    }
}

fn decode_crt_mode(v: u8) -> CrtMode {
    match v {
        1 => CrtMode::Subtle,
        2 => CrtMode::Full,
        _ => CrtMode::Off,
    }
}

// Cached native GL/EGL/GLX symbol lookup handles for cross-Wayland/X11 Linux compatibility.
struct GlLoaderHandles {
    egl_get_proc: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>,
    glx_get_proc: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>,
    lib_gl: *mut c_void,
    lib_gles: *mut c_void,
}

unsafe impl Send for GlLoaderHandles {}
unsafe impl Sync for GlLoaderHandles {}

static GL_HANDLES: Mutex<Option<GlLoaderHandles>> = Mutex::new(None);

unsafe extern "C" fn resolve_gl_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    if name.is_null() {
        return std::ptr::null_mut();
    }

    let mut guard = GL_HANDLES.lock();
    let handles = guard.get_or_insert_with(|| {
        let open_lib = |soname: &str| -> *mut c_void {
            let Ok(c) = CString::new(soname) else {
                return std::ptr::null_mut();
            };
            let h = libc::dlopen(c.as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD);
            if !h.is_null() {
                h
            } else {
                libc::dlopen(c.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL)
            }
        };

        let lib_egl = open_lib("libEGL.so.1");
        let lib_gl = open_lib("libGL.so.1");
        let lib_gles = open_lib("libGLESv2.so.2");

        let egl_sym = CString::new("eglGetProcAddress").unwrap();
        let glx_sym = CString::new("glXGetProcAddressARB").unwrap();

        let egl_ptr = if !lib_egl.is_null() {
            libc::dlsym(lib_egl, egl_sym.as_ptr())
        } else {
            libc::dlsym(libc::RTLD_DEFAULT, egl_sym.as_ptr())
        };
        let glx_ptr = if !lib_gl.is_null() {
            libc::dlsym(lib_gl, glx_sym.as_ptr())
        } else {
            libc::dlsym(libc::RTLD_DEFAULT, glx_sym.as_ptr())
        };

        GlLoaderHandles {
            egl_get_proc: (!egl_ptr.is_null()).then(|| std::mem::transmute(egl_ptr)),
            glx_get_proc: (!glx_ptr.is_null()).then(|| std::mem::transmute(glx_ptr)),
            lib_gl,
            lib_gles,
        }
    });

    if let Some(f) = handles.egl_get_proc {
        let p = f(name);
        if !p.is_null() {
            return p;
        }
    }
    if let Some(f) = handles.glx_get_proc {
        let p = f(name);
        if !p.is_null() {
            return p;
        }
    }
    let p = libc::dlsym(libc::RTLD_DEFAULT, name);
    if !p.is_null() {
        return p;
    }
    if !handles.lib_gl.is_null() {
        let p = libc::dlsym(handles.lib_gl, name);
        if !p.is_null() {
            return p;
        }
    }
    if !handles.lib_gles.is_null() {
        let p = libc::dlsym(handles.lib_gles, name);
        if !p.is_null() {
            return p;
        }
    }
    std::ptr::null_mut()
}
