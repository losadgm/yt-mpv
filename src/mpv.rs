//! Binding mínimo y seguro de libmpv (API de cliente + API de render OpenGL).
//!
//! Sólo expone lo que necesita la aplicación; se enlaza directamente contra
//! `libmpv.so.2` sin crates intermedios.

#![allow(non_camel_case_types, dead_code)]

use std::ffi::{c_char, c_double, c_int, c_void, CStr, CString};
use std::ptr;
use std::rc::Rc;

#[repr(C)]
pub struct mpv_handle {
    _p: [u8; 0],
}
#[repr(C)]
pub struct mpv_render_context {
    _p: [u8; 0],
}

const FORMAT_NONE: c_int = 0;
const FORMAT_STRING: c_int = 1;
const FORMAT_FLAG: c_int = 3;
const FORMAT_INT64: c_int = 4;
const FORMAT_DOUBLE: c_int = 5;

const EVENT_NONE: c_int = 0;
const EVENT_SHUTDOWN: c_int = 1;
const EVENT_LOG_MESSAGE: c_int = 2;
const EVENT_START_FILE: c_int = 6;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const EVENT_IDLE: c_int = 11;
const EVENT_VIDEO_RECONFIG: c_int = 17;
const EVENT_SEEK: c_int = 20;
const EVENT_PLAYBACK_RESTART: c_int = 21;
const EVENT_PROPERTY_CHANGE: c_int = 22;

const RENDER_PARAM_INVALID: c_int = 0;
const RENDER_PARAM_API_TYPE: c_int = 1;
const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const RENDER_PARAM_OPENGL_FBO: c_int = 3;
const RENDER_PARAM_FLIP_Y: c_int = 4;
const RENDER_PARAM_X11_DISPLAY: c_int = 8;
const RENDER_PARAM_WL_DISPLAY: c_int = 9;

pub const RENDER_UPDATE_FRAME: u64 = 1;

pub const END_FILE_REASON_EOF: i32 = 0;
pub const END_FILE_REASON_STOP: i32 = 2;
pub const END_FILE_REASON_QUIT: i32 = 3;
pub const END_FILE_REASON_ERROR: i32 = 4;
pub const END_FILE_REASON_REDIRECT: i32 = 5;

#[repr(C)]
struct mpv_event {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct mpv_event_property {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct mpv_event_end_file {
    reason: c_int,
    error: c_int,
    playlist_entry_id: i64,
    playlist_insert_id: i64,
    playlist_insert_num_entries: c_int,
}

#[repr(C)]
struct mpv_event_log_message {
    prefix: *const c_char,
    level: *const c_char,
    text: *const c_char,
    log_level: c_int,
}

#[repr(C)]
struct mpv_render_param {
    type_: c_int,
    data: *mut c_void,
}

pub type GetProcAddressFn =
    unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void;

#[repr(C)]
struct mpv_opengl_init_params {
    get_proc_address: Option<GetProcAddressFn>,
    get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
struct mpv_opengl_fbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

type Callback = unsafe extern "C" fn(*mut c_void);

#[link(name = "mpv")]
extern "C" {
    fn mpv_create() -> *mut mpv_handle;
    fn mpv_initialize(ctx: *mut mpv_handle) -> c_int;
    fn mpv_terminate_destroy(ctx: *mut mpv_handle);
    fn mpv_set_option_string(
        ctx: *mut mpv_handle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    fn mpv_set_property_string(
        ctx: *mut mpv_handle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    fn mpv_set_property(
        ctx: *mut mpv_handle,
        name: *const c_char,
        format: c_int,
        data: *mut c_void,
    ) -> c_int;
    fn mpv_get_property(
        ctx: *mut mpv_handle,
        name: *const c_char,
        format: c_int,
        data: *mut c_void,
    ) -> c_int;
    fn mpv_command(ctx: *mut mpv_handle, args: *mut *const c_char) -> c_int;
    fn mpv_command_async(
        ctx: *mut mpv_handle,
        reply_userdata: u64,
        args: *mut *const c_char,
    ) -> c_int;
    fn mpv_observe_property(
        ctx: *mut mpv_handle,
        reply_userdata: u64,
        name: *const c_char,
        format: c_int,
    ) -> c_int;
    fn mpv_wait_event(ctx: *mut mpv_handle, timeout: c_double) -> *mut mpv_event;
    fn mpv_set_wakeup_callback(ctx: *mut mpv_handle, cb: Option<Callback>, d: *mut c_void);
    fn mpv_request_log_messages(ctx: *mut mpv_handle, min_level: *const c_char) -> c_int;
    fn mpv_error_string(error: c_int) -> *const c_char;
    fn mpv_free(data: *mut c_void);

    fn mpv_render_context_create(
        res: *mut *mut mpv_render_context,
        mpv: *mut mpv_handle,
        params: *mut mpv_render_param,
    ) -> c_int;
    fn mpv_render_context_set_update_callback(
        ctx: *mut mpv_render_context,
        cb: Option<Callback>,
        d: *mut c_void,
    );
    fn mpv_render_context_update(ctx: *mut mpv_render_context) -> u64;
    fn mpv_render_context_render(
        ctx: *mut mpv_render_context,
        params: *mut mpv_render_param,
    ) -> c_int;
    fn mpv_render_context_report_swap(ctx: *mut mpv_render_context);
    fn mpv_render_context_free(ctx: *mut mpv_render_context);
}

pub fn error_string(code: i32) -> String {
    unsafe {
        CStr::from_ptr(mpv_error_string(code))
            .to_string_lossy()
            .into_owned()
    }
}

fn check(code: c_int) -> Result<(), String> {
    if code < 0 {
        Err(error_string(code))
    } else {
        Ok(())
    }
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap()
}

#[derive(Debug, Clone, Copy)]
pub enum Format {
    Flag,
    Double,
    Int64,
    String,
}

impl Format {
    fn raw(self) -> c_int {
        match self {
            Format::Flag => FORMAT_FLAG,
            Format::Double => FORMAT_DOUBLE,
            Format::Int64 => FORMAT_INT64,
            Format::String => FORMAT_STRING,
        }
    }
}

#[derive(Debug, Clone)]
pub enum PropValue {
    None,
    Flag(bool),
    Double(f64),
    Int(i64),
    Str(String),
}

#[derive(Debug)]
pub enum Event {
    Shutdown,
    StartFile,
    FileLoaded,
    EndFile {
        reason: i32,
        error: i32,
    },
    Idle,
    VideoReconfig,
    Seek,
    PlaybackRestart,
    PropertyChange {
        id: u64,
        value: PropValue,
    },
    Log {
        prefix: String,
        level: String,
        text: String,
    },
    Other,
}

type BoxedFn = Box<dyn Fn() + Send + Sync + 'static>;

unsafe extern "C" fn call_boxed(data: *mut c_void) {
    let f = &*(data as *const BoxedFn);
    f();
}

/// Núcleo de mpv. No es `Send`: se usa sólo desde el hilo de la interfaz.
pub struct Mpv {
    ctx: *mut mpv_handle,
    wakeup: Option<Box<BoxedFn>>,
}

impl Mpv {
    pub fn new() -> Result<Self, String> {
        let ctx = unsafe { mpv_create() };
        if ctx.is_null() {
            return Err(t!("mpv_create() falló").into());
        }
        Ok(Self { ctx, wakeup: None })
    }

    pub fn set_option(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (cstr(name), cstr(value));
        check(unsafe { mpv_set_option_string(self.ctx, n.as_ptr(), v.as_ptr()) })
            .map_err(|e| format!("{name}={value}: {e}"))
    }

    pub fn initialize(&self) -> Result<(), String> {
        check(unsafe { mpv_initialize(self.ctx) })
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(ptr::null());
        check(unsafe { mpv_command(self.ctx, ptrs.as_mut_ptr()) })
    }

    pub fn command_async(&self, args: &[&str]) -> Result<(), String> {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(ptr::null());
        check(unsafe { mpv_command_async(self.ctx, 0, ptrs.as_mut_ptr()) })
    }

    pub fn set_property_string(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (cstr(name), cstr(value));
        check(unsafe { mpv_set_property_string(self.ctx, n.as_ptr(), v.as_ptr()) })
    }

    pub fn set_flag(&self, name: &str, value: bool) -> Result<(), String> {
        let n = cstr(name);
        let mut v: c_int = value as c_int;
        check(unsafe {
            mpv_set_property(
                self.ctx,
                n.as_ptr(),
                FORMAT_FLAG,
                &mut v as *mut _ as *mut c_void,
            )
        })
    }

    pub fn set_double(&self, name: &str, value: f64) -> Result<(), String> {
        let n = cstr(name);
        let mut v: f64 = value;
        check(unsafe {
            mpv_set_property(
                self.ctx,
                n.as_ptr(),
                FORMAT_DOUBLE,
                &mut v as *mut _ as *mut c_void,
            )
        })
    }

    pub fn get_double(&self, name: &str) -> Option<f64> {
        let n = cstr(name);
        let mut v: f64 = 0.0;
        let r = unsafe {
            mpv_get_property(
                self.ctx,
                n.as_ptr(),
                FORMAT_DOUBLE,
                &mut v as *mut _ as *mut c_void,
            )
        };
        (r >= 0).then_some(v)
    }

    pub fn get_flag(&self, name: &str) -> Option<bool> {
        let n = cstr(name);
        let mut v: c_int = 0;
        let r = unsafe {
            mpv_get_property(
                self.ctx,
                n.as_ptr(),
                FORMAT_FLAG,
                &mut v as *mut _ as *mut c_void,
            )
        };
        (r >= 0).then_some(v != 0)
    }

    pub fn get_string(&self, name: &str) -> Option<String> {
        let n = cstr(name);
        let mut v: *mut c_char = ptr::null_mut();
        let r = unsafe {
            mpv_get_property(
                self.ctx,
                n.as_ptr(),
                FORMAT_STRING,
                &mut v as *mut _ as *mut c_void,
            )
        };
        if r < 0 || v.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(v).to_string_lossy().into_owned() };
        unsafe { mpv_free(v as *mut c_void) };
        Some(s)
    }

    pub fn observe(&self, id: u64, name: &str, format: Format) -> Result<(), String> {
        let n = cstr(name);
        check(unsafe { mpv_observe_property(self.ctx, id, n.as_ptr(), format.raw()) })
    }

    pub fn request_log_messages(&self, level: &str) -> Result<(), String> {
        let l = cstr(level);
        check(unsafe { mpv_request_log_messages(self.ctx, l.as_ptr()) })
    }

    /// Se invoca desde un hilo interno de mpv cuando hay eventos pendientes.
    /// No debe llamar a mpv: sólo programar un `next_event()` en el hilo de la UI.
    pub fn set_wakeup_callback(&mut self, f: impl Fn() + Send + Sync + 'static) {
        let boxed: Box<BoxedFn> = Box::new(Box::new(f));
        let data = &*boxed as *const BoxedFn as *mut c_void;
        unsafe { mpv_set_wakeup_callback(self.ctx, Some(call_boxed), data) };
        self.wakeup = Some(boxed);
    }

    /// Devuelve el siguiente evento sin bloquear.
    pub fn next_event(&self) -> Option<Event> {
        let ev = unsafe { &*mpv_wait_event(self.ctx, 0.0) };
        let event = match ev.event_id {
            EVENT_NONE => return None,
            EVENT_SHUTDOWN => Event::Shutdown,
            EVENT_START_FILE => Event::StartFile,
            EVENT_FILE_LOADED => Event::FileLoaded,
            EVENT_IDLE => Event::Idle,
            EVENT_VIDEO_RECONFIG => Event::VideoReconfig,
            EVENT_SEEK => Event::Seek,
            EVENT_PLAYBACK_RESTART => Event::PlaybackRestart,
            EVENT_END_FILE => {
                let d = unsafe { &*(ev.data as *const mpv_event_end_file) };
                Event::EndFile {
                    reason: d.reason,
                    error: d.error,
                }
            }
            EVENT_LOG_MESSAGE => {
                let d = unsafe { &*(ev.data as *const mpv_event_log_message) };
                let s = |p: *const c_char| {
                    if p.is_null() {
                        String::new()
                    } else {
                        unsafe { CStr::from_ptr(p).to_string_lossy().trim_end().to_string() }
                    }
                };
                Event::Log {
                    prefix: s(d.prefix),
                    level: s(d.level),
                    text: s(d.text),
                }
            }
            EVENT_PROPERTY_CHANGE => {
                let p = unsafe { &*(ev.data as *const mpv_event_property) };
                let value = unsafe {
                    if p.data.is_null() {
                        PropValue::None
                    } else {
                        match p.format {
                            FORMAT_FLAG => PropValue::Flag(*(p.data as *const c_int) != 0),
                            FORMAT_DOUBLE => PropValue::Double(*(p.data as *const f64)),
                            FORMAT_INT64 => PropValue::Int(*(p.data as *const i64)),
                            FORMAT_STRING => {
                                let s = *(p.data as *const *const c_char);
                                if s.is_null() {
                                    PropValue::None
                                } else {
                                    PropValue::Str(CStr::from_ptr(s).to_string_lossy().into_owned())
                                }
                            }
                            _ => PropValue::None,
                        }
                    }
                };
                Event::PropertyChange {
                    id: ev.reply_userdata,
                    value,
                }
            }
            _ => Event::Other,
        };
        Some(event)
    }

    pub fn raw(&self) -> *mut mpv_handle {
        self.ctx
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        unsafe {
            mpv_set_wakeup_callback(self.ctx, None, ptr::null_mut());
            mpv_terminate_destroy(self.ctx);
        }
    }
}

/// Contexto de render OpenGL. Mantiene vivo el núcleo de mpv, que no puede
/// destruirse antes que este contexto.
pub struct RenderContext {
    ctx: *mut mpv_render_context,
    update_cb: Option<Box<BoxedFn>>,
    _mpv: Rc<Mpv>,
}

pub enum NativeDisplay {
    None,
    X11(*mut c_void),
    Wayland(*mut c_void),
}

impl RenderContext {
    /// # Safety
    /// Debe llamarse con el contexto OpenGL actual, y `get_proc_address` debe
    /// resolver funciones de ese contexto mientras dure la llamada.
    pub unsafe fn new_opengl(
        mpv: Rc<Mpv>,
        get_proc_address: GetProcAddressFn,
        display: NativeDisplay,
    ) -> Result<Self, String> {
        let api = cstr("opengl");
        let mut init = mpv_opengl_init_params {
            get_proc_address: Some(get_proc_address),
            get_proc_address_ctx: ptr::null_mut(),
        };
        let mut params = vec![
            mpv_render_param {
                type_: RENDER_PARAM_API_TYPE,
                data: api.as_ptr() as *mut c_void,
            },
            mpv_render_param {
                type_: RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: &mut init as *mut _ as *mut c_void,
            },
        ];
        match display {
            NativeDisplay::X11(d) if !d.is_null() => params.push(mpv_render_param {
                type_: RENDER_PARAM_X11_DISPLAY,
                data: d,
            }),
            NativeDisplay::Wayland(d) if !d.is_null() => params.push(mpv_render_param {
                type_: RENDER_PARAM_WL_DISPLAY,
                data: d,
            }),
            _ => {}
        }
        params.push(mpv_render_param {
            type_: RENDER_PARAM_INVALID,
            data: ptr::null_mut(),
        });

        let mut ctx: *mut mpv_render_context = ptr::null_mut();
        check(mpv_render_context_create(
            &mut ctx,
            mpv.raw(),
            params.as_mut_ptr(),
        ))?;
        Ok(Self {
            ctx,
            update_cb: None,
            _mpv: mpv,
        })
    }

    /// Se invoca desde un hilo de mpv cuando hay un fotograma nuevo.
    pub fn set_update_callback(&mut self, f: impl Fn() + Send + Sync + 'static) {
        let boxed: Box<BoxedFn> = Box::new(Box::new(f));
        let data = &*boxed as *const BoxedFn as *mut c_void;
        unsafe { mpv_render_context_set_update_callback(self.ctx, Some(call_boxed), data) };
        self.update_cb = Some(boxed);
    }

    pub fn update(&self) -> u64 {
        unsafe { mpv_render_context_update(self.ctx) }
    }

    /// Dibuja el fotograma actual en el FBO indicado.
    pub fn render(&self, fbo: i32, w: i32, h: i32, flip_y: bool) -> Result<(), String> {
        let mut target = mpv_opengl_fbo {
            fbo,
            w,
            h,
            internal_format: 0,
        };
        let mut flip: c_int = flip_y as c_int;
        let mut params = [
            mpv_render_param {
                type_: RENDER_PARAM_OPENGL_FBO,
                data: &mut target as *mut _ as *mut c_void,
            },
            mpv_render_param {
                type_: RENDER_PARAM_FLIP_Y,
                data: &mut flip as *mut _ as *mut c_void,
            },
            mpv_render_param {
                type_: RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        check(unsafe { mpv_render_context_render(self.ctx, params.as_mut_ptr()) })
    }

    pub fn report_swap(&self) {
        unsafe { mpv_render_context_report_swap(self.ctx) }
    }
}

impl Drop for RenderContext {
    fn drop(&mut self) {
        unsafe {
            mpv_render_context_set_update_callback(self.ctx, None, ptr::null_mut());
            mpv_render_context_free(self.ctx);
        }
    }
}

// Silencia avisos de constantes sin usar en compilaciones parciales.
const _: c_int = FORMAT_NONE;
