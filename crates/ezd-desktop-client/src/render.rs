//! Window presentation: GPU YUV420→RGB shader via `glutin` + `glow`, with a fast integer
//! `softbuffer` fallback when OpenGL is unavailable, plus an RGBA overlay for the pop-up island.

use anyhow::{Result, anyhow};
use ezd_ffmpeg::DecodedFrame;
use glow::HasContext;
use glutin::config::{ConfigTemplateBuilder, GlConfig};
use glutin::context::{
    ContextApi, ContextAttributesBuilder, NotCurrentGlContext, PossiblyCurrentContext, Version,
};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::surface::{GlSurface, Surface as GlutinSurface, SwapInterval, WindowSurface};
use glutin_winit::{DisplayBuilder, GlWindow};
use raw_window_handle::HasWindowHandle;
use softbuffer::{Context as SbContext, Surface as SbSurface};
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use winit::dpi::PhysicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowAttributes};

/// One-slot mailbox: the receive loop writes, the window thread takes the newest picture.
pub type FrameSlot = Arc<Mutex<Option<DecodedFrame>>>;

/// Pre-rasterized RGBA8 overlay rectangle (the upper-middle pop-up island).
pub struct Overlay<'a> {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
    pub version: u64,
}

/// Video presenter for the display window.
pub enum Renderer {
    Gl(Box<GlRenderer>),
    Soft(Box<SoftRenderer>),
}

/// Creates the winit window together with the lowest-latency renderer available (OpenGL YUV
/// shader with `SwapInterval::DontWait`, falling back to `softbuffer`).
pub fn create_window_and_renderer(
    elwt: &ActiveEventLoop,
    attrs: WindowAttributes,
) -> Result<(Arc<Window>, Renderer)> {
    match GlRenderer::create(elwt, attrs.clone()) {
        Ok((window, gl)) => {
            tracing::info!("using OpenGL YUV shader renderer");
            Ok((window, Renderer::Gl(Box::new(gl))))
        }
        Err(gl_err) => {
            tracing::warn!(%gl_err, "OpenGL renderer unavailable; falling back to softbuffer");
            let window = Arc::new(
                elwt.create_window(attrs)
                    .map_err(|e| anyhow!("creating the window: {e}"))?,
            );
            let soft = SoftRenderer::new(window.clone())?;
            Ok((window, Renderer::Soft(Box::new(soft))))
        }
    }
}

impl Renderer {
    /// Notifies the renderer of a new window inner size.
    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if let Self::Gl(gl) = self {
            gl.resize(size);
        }
    }

    /// Presents `frame` (or a blank background before the first frame) plus `overlay`.
    /// `frame_seq` identifies the decoded frame so unchanged frames skip redundant GPU uploads.
    pub fn present(
        &mut self,
        window: &Window,
        frame: Option<&DecodedFrame>,
        frame_seq: u64,
        sharpen: bool,
        overlay: Option<Overlay<'_>>,
    ) -> Result<()> {
        match self {
            Self::Gl(gl) => gl.present(window, frame, frame_seq, sharpen, overlay),
            Self::Soft(soft) => soft.present(window, frame, overlay),
        }
    }
}

// ----------------------------------------------------------------------------- OpenGL YUV420

pub struct GlRenderer {
    gl: glow::Context,
    context: PossiblyCurrentContext,
    surface: GlutinSurface<WindowSurface>,
    program: glow::Program,
    overlay_program: glow::Program,
    vao: glow::VertexArray,
    tex_y: glow::Texture,
    tex_u: glow::Texture,
    tex_v: glow::Texture,
    overlay_tex: glow::Texture,
    video_size: (u32, u32),
    uploaded_frame_seq: u64,
    y_nearest: bool,
    loc_texel_size: Option<glow::UniformLocation>,
    loc_sharpness: Option<glow::UniformLocation>,
    overlay_version: u64,
}

const VERT_COMMON: &str = r#"
out vec2 v_uv;
void main() {
    vec2 pos = vec2(
        float((gl_VertexID & 1) << 2) - 1.0,
        float((gl_VertexID & 2) << 1) - 1.0
    );
    v_uv = vec2(pos.x * 0.5 + 0.5, 0.5 - pos.y * 0.5);
    gl_Position = vec4(pos, 0.0, 1.0);
}
"#;

const FRAG_YUV: &str = r#"
precision highp float;
in vec2 v_uv;
uniform sampler2D u_tex_y;
uniform sampler2D u_tex_u;
uniform sampler2D u_tex_v;
uniform vec2 u_texel_size;
uniform float u_sharpness;
out vec4 frag_color;
void main() {
    float yc = texture(u_tex_y, v_uv).r;
    if (u_sharpness > 0.0) {
        float yn = texture(u_tex_y, v_uv + vec2(0.0, -u_texel_size.y)).r;
        float ys = texture(u_tex_y, v_uv + vec2(0.0,  u_texel_size.y)).r;
        float yw = texture(u_tex_y, v_uv + vec2(-u_texel_size.x, 0.0)).r;
        float ye = texture(u_tex_y, v_uv + vec2( u_texel_size.x, 0.0)).r;
        float mn = min(yc, min(min(yn, ys), min(yw, ye)));
        float mx = max(yc, max(max(yn, ys), max(yw, ye)));
        float contrast = mx - mn;
        // Contrast-adaptive weight: sharpens crisp edges/text while suppressing noise and haloing.
        float w = u_sharpness * clamp(1.0 - contrast * 1.5, 0.25, 1.0) * 0.25;
        float avg = (yn + ys + yw + ye) * 0.25;
        yc = clamp(yc + (yc - avg) * (w * 4.0), mn, mx);
    }
    float y = (yc - 0.0627451) * 1.1643836;
    float u = texture(u_tex_u, v_uv).r - 0.5019608;
    float v = texture(u_tex_v, v_uv).r - 0.5019608;
    float r = clamp(y + 1.792741 * v, 0.0, 1.0);
    float g = clamp(y - 0.213249 * u - 0.532909 * v, 0.0, 1.0);
    float b = clamp(y + 2.112402 * u, 0.0, 1.0);
    frag_color = vec4(r, g, b, 1.0);
}
"#;

const FRAG_OVERLAY: &str = r#"
precision mediump float;
in vec2 v_uv;
uniform sampler2D u_tex;
out vec4 frag_color;
void main() {
    frag_color = texture(u_tex, v_uv);
}
"#;

impl GlRenderer {
    fn create(elwt: &ActiveEventLoop, attrs: WindowAttributes) -> Result<(Arc<Window>, Self)> {
        let template = ConfigTemplateBuilder::new().with_alpha_size(0);
        let (window, gl_config) = DisplayBuilder::new()
            .with_window_attributes(Some(attrs))
            .build(elwt, template, |configs| {
                configs
                    .reduce(|accum, cfg| {
                        if cfg.num_samples() < accum.num_samples() {
                            cfg
                        } else {
                            accum
                        }
                    })
                    .expect("at least one GL config")
            })
            .map_err(|e| anyhow!("{e}"))?;

        let window = Arc::new(window.ok_or_else(|| anyhow!("no window created"))?);
        let raw_window = window.window_handle().map_err(|e| anyhow!("{e}"))?.as_raw();
        let gl_display = gl_config.display();

        let surface_attrs = window
            .build_surface_attributes(Default::default())
            .map_err(|e| anyhow!("{e}"))?;
        let surface = unsafe {
            gl_display
                .create_window_surface(&gl_config, &surface_attrs)
                .map_err(|e| anyhow!("{e}"))?
        };

        let context_attrs = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
            .build(Some(raw_window));
        let gles_attrs = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
            .build(Some(raw_window));
        let fallback_attrs = ContextAttributesBuilder::new().build(Some(raw_window));

        let not_current = unsafe {
            gl_display
                .create_context(&gl_config, &context_attrs)
                .or_else(|_| gl_display.create_context(&gl_config, &gles_attrs))
                .or_else(|_| gl_display.create_context(&gl_config, &fallback_attrs))
                .map_err(|e| anyhow!("{e}"))?
        };
        let context = not_current
            .make_current(&surface)
            .map_err(|e| anyhow!("{e}"))?;
        let _ = surface.set_swap_interval(&context, SwapInterval::DontWait);

        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|name| gl_display.get_proc_address(name))
        };

        let prefix = if gl.version().is_embedded {
            "#version 300 es\n"
        } else {
            "#version 330 core\n"
        };
        let vert_src = format!("{prefix}{VERT_COMMON}");
        let program = compile_program(&gl, &vert_src, &format!("{prefix}{FRAG_YUV}"))?;
        let overlay_program =
            match compile_program(&gl, &vert_src, &format!("{prefix}{FRAG_OVERLAY}")) {
                Ok(p) => p,
                Err(e) => {
                    unsafe { gl.delete_program(program) };
                    return Err(e);
                }
            };

        let (vao, tex_y, tex_u, tex_v, overlay_tex, loc_texel_size, loc_sharpness) = unsafe {
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let vao = gl.create_vertex_array().map_err(|e| anyhow!("{e}"))?;
            let tex_y = create_texture(&gl, glow::LINEAR)?;
            let tex_u = create_texture(&gl, glow::LINEAR)?;
            let tex_v = create_texture(&gl, glow::LINEAR)?;
            let overlay_tex = create_texture(&gl, glow::NEAREST)?;
            gl.use_program(Some(program));
            if let Some(loc) = gl.get_uniform_location(program, "u_tex_y") {
                gl.uniform_1_i32(Some(&loc), 0);
            }
            if let Some(loc) = gl.get_uniform_location(program, "u_tex_u") {
                gl.uniform_1_i32(Some(&loc), 1);
            }
            if let Some(loc) = gl.get_uniform_location(program, "u_tex_v") {
                gl.uniform_1_i32(Some(&loc), 2);
            }
            let loc_texel_size = gl.get_uniform_location(program, "u_texel_size");
            let loc_sharpness = gl.get_uniform_location(program, "u_sharpness");
            gl.use_program(Some(overlay_program));
            if let Some(loc) = gl.get_uniform_location(overlay_program, "u_tex") {
                gl.uniform_1_i32(Some(&loc), 0);
            }
            (
                vao,
                tex_y,
                tex_u,
                tex_v,
                overlay_tex,
                loc_texel_size,
                loc_sharpness,
            )
        };

        Ok((
            window,
            Self {
                gl,
                context,
                surface,
                program,
                overlay_program,
                vao,
                tex_y,
                tex_u,
                tex_v,
                overlay_tex,
                video_size: (0, 0),
                uploaded_frame_seq: 0,
                y_nearest: false,
                loc_texel_size,
                loc_sharpness,
                overlay_version: 0,
            },
        ))
    }

    fn resize(&self, size: PhysicalSize<u32>) {
        if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
            self.surface.resize(&self.context, w, h);
        }
    }

    fn present(
        &mut self,
        window: &Window,
        frame: Option<&DecodedFrame>,
        frame_seq: u64,
        sharpen: bool,
        overlay: Option<Overlay<'_>>,
    ) -> Result<()> {
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }

        let mut drew_video = false;
        if let Some(frame) = frame
            && frame.width > 0
            && frame.height > 0
        {
            let (w, h) = (frame.width as i32, frame.height as i32);
            let (cw, ch) = ((frame.width / 2) as i32, (frame.height / 2) as i32);
            if cw > 0
                && ch > 0
                && frame.y.len() >= (w * h) as usize
                && frame.u.len() >= (cw * ch) as usize
                && frame.v.len() >= (cw * ch) as usize
            {
                let realloc = self.video_size != (frame.width, frame.height);
                if realloc {
                    self.video_size = (frame.width, frame.height);
                }
                let upload = realloc || self.uploaded_frame_seq != frame_seq;
                if upload {
                    self.uploaded_frame_seq = frame_seq;
                }
                let want_nearest = frame.width == size.width && frame.height == size.height;
                unsafe {
                    if upload {
                        upload_plane(
                            &self.gl,
                            self.tex_y,
                            glow::TEXTURE0,
                            w,
                            h,
                            &frame.y,
                            realloc,
                        );
                        upload_plane(
                            &self.gl,
                            self.tex_u,
                            glow::TEXTURE1,
                            cw,
                            ch,
                            &frame.u,
                            realloc,
                        );
                        upload_plane(
                            &self.gl,
                            self.tex_v,
                            glow::TEXTURE2,
                            cw,
                            ch,
                            &frame.v,
                            realloc,
                        );
                    } else {
                        self.gl.active_texture(glow::TEXTURE0);
                        self.gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_y));
                        self.gl.active_texture(glow::TEXTURE1);
                        self.gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_u));
                        self.gl.active_texture(glow::TEXTURE2);
                        self.gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_v));
                    }
                    if self.y_nearest != want_nearest {
                        self.y_nearest = want_nearest;
                        let filter = if want_nearest {
                            glow::NEAREST as i32
                        } else {
                            glow::LINEAR as i32
                        };
                        self.gl.active_texture(glow::TEXTURE0);
                        self.gl.bind_texture(glow::TEXTURE_2D, Some(self.tex_y));
                        self.gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_MIN_FILTER,
                            filter,
                        );
                        self.gl.tex_parameter_i32(
                            glow::TEXTURE_2D,
                            glow::TEXTURE_MAG_FILTER,
                            filter,
                        );
                    }
                    self.gl.disable(glow::BLEND);
                    self.gl
                        .viewport(0, 0, size.width as i32, size.height as i32);
                    self.gl.use_program(Some(self.program));
                    if let Some(loc) = &self.loc_texel_size {
                        self.gl.uniform_2_f32(
                            Some(loc),
                            1.0 / frame.width as f32,
                            1.0 / frame.height as f32,
                        );
                    }
                    if let Some(loc) = &self.loc_sharpness {
                        self.gl
                            .uniform_1_f32(Some(loc), if sharpen { 0.38 } else { 0.0 });
                    }
                    self.gl.bind_vertex_array(Some(self.vao));
                    self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
                }
                drew_video = true;
            }
        }

        if !drew_video {
            unsafe {
                self.gl
                    .viewport(0, 0, size.width as i32, size.height as i32);
                self.gl
                    .clear_color(18.0 / 255.0, 30.0 / 255.0, 48.0 / 255.0, 1.0);
                self.gl.clear(glow::COLOR_BUFFER_BIT);
            }
        }

        if let Some(ov) = overlay
            && ov.width > 0
            && ov.height > 0
            && ov.rgba.len() >= ov.width as usize * ov.height as usize * 4
        {
            unsafe {
                self.gl.active_texture(glow::TEXTURE0);
                self.gl
                    .bind_texture(glow::TEXTURE_2D, Some(self.overlay_tex));
                if self.overlay_version != ov.version {
                    self.overlay_version = ov.version;
                    self.gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::RGBA8 as i32,
                        ov.width as i32,
                        ov.height as i32,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(Some(ov.rgba)),
                    );
                }
                self.gl.enable(glow::BLEND);
                self.gl
                    .blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
                let gl_y = size.height as i32 - ov.y - ov.height as i32;
                self.gl
                    .viewport(ov.x, gl_y, ov.width as i32, ov.height as i32);
                self.gl.use_program(Some(self.overlay_program));
                self.gl.bind_vertex_array(Some(self.vao));
                self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
                self.gl.disable(glow::BLEND);
            }
        }

        self.surface
            .swap_buffers(&self.context)
            .map_err(|e| anyhow!("{e}"))?;
        Ok(())
    }
}

impl Drop for GlRenderer {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_texture(self.tex_y);
            self.gl.delete_texture(self.tex_u);
            self.gl.delete_texture(self.tex_v);
            self.gl.delete_texture(self.overlay_tex);
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_program(self.program);
            self.gl.delete_program(self.overlay_program);
        }
    }
}

unsafe fn create_texture(gl: &glow::Context, filter: u32) -> Result<glow::Texture> {
    unsafe {
        let tex = gl.create_texture().map_err(|e| anyhow!("{e}"))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter as i32);
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
        Ok(tex)
    }
}

unsafe fn upload_plane(
    gl: &glow::Context,
    tex: glow::Texture,
    unit: u32,
    w: i32,
    h: i32,
    data: &[u8],
    realloc: bool,
) {
    unsafe {
        gl.active_texture(unit);
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        if realloc {
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::R8 as i32,
                w,
                h,
                0,
                glow::RED,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(data)),
            );
        } else {
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                w,
                h,
                glow::RED,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(data)),
            );
        }
    }
}

fn compile_program(gl: &glow::Context, vert: &str, frag: &str) -> Result<glow::Program> {
    unsafe {
        let vs = compile_shader(gl, glow::VERTEX_SHADER, vert)?;
        let fs = match compile_shader(gl, glow::FRAGMENT_SHADER, frag) {
            Ok(s) => s,
            Err(e) => {
                gl.delete_shader(vs);
                return Err(e);
            }
        };
        let program = gl.create_program().map_err(|e| anyhow!("{e}"))?;
        gl.attach_shader(program, vs);
        gl.attach_shader(program, fs);
        gl.link_program(program);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            gl.delete_program(program);
            return Err(anyhow!("linking shader program: {log}"));
        }
        Ok(program)
    }
}

unsafe fn compile_shader(gl: &glow::Context, kind: u32, src: &str) -> Result<glow::Shader> {
    unsafe {
        let shader = gl.create_shader(kind).map_err(|e| anyhow!("{e}"))?;
        gl.shader_source(shader, src);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            return Err(anyhow!("compiling shader: {log}"));
        }
        Ok(shader)
    }
}

// ----------------------------------------------------------------------------- softbuffer fallback

pub struct SoftRenderer {
    _context: SbContext<Arc<Window>>,
    surface: SbSurface<Arc<Window>, Arc<Window>>,
}

impl SoftRenderer {
    fn new(window: Arc<Window>) -> Result<Self> {
        let context = SbContext::new(window.clone()).map_err(|e| anyhow!("{e}"))?;
        let surface = SbSurface::new(&context, window).map_err(|e| anyhow!("{e}"))?;
        Ok(Self {
            _context: context,
            surface,
        })
    }

    fn present(
        &mut self,
        window: &Window,
        frame: Option<&DecodedFrame>,
        overlay: Option<Overlay<'_>>,
    ) -> Result<()> {
        let size = window.inner_size();
        let (dw, dh) = (size.width as usize, size.height as usize);
        if dw == 0 || dh == 0 {
            return Ok(());
        }
        self.surface
            .resize(
                NonZeroU32::new(dw as u32).expect("non-zero width"),
                NonZeroU32::new(dh as u32).expect("non-zero height"),
            )
            .map_err(|e| anyhow!("{e}"))?;

        let mut buffer = self.surface.buffer_mut().map_err(|e| anyhow!("{e}"))?;
        if let Some(frame) = frame
            && frame.width > 0
            && frame.height > 0
        {
            let (fw, fh) = (frame.width as usize, frame.height as usize);
            let cw = fw / 2;
            // Fixed-point BT.709 limited-range YUV420→XRGB8888 directly into the window buffer,
            // avoiding `DecodedFrame::to_rgb24()` allocations and float math.
            for dy in 0..dh {
                let sy = if dh == fh { dy } else { dy * fh / dh }.min(fh - 1);
                let y_row = &frame.y[sy * fw..];
                let c_row = (sy / 2) * cw;
                let dst_row = &mut buffer[dy * dw..(dy + 1) * dw];
                for (dx, dst) in dst_row.iter_mut().enumerate() {
                    let sx = if dw == fw { dx } else { dx * fw / dw }.min(fw - 1);
                    let y = (i32::from(y_row[sx]) - 16) * 298;
                    let ci = c_row + sx / 2;
                    let u = i32::from(frame.u[ci]) - 128;
                    let v = i32::from(frame.v[ci]) - 128;
                    let r = ((y + 459 * v + 128) >> 8).clamp(0, 255) as u32;
                    let g = ((y - 55 * u - 136 * v + 128) >> 8).clamp(0, 255) as u32;
                    let b = ((y + 541 * u + 128) >> 8).clamp(0, 255) as u32;
                    *dst = (r << 16) | (g << 8) | b;
                }
            }
        } else {
            buffer.fill((18 << 16) | (30 << 8) | 48);
        }

        if let Some(ov) = overlay
            && ov.rgba.len() >= ov.width as usize * ov.height as usize * 4
        {
            blend_overlay(&mut buffer, dw, dh, &ov);
        }

        buffer.present().map_err(|e| anyhow!("{e}"))?;
        Ok(())
    }
}

fn blend_overlay(buffer: &mut [u32], dw: usize, dh: usize, ov: &Overlay<'_>) {
    for oy in 0..ov.height as i32 {
        let py = ov.y + oy;
        if py < 0 || py as usize >= dh {
            continue;
        }
        for ox in 0..ov.width as i32 {
            let px = ov.x + ox;
            if px < 0 || px as usize >= dw {
                continue;
            }
            let si = (oy as usize * ov.width as usize + ox as usize) * 4;
            let a = u32::from(ov.rgba[si + 3]);
            if a == 0 {
                continue;
            }
            let sr = u32::from(ov.rgba[si]);
            let sg = u32::from(ov.rgba[si + 1]);
            let sb = u32::from(ov.rgba[si + 2]);
            let dst = &mut buffer[py as usize * dw + px as usize];
            if a == 255 {
                *dst = (sr << 16) | (sg << 8) | sb;
            } else {
                let inv = 255 - a;
                let dr = (*dst >> 16) & 0xff;
                let dg = (*dst >> 8) & 0xff;
                let db = *dst & 0xff;
                let r = (sr * a + dr * inv) / 255;
                let g = (sg * a + dg * inv) / 255;
                let b = (sb * a + db * inv) / 255;
                *dst = (r << 16) | (g << 8) | b;
            }
        }
    }
}
