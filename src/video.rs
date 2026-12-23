//! Superficie de vídeo: mpv dibuja (API de render OpenGL) en una textura que
//! Slint compone como una imagen más de la interfaz.

use std::cell::Cell;
use std::ffi::{c_char, c_void, CStr};
use std::num::NonZeroU32;
use std::rc::Rc;

use glow::HasContext;

use crate::mpv::{self, Mpv, NativeDisplay, RenderContext};

type ProcFn = dyn Fn(&CStr) -> *const c_void;

thread_local! {
    /// `get_proc_address` de Slint sólo es válido durante el callback del
    /// notificador de render; lo publicamos aquí mientras dura.
    static GET_PROC: Cell<Option<*const ProcFn>> = const { Cell::new(None) };
}

unsafe extern "C" fn get_proc_trampoline(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    GET_PROC.with(|cell| match cell.get() {
        Some(f) => (*f)(CStr::from_ptr(name)) as *mut c_void,
        None => std::ptr::null_mut(),
    })
}

/// Ejecuta `f` con `get_proc_address` accesible para mpv.
pub fn with_proc_address<R>(
    get_proc_address: &dyn Fn(&CStr) -> *const c_void,
    f: impl FnOnce() -> R,
) -> R {
    let ptr: *const (dyn Fn(&CStr) -> *const c_void + '_) = get_proc_address;
    // SAFETY: el puntero sólo se usa mientras `f` se ejecuta y se retira al terminar.
    let ptr: *const ProcFn = unsafe { std::mem::transmute(ptr) };
    GET_PROC.with(|c| c.set(Some(ptr)));
    let r = f();
    GET_PROC.with(|c| c.set(None));
    r
}

struct Target {
    texture: glow::Texture,
    fbo: glow::Framebuffer,
    width: u32,
    height: u32,
}

/// El vídeo se dibuja sin aceleración gráfica (ver `VideoSurface::new`).
pub static SOFTWARE_GL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub struct VideoSurface {
    gl: glow::Context,
    render: RenderContext,
    target: Option<Target>,
    internal_format: i32,
    /// Ha dibujado un fotograma nuevo de mpv desde la última consulta.
    new_frame: bool,
}

impl VideoSurface {
    /// Debe llamarse dentro de `RenderingState::RenderingSetup`.
    pub fn new(
        mpv: Rc<Mpv>,
        get_proc_address: &dyn Fn(&CStr) -> *const c_void,
        display: NativeDisplay,
        on_frame: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let gl = unsafe { glow::Context::from_loader_function_cstr(|name| get_proc_address(name)) };
        // Sin aceleración gráfica (llvmpipe…) todo el dibujo va por el procesador.
        let renderer =
            unsafe { glow::HasContext::get_parameter_string(&gl, glow::RENDERER) }.to_lowercase();
        let software = ["llvmpipe", "softpipe", "swrast", "software"]
            .iter()
            .any(|k| renderer.contains(k));
        SOFTWARE_GL.store(software, std::sync::atomic::Ordering::Relaxed);
        let v = gl.version();
        let internal_format = if v.is_embedded && v.major < 3 {
            glow::RGBA as i32
        } else {
            glow::RGBA8 as i32
        };

        let mut render = with_proc_address(get_proc_address, || unsafe {
            RenderContext::new_opengl(mpv, get_proc_trampoline, display)
        })?;
        render.set_update_callback(on_frame);
        Ok(Self {
            gl,
            render,
            target: None,
            internal_format,
            new_frame: false,
        })
    }

    /// Dibuja el fotograma de mpv si hace falta. Devuelve una imagen nueva cuando
    /// la textura se ha recreado (p. ej. al cambiar el tamaño del área de vídeo).
    pub fn draw(
        &mut self,
        width: u32,
        height: u32,
        get_proc_address: &dyn Fn(&CStr) -> *const c_void,
    ) -> Option<slint::Image> {
        let flags = self.render.update();
        // Sin sitio donde verlo (en otra página): los fotogramas que mpv dé
        // igualmente (al quitar o poner su pista) se dibujan en la textura de
        // antes, sin mostrarlos. Si no, mpv espera hasta 200 ms cada uno.
        let (width, height) = match &self.target {
            _ if width > 0 && height > 0 => (width, height),
            Some(t) if flags & mpv::RENDER_UPDATE_FRAME != 0 => (t.width, t.height),
            _ => return None,
        };
        let mut image = None;
        let resized = self
            .target
            .as_ref()
            .is_none_or(|t| t.width != width || t.height != height);
        if resized {
            match unsafe { self.create_target(width, height) } {
                Ok(target) => {
                    if let Some(old) = self.target.replace(target) {
                        unsafe { self.delete_target(old) };
                    }
                    let t = self.target.as_ref().unwrap();
                    image = Some(unsafe {
                        slint::BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(
                            t.texture.0,
                            [width, height].into(),
                        )
                        .build()
                    });
                }
                Err(e) => {
                    eprintln!("yt-mpv: no se pudo crear la textura de vídeo: {e}");
                    return None;
                }
            }
        }

        if resized || flags & mpv::RENDER_UPDATE_FRAME != 0 {
            self.new_frame |= flags & mpv::RENDER_UPDATE_FRAME != 0;
            let t = self.target.as_ref().unwrap();
            let fbo = t.fbo.0.get() as i32;
            unsafe {
                let gl = &self.gl;
                let mut viewport = [0i32; 4];
                gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
                let draw_fbo = gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING);
                let read_fbo = gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING);
                let program = gl.get_parameter_i32(glow::CURRENT_PROGRAM);
                let active_tex = gl.get_parameter_i32(glow::ACTIVE_TEXTURE);
                let unpack_align = gl.get_parameter_i32(glow::UNPACK_ALIGNMENT);
                let blend = gl.is_enabled(glow::BLEND);
                let scissor = gl.is_enabled(glow::SCISSOR_TEST);
                let stencil = gl.is_enabled(glow::STENCIL_TEST);
                let cull = gl.is_enabled(glow::CULL_FACE);

                // mpv espera el estado OpenGL estándar; femtovg deja activados
                // blending, culling, etc., lo que corrompe sus pasadas internas.
                reset_gl_defaults(gl);

                if let Err(e) = with_proc_address(get_proc_address, || {
                    self.render.render(fbo, width as i32, height as i32, false)
                }) {
                    eprintln!("yt-mpv: error de render de mpv: {e}");
                }

                // Deja el estado como lo espera el renderizador de Slint.
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, fbo_from(draw_fbo));
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, fbo_from(read_fbo));
                gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
                gl.use_program(NonZeroU32::new(program as u32).map(glow::NativeProgram));
                gl.active_texture(active_tex as u32);
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, unpack_align);
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
                gl.bind_vertex_array(None);
                set_cap(gl, glow::BLEND, blend);
                set_cap(gl, glow::SCISSOR_TEST, scissor);
                set_cap(gl, glow::STENCIL_TEST, stencil);
                set_cap(gl, glow::CULL_FACE, cull);
                gl.disable(glow::DEPTH_TEST);
                gl.color_mask(true, true, true, true);
            }
        }
        image
    }

    pub fn take_new_frame(&mut self) -> bool {
        std::mem::take(&mut self.new_frame)
    }

    pub fn report_swap(&self) {
        self.render.report_swap();
    }

    unsafe fn create_target(&self, width: u32, height: u32) -> Result<Target, String> {
        let gl = &self.gl;
        let prev_tex = gl.get_parameter_i32(glow::TEXTURE_BINDING_2D);
        let prev_fbo = gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING);

        let texture = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR as i32,
        );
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
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            self.internal_format,
            width as i32,
            height as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );

        let fbo = gl.create_framebuffer()?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        // Fondo negro hasta que llegue el primer fotograma.
        gl.clear_color(0.0, 0.0, 0.0, 1.0);
        gl.clear(glow::COLOR_BUFFER_BIT);

        gl.bind_texture(
            glow::TEXTURE_2D,
            NonZeroU32::new(prev_tex as u32).map(glow::NativeTexture),
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, fbo_from(prev_fbo));

        if status != glow::FRAMEBUFFER_COMPLETE {
            gl.delete_framebuffer(fbo);
            gl.delete_texture(texture);
            return Err(format!("FBO incompleto (0x{status:x})"));
        }
        Ok(Target {
            texture,
            fbo,
            width,
            height,
        })
    }

    unsafe fn delete_target(&self, t: Target) {
        self.gl.delete_framebuffer(t.fbo);
        self.gl.delete_texture(t.texture);
    }
}

impl Drop for VideoSurface {
    fn drop(&mut self) {
        if let Some(t) = self.target.take() {
            unsafe { self.delete_target(t) };
        }
    }
}

unsafe fn reset_gl_defaults(gl: &glow::Context) {
    for cap in [
        glow::BLEND,
        glow::SCISSOR_TEST,
        glow::STENCIL_TEST,
        glow::CULL_FACE,
        glow::DEPTH_TEST,
    ] {
        gl.disable(cap);
    }
    gl.color_mask(true, true, true, true);
    gl.stencil_mask(0xffff_ffff);
    gl.stencil_func(glow::ALWAYS, 0, 0xffff_ffff);
    gl.stencil_op(glow::KEEP, glow::KEEP, glow::KEEP);
    gl.blend_func(glow::ONE, glow::ZERO);
    gl.blend_equation(glow::FUNC_ADD);
    gl.front_face(glow::CCW);
    gl.use_program(None);
    gl.bind_vertex_array(None);
    gl.bind_buffer(glow::ARRAY_BUFFER, None);
    gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, None);
    gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
    for unit in 0..4 {
        gl.active_texture(glow::TEXTURE0 + unit);
        gl.bind_texture(glow::TEXTURE_2D, None);
    }
    gl.active_texture(glow::TEXTURE0);
    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
    gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
    gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
}

fn fbo_from(id: i32) -> Option<glow::Framebuffer> {
    NonZeroU32::new(id as u32).map(glow::NativeFramebuffer)
}

unsafe fn set_cap(gl: &glow::Context, cap: u32, on: bool) {
    if on {
        gl.enable(cap)
    } else {
        gl.disable(cap)
    }
}
