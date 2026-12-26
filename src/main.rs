//! YT-MPV: reproductor (mpv embebido) y descargador (yt-dlp) de YouTube,
//! con interfaz Slint integrada en la configuración GTK del escritorio.

#[macro_use]
mod i18n;
mod account;
mod config;
mod creds;
mod fail;
mod gtk_theme;
mod history;
mod ids;
mod library;
mod mpv;
mod nav;
mod net;
mod portal;
mod potoken;
mod preview;
mod proc;
mod progress;
mod sidebar;
mod source;
mod source_rt;
mod store;
mod stream;
mod thumbs;
mod update;
mod util;
mod video;
mod youtube;
mod ytdlp;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use config::Config;
use nav::Route;
use update::{Ask as Renew, GitHub, Hub, Told as Renewed};
use ytdlp::{
    AudioFormat, Container, DlEvent, DownloadRequest, Mode, StreamKind, SubTrack, Tools, VideoInfo,
};

slint::include_modules!();

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// En X11 el touchpad llega como fracciones de «línea» de rueda, y Slint anima
/// cada evento como si fuera un clic de rueda (180 ms que se reinician con el
/// siguiente): el desplazamiento acelera y frena a tirones. Esos eventos se
/// entregan tal cual (1:1, sin animación); las ruedas de ratón, que dan líneas
/// enteras, siguen animadas.
///
/// Avisa también de cada clic, para saber qué parte de la ventana se usa.
fn watch_pointer(app: &AppWindow) {
    use slint::winit_030::{
        winit::event::{ElementState, MouseScrollDelta, WindowEvent},
        EventResult, WinitWindowAccessor,
    };
    let weak = app.as_weak();
    let mut cursor = slint::LogicalPosition::default();
    let mut ctrl = false;
    app.window().on_winit_window_event(move |w, event| {
        match event {
            WindowEvent::MouseInput { state: ElementState::Pressed, .. } => {
                if let Some(app) = weak.upgrade() {
                    app.invoke_pointer_pressed();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = position.to_logical::<f32>(w.scale_factor() as f64);
                cursor = slint::LogicalPosition::new(p.x, p.y);
            }
            WindowEvent::ModifiersChanged(m) => ctrl = m.state().control_key(),
            WindowEvent::MouseWheel { delta: MouseScrollDelta::LineDelta(x, y), .. }
                // Ctrl + rueda cambia el tamaño, a saltos.
                if !ctrl && (x.fract() != 0.0 || y.fract() != 0.0) =>
            {
                // 60 px por línea, como Slint.
                w.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                    position: cursor,
                    delta_x: x * 60.0,
                    delta_y: y * 60.0,
                });
                return EventResult::PreventDefault;
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

/// Formato y orden (`-f` y `-S` de yt-dlp) para reproducir. Altura: 0
/// automática (hasta 1080p y sin AV1, que muchos equipos no decodifican por
/// hardware), -1 sólo audio, N resolución máxima.
/// En directo se prefiere un único flujo HLS con audio y vídeo: dos listas en
/// vivo por separado se vacían a destiempo y paran la reproducción.
fn playback_format(height: i32, live: bool, light: bool) -> (&'static str, String) {
    let format = match (height, live) {
        (h, _) if h < 0 => "ba/b",
        (_, true) => "b/bv*+ba",
        (0, false) if light => "bv*[vcodec^=avc1][fps<=30]+ba/bv*[fps<=30]+ba/b",
        (0, false) => "bv*[vcodec!^=av01]+ba/bv*+ba/b",
        _ => "bv*+ba/b",
    };
    (
        format,
        format!(
            "res:{}",
            if height > 0 {
                height as u32
            } else {
                ytdlp::auto_height(light)
            }
        ),
    )
}

/// Opciones de mpv del modo ligero: el dibujo sencillo del perfil «fast» de
/// mpv (lo que más cuesta en una GPU modesta) y menos memoria para el búfer.
const LIGHT_OPTIONS: [(&str, &str); 11] = [
    ("demuxer-max-bytes", "32MiB"),
    ("demuxer-max-back-bytes", "8MiB"),
    ("scale", "bilinear"),
    ("dscale", "bilinear"),
    ("cscale", "bilinear"),
    ("dither-depth", "no"),
    ("correct-downscaling", "no"),
    ("linear-downscaling", "no"),
    ("sigmoid-upscaling", "no"),
    ("deband", "no"),
    ("hdr-compute-peak", "no"),
];

/// Cómo van los flujos que elige y lee la app (ver `stream`) con el vídeo abierto.
#[derive(Clone, Copy, PartialEq)]
enum Direct {
    Fresh,
    /// Ya se pidieron enlaces nuevos tras un fallo.
    Renewed,
    /// Han fallado: se reproduce con mpv y su yt-dlp.
    Off,
}

/// Lo que se sabe del vídeo que se va a abrir por su tarjeta o su enlace
/// (ver `play_url`).
#[derive(Default)]
struct OpenHint {
    live: bool,
    /// Segundo que pide el enlace («…&t=90»).
    start: Option<f64>,
    /// Miniatura, para mostrarla mientras carga (ver `show_poster`).
    poster: Option<String>,
}

fn playback_label(height: i32) -> String {
    match height {
        0 => t!("Automática").into(),
        h if h < 0 => t!("Solo audio").into(),
        h => format!("{h}p"),
    }
}

/// Tamaño mínimo de la ventana (ver min-width y min-height en app.slint).
const MIN_WIDTH: f32 = 640.0;
/// Cada cuánto se mira si el vídeo pierde fotogramas (ver `check_frame_drops`).
const DROP_CHECK: Duration = Duration::from_secs(5);
/// Cuánto se recuerda (en segundos) que el equipo no daba abasto: puede haber
/// sido cosa de un rato (otro programa, la batería…).
const SLOW_TTL: u64 = 7 * 24 * 3600;
const MIN_HEIGHT: f32 = 400.0;

const SPEEDS: [(&str, f64); 6] = [
    ("0,5×", 0.5),
    ("0,75×", 0.75),
    ("1×", 1.0),
    ("1,25×", 1.25),
    ("1,5×", 1.5),
    ("2×", 2.0),
];

// Identificadores de propiedades observadas de mpv.
const P_PAUSE: u64 = 1;
const P_TIME: u64 = 2;
const P_DURATION: u64 = 3;
const P_VOLUME: u64 = 4;
const P_MUTE: u64 = 5;
const P_TITLE: u64 = 6;
const P_CACHE_WAIT: u64 = 7;
const P_CACHE_TIME: u64 = 8;
const P_SPEED: u64 = 9;
const P_HEIGHT: u64 = 10;
const P_EOF: u64 = 11;

const DL_QUEUED: i32 = 0;
const DL_RUNNING: i32 = 1;
const DL_PROCESSING: i32 = 2;
const DL_DONE: i32 = 3;
const DL_ERROR: i32 = 4;
const DL_CANCELLED: i32 = 5;
/// Cuánto tiempo, tras un 429 de subtítulos, los trabajos nuevos arrancan sin
/// pedir subtítulos (valor inicial razonable, no medido).
const CAPTION_COOLDOWN: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
struct DownloadEntry {
    process: Option<ytdlp::DownloadProcess>,
    path: Option<PathBuf>,
    dir: PathBuf,
    merged: bool,
    /// Qué se descarga y de dónde (para repetirlo con JavaScript si falla).
    job: Option<(DownloadRequest, String)>,
    mode: Mode,
    /// Fracaso de subtítulos ya degradado: se sigue sin ellos. Afecta al
    /// lanzamiento (strips captions) y a la etiqueta del éxito.
    captions_dropped: Option<ytdlp::CaptionFailure>,
}

struct State {
    app: slint::Weak<AppWindow>,
    mpv: Rc<mpv::Mpv>,
    tools: RefCell<Tools>,
    config: RefCell<Config>,
    current_url: RefCell<Option<String>>,
    info: RefCell<Option<VideoInfo>>,
    info_generation: Cell<u64>,
    /// El vídeo espera su información para empezar (ver `play_url`).
    awaiting_info: Cell<bool>,
    /// Se reproduce con los flujos elegidos por la app (ver `stream`); si
    /// fallan, se repite con mpv y su yt-dlp.
    direct: Cell<bool>,
    direct_stage: Cell<Direct>,
    /// Valores de mpv por defecto, para volver a ellos al salir del modo
    /// ligero (ver `LIGHT_OPTIONS`).
    render_defaults: RefCell<Vec<(&'static str, String)>>,
    /// Fotogramas perdidos en la última comprobación: (total, posición, avisos).
    drops: Cell<Option<(f64, f64, u32)>>,
    drop_timer: slint::Timer,
    trim_timer: slint::Timer,
    /// Punto en el que seguir cuando llegue la información (enlaces renovados).
    resume_at: Cell<Option<f64>>,
    /// Segundo que se ha pedido a mpv, hasta que empieza a reproducir ahí.
    wanted: Cell<Option<f64>>,
    /// Modo que ha hecho falta con el vídeo abierto para reproducirlo y para
    /// consultar su información (ver `ytdlp::Mode`).
    play_mode: Cell<Mode>,
    info_mode: Cell<Mode>,
    /// Navegadores de los que se puede tomar la sesión de YouTube.
    browsers: RefCell<Vec<account::Browser>>,
    /// Espera del inicio con código en curso (se cancela al cerrar el diálogo).
    code_wait: RefCell<Option<Arc<AtomicBool>>>,
    quality_heights: RefCell<Vec<Option<u32>>>,
    /// El vídeo actual es un directo.
    live: Cell<bool>,
    hint: RefCell<OpenHint>,
    /// Se ha dejado el vídeo para navegar con la pista de vídeo de mpv
    /// desactivada, y al volver se espera a su primer fotograma.
    video_hidden: Cell<bool>,
    /// Pista de vídeo quitada en mpv (fuera de su página).
    video_off: Cell<bool>,
    /// Vuelve a quitarla si el ratón deja el reproductor reducido sin volver.
    warm_timer: slint::Timer,
    video_returning: Cell<bool>,
    returning_timer: slint::Timer,
    /// Última vez que se guardó por dónde va el vídeo.
    progress_saved: Cell<Instant>,
    /// Un flujo se ha cortado: al acabarse el búfer no es el final del vídeo.
    stream_broken: Cell<bool>,
    /// El servicio de subtítulos está limitando peticiones (HTTP 429): los
    /// trabajos nuevos arrancan directamente sin subtítulos hasta que pase.
    caption_cooldown: Cell<Option<Instant>>,
    live_reconnects: Cell<u32>,
    live_started: Cell<Option<Instant>>,
    /// Directo con línea temporal propia (ver `stream::live`).
    live_dvr: RefCell<Option<stream::Live>>,
    /// Cambia con cada apertura de un directo: sólo vale la última pedida.
    live_opening: Cell<u32>,
    /// Fuente PREFERIDA para páginas nuevas (la de la página abierta manda,
    /// ver `nav::current_source`).
    source: Cell<crate::ids::SourceId>,
    /// Marca de la última petición de página: la anterior se da por cancelada.
    cancela: std::sync::Arc<std::sync::atomic::AtomicU64>,
    shorts: RefCell<nav::ShortsQueue>,
    /// Alturas de las opciones de calidad del reproductor (ver `playback_format`).
    playback_heights: RefCell<Vec<i32>>,
    /// Altura real del vídeo que se está reproduciendo.
    video_height: Cell<i32>,
    /// Subtítulos del vídeo abierto y el elegido en el reproductor.
    sub_tracks: RefCell<Vec<SubTrack>>,
    sub_selected: RefCell<Option<usize>>,
    /// Idiomas de la lista «Traducir a…» del menú de subtítulos, mientras se
    /// ve (vacía: el menú normal).
    sub_languages: RefCell<Vec<String>>,
    /// Vistas previas de la barra (ver `seek_hover`): el storyboard del
    /// vídeo, la hoja pedida (y si ya está a la vista) y el fotograma bajo el
    /// puntero (x, y en la hoja).
    storyboard: RefCell<Option<ytdlp::Storyboard>>,
    seek_sheet: Cell<Option<(u32, bool)>>,
    seek_cell: Cell<(u32, u32)>,
    side: sidebar::SideChannels,
    sub_files: RefCell<HashMap<String, PathBuf>>,
    nav: RefCell<nav::Nav>,
    related: RefCell<nav::Related>,
    subs_cache: RefCell<Option<(Instant, Vec<youtube::Item>)>>,
    format_list: RefCell<Vec<ytdlp::Format>>,
    audio_choices: RefCell<Vec<AudioFormat>>,
    downloads: Rc<VecModel<DownloadItem>>,
    entries: RefCell<HashMap<i32, DownloadEntry>>,
    next_download: Cell<i32>,
    autoload: slint::Timer,
    file_loading: Cell<bool>,
    cache_wait: Cell<bool>,
    seeking: Cell<bool>,
    last_error: RefCell<String>,
    /// Tema aplicado (ver `apply_theme`).
    theme: RefCell<Option<gtk_theme::ThemeData>>,
    /// Escala del escritorio y la que se ha puesto a la ventana (la del
    /// escritorio por la ampliación elegida en la app).
    system_scale: Cell<f32>,
    window_scale: Cell<f32>,
    /// Error al preparar la salida de vídeo; se muestra al reproducir algo.
    video_error: Rc<RefCell<String>>,
    /// Copia descargada del vídeo abierto, si se está reproduciendo ésa.
    local: RefCell<Option<library::LocalFile>>,
    updater: RefCell<Option<Updater>>,
    update: Cell<Update>,
    /// Texto de la opción del menú, sin traducir, y la versión que nombra.
    update_text: RefCell<(&'static str, String)>,
    /// Al cerrar, volver a abrir con la versión nueva.
    restart: Cell<bool>,
}

/// Cómo se le pide algo al actualizador, y con qué se avisa en el escritorio.
type Updater = (Sender<Renew>, Arc<dyn Hub>);

const UPDATE_CHECK: &str = i18n::n("Buscar actualizaciones");

/// En qué está la versión nueva: decide qué hace la opción del menú.
#[derive(Default, Clone, Copy, PartialEq)]
enum Update {
    #[default]
    None,
    Busy,
    New,
    Ready,
}

thread_local! {
    static STATE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

/// Ejecuta `f` con el estado global (sólo en el hilo de la interfaz).
fn with_state(f: impl FnOnce(&Rc<State>)) {
    let st = STATE.with(|s| s.borrow().clone());
    if let Some(st) = st {
        f(&st);
    }
}

/// Encola `f` en el hilo de la interfaz desde cualquier hilo.
fn on_ui(f: impl FnOnce(&Rc<State>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_state(f));
}

/// Ejecuta `work` en otro hilo y entrega el resultado en el de la interfaz.
fn background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&Rc<State>, T) + Send + 'static,
) {
    std::thread::spawn(move || {
        let result = work();
        on_ui(move |st| done(st, result));
    });
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn strings(v: impl IntoIterator<Item = impl Into<SharedString>>) -> ModelRc<SharedString> {
    model(v.into_iter().map(Into::into).collect())
}

fn strings_tabs(v: &[&str]) -> ModelRc<TabItem> {
    model(
        v.iter()
            .map(|t| TabItem {
                title: (*t).into(),
                badge: "".into(),
            })
            .collect(),
    )
}

/// Una carpeta por proceso: así una instancia no borra los subtítulos que
/// está usando otra (ver `clean_stale`).
fn subs_cache_dir() -> PathBuf {
    subs_cache_root().join(std::process::id().to_string())
}

fn subs_cache_root() -> PathBuf {
    util::app_cache_dir().join("subs")
}

/// Borra de `root`, que tiene una carpeta por proceso, las de instancias que
/// ya no se están ejecutando (y archivos sueltos de versiones anteriores).
fn clean_stale(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        let alive = e
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|pid| Path::new(&format!("/proc/{pid}")).exists());
        if !alive {
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
        }
    }
}

/// Parte de un nombre de archivo que viene de la web (idioma, extensión, id):
/// sólo caracteres seguros y sin «..».
fn safe_component(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    let s = s.trim_start_matches('.').replace("..", ".");
    if s.is_empty() {
        "x".into()
    } else {
        s
    }
}

/// Un ajuste que se puede fijar por fuente. La primera opción de cada uno es
/// siempre «heredado», que quita el valor propio.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Clase {
    SiNo,
    Modo,
    Altura,
}

struct Ajuste {
    nombre: &'static str,
    clase: Clase,
}

/// El nombre que se lee en el panel. Va con `t!` para que el extractor de
/// traducciones lo vea (un literal suelto no llegar a los catálogos).
fn etiqueta(a: &Ajuste) -> &'static str {
    match a.nombre {
        "antibot" => t!("Protección contra bloqueos"),
        "performance" => t!("Modo de dibujo"),
        "prefer_h264" => t!("Preferir H.264"),
        "embed_subs" => t!("Incrustar subtítulos al descargar"),
        "video_max_height" => t!("Altura máxima"),
        _ => "",
    }
}

/// Los que salen en el panel, en orden. El nombre es el del campo en la
/// configuración: si no coincide, no guarda.
const AJUSTES: &[Ajuste] = &[
    Ajuste {
        nombre: "antibot",
        clase: Clase::SiNo,
    },
    Ajuste {
        nombre: "performance",
        clase: Clase::Modo,
    },
    Ajuste {
        nombre: "prefer_h264",
        clase: Clase::SiNo,
    },
    Ajuste {
        nombre: "embed_subs",
        clase: Clase::SiNo,
    },
    Ajuste {
        nombre: "video_max_height",
        clase: Clase::Altura,
    },
];

/// Alturas que se ofrecen tal cual; cualquier otra se añade a la lista.
const ALTURAS: [u32; 4] = [720, 1080, 1440, 2160];

/// Las opciones de un ajuste, con «heredado» delante.
fn opciones(clase: Clase) -> Vec<String> {
    let mut v = vec![t!("Heredado del ajuste general").to_string()];
    match clase {
        Clase::SiNo => v.extend([t!("Sí").to_string(), t!("No").to_string()]),
        Clase::Modo => v.extend([
            t!("Calidad").to_string(),
            t!("Automático").to_string(),
            t!("Ligero").to_string(),
        ]),
        Clase::Altura => v.extend(ALTURAS.iter().map(|h| format!("{h}p"))),
    }
    v
}

/// El valor que corresponde a una opción. `None` es heredar.
fn valor(clase: Clase, opcion: usize) -> Option<i64> {
    match (clase, opcion) {
        (_, 0) => None,
        (Clase::SiNo, 1) => Some(1),
        (Clase::SiNo, _) => Some(0),
        (Clase::Modo, 1) => Some(1),
        (Clase::Modo, 2) => Some(0),
        (Clase::Modo, _) => Some(2),
        (Clase::Altura, i) => Some(ALTURAS[i - 1] as i64),
    }
}

/// Qué opción está elegida. `fuera` cuando el valor guardado no está en la
/// lista (p. ej. una altura puesta a mano).
fn opcion(clase: Clase, actual: Option<i64>) -> (i32, bool) {
    let Some(v) = actual else { return (0, false) };
    let i = match clase {
        Clase::SiNo => (v != 0).then_some(1).or(Some(2)),
        Clase::Modo => match v {
            1 => Some(1),
            0 => Some(2),
            2 => Some(3),
            _ => None,
        },
        Clase::Altura => u32::try_from(v)
            .ok()
            .and_then(|v| ALTURAS.iter().position(|h| *h == v))
            .map(|p| p + 1),
    };
    i.map_or((0, true), |i| (i as i32, false))
}

impl State {
    /// Lo que la fuente fija de ese campo, sin resolver. El `match` tiene que
    /// cubrir todos los nombres de `AJUSTES`. Fuera va `Some` si el nombre es
    /// un campo conocido: así la comprobación de abajo sirve de algo.
    fn propio_de(cfg: &crate::config::SourceCfg, nombre: &str) -> Option<Option<i64>> {
        Some(match nombre {
            "antibot" => cfg.antibot.map(i64::from),
            "performance" => cfg.performance.map(i64::from),
            "prefer_h264" => cfg.prefer_h264.map(i64::from),
            "embed_subs" => cfg.embed_subs.map(i64::from),
            "video_max_height" => cfg.video_max_height.map(i64::from),
            _ => return None,
        })
    }

    /// Lo que la fuente fija de ese campo, sin resolver.
    fn propio(&self, cfg: &crate::config::SourceCfg, a: &Ajuste) -> Option<i64> {
        let campo = Self::propio_de(cfg, a.nombre);
        debug_assert!(campo.is_some(), "ajuste sin campo: {}", a.nombre);
        campo.flatten()
    }

    /// Lo que vale el campo ya resuelto contra el ajuste general. Los de sí/no
    /// valen sí mientras no se diga otra cosa, igual que al aplicarlos.
    fn efectivo(&self, cfg: &crate::config::SourceCfg, a: &Ajuste) -> i64 {
        self.propio(cfg, a)
            .unwrap_or(i64::from(a.clase == Clase::SiNo))
    }

    /// Vuelve a pintar la sección con lo que hay guardado.
    fn refrescar_fuente(&self) {
        let app = self.app();
        let source = self.source.get();
        let (crudo, resuelto) = {
            let c = self.config.borrow();
            (c.crudo_de(source), c.resueltos(source))
        };
        let mut filas: Vec<SourceRow> = Vec::with_capacity(AJUSTES.len());
        for (indice, a) in AJUSTES.iter().enumerate() {
            let propio = self.propio(&crudo, a);
            let (mut current, fuera) = opcion(a.clase, propio);
            let mut opciones: Vec<slint::SharedString> =
                opciones(a.clase).into_iter().map(Into::into).collect();
            let efectivo = self.efectivo(&resuelto, a);
            if fuera {
                // Un valor que no está en la lista se añade, para no perderlo.
                let puesto = self.efectivo(&crudo, a);
                opciones.push(match a.clase {
                    Clase::Altura => format!("{puesto}p").into(),
                    _ => puesto.to_string().into(),
                });
                current = opciones.len() as i32 - 1;
            }
            let estado: String = if propio.is_some() {
                t!("Propio de esta fuente").to_string()
            } else {
                t!("Heredado: {}", texto_valor(a.clase, efectivo))
            };
            filas.push(SourceRow {
                indice: indice as i32,
                texto: etiqueta(a).into(),
                opciones: ModelRc::from(Rc::new(VecModel::from(opciones))),
                current,
                estado: estado.into(),
                propio: propio.is_some(),
            });
        }
        app.set_source_rows(ModelRc::from(Rc::new(VecModel::from(filas))));
        app.set_source_available(true);
    }

    /// Cambia la fuente abierta y repinta lo que depende de ella.
    #[allow(dead_code, reason = "aún se abre siempre la misma fuente")]
    fn cambiar_fuente(&self, source: crate::ids::SourceId) {
        if self.source.get() == source {
            return;
        }
        self.source.set(source);
        self.refrescar_fuente();
        self.aplicar_fuente();
    }

    /// Fija o vuelve a heredar un ajuste de la fuente abierta.
    fn fuente_cambiada(&self, indice: i32, opcion: i32) {
        let Some(a) = usize::try_from(indice).ok().and_then(|i| AJUSTES.get(i)) else {
            return;
        };
        if opcion < 0 {
            return;
        }
        // La última opción puede ser un valor de fuera de la lista: entonces
        // no hay nada que cambiar, porque ya es el que está guardado.
        if opcion >= opciones(a.clase).len() as i32 {
            return;
        }
        let source = self.source.get();
        let nuevo = valor(a.clase, opcion as usize);
        // Volver a elegir lo mismo no toca el fichero (ni pierde el foco).
        let actual = {
            let c = self.config.borrow();
            self.propio(&c.crudo_de(source), a)
        };
        if actual == nuevo {
            return;
        }
        let mut fallo = false;
        {
            let mut c = self.config.borrow_mut();
            match nuevo {
                None => c.olvidar(source, a.nombre),
                // El valor va con el tipo del campo, no con el de la opción:
                // un interruptor espera booleano y el resto, número.
                Some(v) => {
                    let json = if a.clase == Clase::SiNo {
                        serde_json::Value::Bool(v != 0)
                    } else {
                        serde_json::Value::from(v)
                    };
                    if !c.sources.get_mut(source).meter(a.nombre, json) {
                        fallo = true;
                    }
                }
            }
            c.save();
        }
        self.refrescar_fuente();
        self.aplicar_fuente();
        if fallo {
            // El valor no entró: el desplegable se repinta con lo que hay de
            // verdad, pero conviene decirlo.
            self.toast(t!("No se pudo guardar el ajuste de esta fuente"));
        }
    }

    /// Lleva a la aplicación y al reproductor lo que la fuente tiene puesto.
    fn aplicar_fuente(&self) {
        let a = self.ajustes();
        let app = self.app();
        // El interruptor del panel es el ajuste general: aquí se pone el que
        // vale para esta fuente, que es el que lee la descarga.
        app.set_h264_efectivo(a.prefer_h264.unwrap_or(true));
        // El modo va por `apply_performance`, que además repinta.
        self.apply_performance(false);
    }
}

/// Cómo se lee un valor en el texto de estado.
fn texto_valor(clase: Clase, v: i64) -> String {
    match clase {
        Clase::SiNo => {
            if v != 0 {
                t!("sí").to_string()
            } else {
                t!("no").to_string()
            }
        }
        Clase::Modo => match v {
            1 => t!("calidad").to_string(),
            2 => t!("ligero").to_string(),
            _ => t!("automático").to_string(),
        },
        Clase::Altura if v <= 0 => t!("la mejor disponible").to_string(),
        Clase::Altura => format!("{v}p"),
    }
}

impl State {
    fn app(&self) -> AppWindow {
        self.app.upgrade().expect("ventana destruida")
    }

    fn toast(&self, text: impl Into<SharedString>) {
        self.app().invoke_show_toast(text.into());
    }

    fn update_loading(&self) {
        let app = self.app();
        // Lo de volver al vídeo sólo se ve en su página (puede empezar antes,
        // ver `warm_video`).
        let returning = self.video_returning.get() && app.get_page() == 1;
        let loading =
            self.file_loading.get() || self.cache_wait.get() || self.seeking.get() || returning;
        app.set_loading(loading);
    }

    fn set_storyboard(&self, board: Option<ytdlp::Storyboard>) {
        if *self.storyboard.borrow() == board {
            return;
        }
        *self.storyboard.borrow_mut() = board;
        self.seek_sheet.set(None);
        self.app().set_seek_frame(SeekFrame::default());
    }

    /// El puntero pasa por la barra en ese segundo: su fotograma se recorta
    /// de la hoja del storyboard, que se descarga y decodifica una vez (las
    /// que se quedan atrás al moverlo deprisa se descartan). Mientras llega
    /// una hoja nueva se ve el fotograma anterior.
    fn seek_hover(&self, secs: f32) {
        static CURRENT: AtomicU64 = AtomicU64::new(0);
        let (sheet, x, y) = {
            let board = self.storyboard.borrow();
            let Some(board) = board.as_ref() else { return };
            let (sheet, x, y) = board.locate(secs as f64);
            if self.seek_sheet.get().is_some_and(|s| s.0 == sheet) {
                self.seek_cell.set((x, y));
                if self.seek_sheet.get() == Some((sheet, true)) {
                    self.show_seek_frame(None);
                }
                return;
            }
            let gen = CURRENT.fetch_add(1, Ordering::Relaxed) + 1;
            thumbs::request_sheet(
                &board.sheet_url(sheet),
                move || CURRENT.load(Ordering::Relaxed) == gen,
                move |px| {
                    on_ui(move |st| {
                        let waiting = move |st: &State| {
                            CURRENT.load(Ordering::Relaxed) == gen
                                && st.seek_sheet.get() == Some((sheet, false))
                        };
                        if !waiting(st) {
                            return;
                        }
                        if let Some(px) = px {
                            st.seek_sheet.set(Some((sheet, true)));
                            st.show_seek_frame(Some(px.into_image()));
                            return;
                        }
                        // Ha fallado: sin fotograma, y dentro de un rato se
                        // puede volver a pedir.
                        st.app().set_seek_frame(SeekFrame::default());
                        slint::Timer::single_shot(Duration::from_secs(3), move || {
                            with_state(|st| {
                                if waiting(st) {
                                    st.seek_sheet.set(None);
                                }
                            })
                        });
                    })
                },
            );
            (sheet, x, y)
        };
        self.seek_sheet.set(Some((sheet, false)));
        self.seek_cell.set((x, y));
    }

    /// El fotograma bajo el puntero, de la hoja que se ve (o de ésa, nueva).
    fn show_seek_frame(&self, sheet: Option<slint::Image>) {
        let board = self.storyboard.borrow();
        let Some(board) = board.as_ref() else { return };
        let app = self.app();
        let (x, y) = self.seek_cell.get();
        let old = app.get_seek_frame();
        let frame = SeekFrame {
            sheet: sheet.unwrap_or(old.sheet.clone()),
            x: x as i32,
            y: y as i32,
            width: board.width as i32,
            height: board.height as i32,
        };
        if frame != old {
            app.set_seek_frame(frame);
        }
    }

    /// mpv ha dibujado un fotograma: si se esperaba al volver al vídeo (ver
    /// `nav::set_page`), ya se puede mostrar.
    fn video_frame_shown(&self) {
        if self.video_returning.replace(false) {
            self.app().set_video_ready(true);
            self.app().set_poster(slint::Image::default());
            self.update_loading();
        }
    }

    // --- Reproducción -------------------------------------------------------

    /// Reproduce una URL en la página del vídeo (ver `nav::open_watch`).
    fn play_url(self: &Rc<Self>, url: &str) {
        let app = self.app();
        // Son de este vídeo: no deben quedar para el siguiente aunque éste no se abra.
        let OpenHint {
            live,
            start,
            poster,
        } = self.hint.take();
        // La copia descargada, si la hay: la de vídeo siempre (empieza al
        // momento y no gasta datos); la de sólo audio, si no hay conexión.
        let offline = net::offline();
        let local = ytdlp::youtube_id(url)
            .and_then(|id| library::find(&self.config.borrow().library_dirs(), &id, offline));
        if local.is_none() && self.tools.borrow().ytdlp.is_none() {
            self.toast(if app.get_ytdlp_busy() {
                t!("Espera a que termine de instalarse yt-dlp")
            } else {
                t!("Primero instala yt-dlp desde el panel de descargas")
            });
            app.set_sidebar_mode(1);
            app.set_sidebar_visible(true);
            return;
        }
        let same = self.current_url.borrow().as_deref() == Some(url);
        if same && app.get_has_media() && app.get_player_error().is_empty() {
            if let Some(t) = start {
                self.seek_to(t);
            }
            app.invoke_focus_player();
            return;
        }
        self.note_progress(true);
        *self.current_url.borrow_mut() = Some(url.to_string());
        dbg_log(&format!("abrir {url}"));
        self.live.set(live);
        self.live_reconnects.set(0);
        self.stop_live_dvr();
        self.play_mode.set(Mode::Fast);
        let short = self.select_short(url);
        app.set_short_mode(short);
        if !short {
            stream::clear_preloaded();
        }
        let poster = poster.or_else(|| ytdlp::youtube_id(url).map(|id| self.src().thumb(&id)));
        self.show_poster(poster);
        // Los Shorts se repiten hasta pasar al siguiente.
        let _ = self
            .mpv
            .set_property_string("loop-file", if short { "inf" } else { "no" });
        self.set_playback_choices(None);
        self.set_subtitle_tracks(Vec::new());
        self.direct_stage.set(Direct::Fresh);
        // Desde donde lo pide el enlace o, si no, donde se dejó.
        let resume = || {
            ytdlp::youtube_id(url)
                .filter(|_| !short && !live)
                .and_then(|id| {
                    progress::resume(&crate::ids::ContentId {
                        source: crate::ids::SourceId::ALL[0],
                        id,
                    })
                })
        };
        self.resume_at.set(start.or_else(resume));
        // La app elige los flujos con la información del vídeo (que ya puede
        // estar pedida) y los lee por trozos: mucho más rápido que dejar que
        // mpv lance su propio yt-dlp. Los directos también (ver `start_live`).
        let wait = stream::available();
        *self.local.borrow_mut() = local.clone();
        self.show_pending_media();
        if let Some(f) = &local {
            dbg_log(&format!("copia descargada: {}", f.path.display()));
            self.start_playback(url, self.resume_at.take());
            if f.audio_only {
                self.toast(t!("Sin conexión: se reproduce el audio que descargaste"));
            }
        } else if offline {
            self.file_loading.set(false);
            self.update_loading();
            app.set_player_error(
                t!("Sin conexión a Internet. Este vídeo no está descargado: podrás verlo cuando vuelva la conexión.").into(),
            );
        } else if !wait {
            self.start_playback(url, self.resume_at.take());
        }
        // Con la copia, la información sólo hace falta para el panel de descargas.
        self.fetch_info(url);
        self.awaiting_info.set(wait && local.is_none() && !offline);
        app.invoke_focus_player();
    }

    /// Reproductor en espera de la información del vídeo.
    fn show_pending_media(&self) {
        let _ = self.mpv.command(&["stop"]);
        let app = self.app();
        app.set_player_offer_sign_in(false);
        app.set_has_media(true);
        app.set_player_error("".into());
        self.clear_player();
        // La espera al volver al vídeo (ver `nav::set_page`) era del anterior.
        self.video_returning.set(false);
        app.set_chapters(ModelRc::default());
        self.set_storyboard(None);
        self.file_loading.set(true);
        self.update_loading();
    }

    /// Quita del reproductor lo del vídeo anterior.
    fn clear_player(&self) {
        let app = self.app();
        app.set_media_title("".into());
        app.set_position(0.0);
        app.set_duration(0.0);
        app.set_cache_end(-1.0);
        // Oculta su último fotograma hasta que llegue el nuevo.
        app.set_video_ready(false);
        self.video_height.set(0);
    }

    /// Vuelve a pedir la información del vídeo (enlaces nuevos) y lo abre
    /// donde iba cuando llegue.
    fn reopen_after_info(&self, url: &str) {
        self.resume_at.set(self.resume_position());
        self.show_pending_media();
        self.fetch_info(url);
        self.awaiting_info.set(true);
    }

    /// Anota por dónde va el vídeo (ver `progress`); `save`: también en disco.
    fn note_progress(&self, save: bool) {
        let app = self.app();
        if !app.get_has_media()
            || self.live.get()
            || app.get_short_mode()
            || self.file_loading.get()
        {
            return;
        }
        if let Some(id) = self
            .current_url
            .borrow()
            .as_deref()
            .and_then(ytdlp::youtube_id)
        {
            progress::note(
                &crate::ids::ContentId {
                    source: crate::ids::SourceId::ALL[0],
                    id,
                },
                app.get_position() as f64,
                app.get_duration() as f64,
            );
        }
        if save {
            self.progress_saved.set(Instant::now());
            progress::save();
        }
    }

    /// Por dónde seguir al volver a abrir el vídeo (otra calidad, otro modo…):
    /// donde va o, si aún no ha empezado, donde se había pedido.
    fn resume_position(&self) -> Option<f64> {
        self.wanted
            .get()
            .or_else(|| Some(self.app().get_position() as f64).filter(|p| *p > 1.0))
    }

    /// Capítulo que se reproduce en el segundo `t`.
    fn chapter_at(&self, t: f32) -> SharedString {
        self.app()
            .get_chapters()
            .iter()
            .take_while(|c| c.start <= t)
            .last()
            .map(|c| c.title)
            .unwrap_or_default()
    }

    fn start_playback(&self, url: &str, start: Option<f64>) {
        let app = self.app();
        app.set_player_offer_sign_in(false);
        app.set_has_media(true);
        app.set_player_error(self.video_error.borrow().as_str().into());
        if start.is_none() {
            self.clear_player();
        }
        self.last_error.borrow_mut().clear();
        self.stream_broken.set(false);
        self.wanted.set(start);
        self.file_loading.set(true);
        self.update_loading();
        let live = self.live.get();
        if live && self.local.borrow().is_none() && self.direct_stage.get() != Direct::Off {
            if let Some(sources) = self.live_sources(url) {
                self.start_live(url, sources, start);
                return;
            }
        }
        self.stop_live_dvr();
        let (format, sort) =
            playback_format(self.config.borrow().playback_height, live, self.light());
        let _ = self.mpv.set_property_string("ytdl-format", format);
        // «sub-langs=none»: los subtítulos los añade la app al elegirlos (el
        // hook de mpv cargaría todas las pistas del vídeo).
        let mut raw = format!("sub-langs=none,format-sort={sort}");
        for (name, value) in self.tools_de_fuente().mode_options(self.play_mode.get()) {
            raw.push_str(&format!(",{name}={value}"));
        }
        let _ = self.mpv.set_property_string("ytdl-raw-options", &raw);
        // En directo, el final del flujo (un corte) debe terminar el archivo
        // para reconectar, no quedarse parado en el último fotograma.
        let _ = self
            .mpv
            .set_property_string("keep-open", if live { "no" } else { "yes" });
        let local = self
            .local
            .borrow()
            .as_ref()
            .map(|f| (f.path.to_string_lossy().into_owned(), f.title.clone()));
        let direct = (local.is_none() && !live && self.direct_stage.get() != Direct::Off)
            .then(|| self.direct_streams(url))
            .flatten();
        self.direct.set(direct.is_some());
        let title = match &local {
            Some((_, title)) => title.clone(),
            None => direct
                .as_ref()
                .and_then(|_| self.info.borrow().as_ref().and_then(|i| i.title.clone()))
                .unwrap_or_default(),
        };
        let target = local
            .as_ref()
            .map(|(p, _)| p.as_str())
            .or(direct.as_ref().map(|(v, _)| v.as_str()))
            .unwrap_or(url);
        let audio = direct.as_ref().and_then(|(_, a)| a.as_deref());
        self.load_in_mpv(target, audio, &title, start.filter(|_| !live));
    }

    /// Abre `target` en mpv (con `audio` como pista aparte) desde `start`.
    fn load_in_mpv(&self, target: &str, audio: Option<&str>, title: &str, start: Option<f64>) {
        // «start» como opción global en vez de `loadfile … replace -1 start=…`:
        // el índice posicional de loadfile no existe antes de mpv 0.38.
        let _ = self.mpv.set_property_string(
            "start",
            &start.map_or_else(|| "none".to_string(), |t| format!("{t:.2}")),
        );
        let _ = self.mpv.set_property_string("force-media-title", title);
        // «change-list … append»: una URL lleva «:», que separaría la lista.
        let _ = self.mpv.command(&["change-list", "audio-files", "clr", ""]);
        if let Some(audio) = audio {
            let _ = self
                .mpv
                .command(&["change-list", "audio-files", "append", audio]);
        }
        if let Err(e) = self.mpv.command(&["loadfile", target, "replace"]) {
            self.app().set_player_error(format!("mpv: {e}").into());
        }
        let _ = self.mpv.set_flag("pause", false);
    }

    /// Flujos (vídeo y audio) y duración de los trozos del directo abierto,
    /// si yt-dlp los ha dado (ver `stream::live`).
    fn live_sources(&self, url: &str) -> Option<(stream::Source, Option<stream::Source>, f64)> {
        let info = self.info.borrow();
        let info = info.as_ref().filter(|i| {
            i.is_live == Some(true) && ytdlp::youtube_id(url).as_deref() == Some(i.id.as_str())
        })?;
        let (video, audio) = info.playback(self.config.borrow().playback_height, self.light())?;
        let main = video.or(audio).filter(|f| f.segmented())?;
        let audio = audio.filter(|a| video.is_some() && a.url.is_some());
        dbg_log(&format!(
            "directo: {} + {}",
            main.format_id,
            audio.map_or("-", |a| &a.format_id)
        ));
        main.url.as_ref()?;
        Some((
            self.stream_source(url, main),
            audio.map(|a| self.stream_source(url, a)),
            main.target_duration.unwrap_or(5.0),
        ))
    }

    /// Abre un directo con su línea temporal (ver `stream::live`) desde `at`
    /// segundos, o en vivo. Si no se puede, como antes (mpv con su yt-dlp).
    fn start_live(
        &self,
        url: &str,
        (video, audio, seconds): (stream::Source, Option<stream::Source>, f64),
        at: Option<f64>,
    ) {
        let opening = self.live_opening.get() + 1;
        self.live_opening.set(opening);
        let url = url.to_string();
        background(
            move || stream::live(video, audio, seconds, at),
            move |st, result| {
                if st.live_opening.get() != opening {
                    return; // se ha saltado a otro punto o se ha abierto otro vídeo
                }
                let Some((live, video, audio)) = result else {
                    dbg_log("directo: sin trozos, se pasa a mpv");
                    st.direct_stage.set(Direct::Off);
                    st.start_playback(&url, None);
                    return;
                };
                let app = st.app();
                let start = at.map(|t| (t - live.offset()).max(0.0));
                // Lo que falta para estar «en vivo»: los trozos por detrás con los que se empieza.
                app.set_live_margin(live.margin() as f32);
                app.set_live_dvr(true);
                // Sustituye (y para) el anterior justo antes de abrir el nuevo.
                *st.live_dvr.borrow_mut() = Some(live);
                st.direct.set(true);
                // mpv empieza por el principio de la lista (lo normal en una abierta es el final).
                let _ = st
                    .mpv
                    .set_property_string("demuxer-lavf-o", "live_start_index=0");
                let _ = st.mpv.set_property_string("keep-open", "no");
                let title = st
                    .info
                    .borrow()
                    .as_ref()
                    .and_then(|i| i.title.clone())
                    .unwrap_or_default();
                st.load_in_mpv(&video, audio.as_deref(), &title, start);
            },
        );
    }

    fn stop_live_dvr(&self) {
        self.live_opening.set(self.live_opening.get() + 1);
        if self.live_dvr.borrow_mut().take().is_some() {
            let _ = self.mpv.set_property_string("demuxer-lavf-o", "");
        }
        self.app().set_live_dvr(false);
    }

    /// Ir a `t` segundos. En un directo, `t` es de su línea temporal: dentro de
    /// la lista que lee mpv busca mpv; antes de ella, se vuelve a abrir desde ahí.
    fn seek_to(&self, t: f64) {
        let target = match self.live_dvr.borrow().as_ref() {
            None => {
                let _ = self
                    .mpv
                    .command_async(&["seek", &format!("{t:.3}"), "absolute"]);
                return;
            }
            // No más allá de lo publicado (mpv se quedaría esperando).
            Some(live) => {
                let t = t.clamp(0.0, live.live_point());
                self.wanted.set(Some(t));
                if t >= live.offset() {
                    let _ = self.mpv.command_async(&[
                        "seek",
                        &format!("{:.3}", t - live.offset()),
                        "absolute",
                    ]);
                    return;
                }
                t
            }
        };
        let url = self.current_url.borrow().clone();
        if let (Some(url), Some(sources)) = (
            url.as_deref(),
            url.as_deref().and_then(|u| self.live_sources(u)),
        ) {
            self.file_loading.set(true);
            self.update_loading();
            self.start_live(url, sources, Some(target));
        }
    }

    fn seek_relative(&self, d: f64) {
        if self.live_dvr.borrow().is_some() {
            // Varias pulsaciones seguidas se suman aunque la primera no haya llegado.
            self.seek_to(
                self.wanted
                    .get()
                    .unwrap_or(self.app().get_position() as f64)
                    + d,
            );
        } else {
            let _ = self
                .mpv
                .command_async(&["seek", &format!("{d:.3}"), "relative"]);
        }
    }

    /// Miniatura del vídeo mientras carga, como en YouTube: algo se ve al
    /// momento (suele estar ya en la caché de miniaturas).
    pub fn show_poster(&self, url: Option<String>) {
        static CURRENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        use std::sync::atomic::Ordering::Relaxed;
        let id = CURRENT.fetch_add(1, Relaxed) + 1;
        self.app().set_poster(slint::Image::default());
        if let Some(url) = url {
            thumbs::request(
                &url,
                move || CURRENT.load(Relaxed) == id,
                move |px| {
                    on_ui(move |st| {
                        if CURRENT.load(Relaxed) == id && !st.app().get_video_ready() {
                            st.app().set_poster(px.into_image());
                        }
                    })
                },
            );
        }
    }

    /// Cómo leer por trozos (ver `stream`) un formato del vídeo `url`.
    fn stream_source(&self, url: &str, f: &ytdlp::Format) -> stream::Source {
        let link = f.url.clone().unwrap_or_default();
        let clen = util::url_param(&link, "clen").and_then(|c| c.parse().ok());
        let (tools, url, id) = (self.tools_de_fuente(), url.to_string(), f.format_id.clone());
        stream::Source {
            headers: f
                .http_headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            size: f.filesize.map(|s| s as u64).or(clen),
            url: link,
            renew: Some(Arc::new(move |refused| {
                ytdlp::renewed_link(&tools, &url, &id, refused)
            })),
        }
    }

    /// YouTube rechaza un flujo también con enlaces nuevos: se sigue en el
    /// mismo punto con mpv y su yt-dlp (mpv lo daría por acabado, sin error).
    fn stream_refused(&self) {
        let app = self.app();
        if !self.direct.get()
            || self.direct_stage.replace(Direct::Off) == Direct::Off
            || !app.get_has_media()
        {
            return;
        }
        dbg_log("flujo rechazado: se pasa a mpv");
        let url = self.current_url.borrow().clone().unwrap_or_default();
        self.start_playback(&url, self.resume_position());
    }

    /// Se ha perdido la conexión con un flujo, o ha vuelto. Lo que queda en
    /// el búfer se ve; después se avisa (ver `P_EOF`).
    fn stream_lost(&self, lost: bool) {
        self.stream_broken.set(lost);
    }

    /// Trae a memoria el principio de los flujos de un vídeo que se va a
    /// abrir enseguida (los Shorts de al lado).
    pub fn preload_streams(&self, info: &ytdlp::VideoInfo) {
        let Some((video, audio)) =
            info.playback(self.config.borrow().playback_height, self.light())
        else {
            return;
        };
        for f in [video, audio]
            .into_iter()
            .flatten()
            .filter(|f| f.segments.is_none() && f.url.is_some())
        {
            stream::preload(self.stream_source(&nav::watch_url(&info.id), f));
        }
    }

    /// URLs para mpv de los flujos que elige la app (el principal y, si va
    /// aparte, el audio), leídos por trozos (ver `stream`). None: que lo
    /// resuelva mpv.
    fn direct_streams(&self, url: &str) -> Option<(String, Option<String>)> {
        let info = self.info.borrow();
        let info = info
            .as_ref()
            .filter(|i| ytdlp::youtube_id(url).as_deref() == Some(i.id.as_str()))?;
        let (video, audio) = info.playback(self.config.borrow().playback_height, self.light())?;
        stream::clear_playlists();
        stream::drop_unopened();
        let register = |f: &ytdlp::Format| {
            if let Some(s) = &f.segments {
                return stream::playlist(&f.format_id, s, f.target_duration.unwrap_or(2.0));
            }
            stream::available().then(|| stream::register(self.stream_source(url, f)))
        };
        dbg_log(&format!(
            "flujos: {} + {}",
            video.map_or("-".into(), |f| format!(
                "{} {:?} {:?}p",
                f.format_id,
                f.vcodec,
                f.resolution()
            )),
            audio.map_or("-".into(), |f| format!("{} {:?}", f.format_id, f.acodec))
        ));
        match (video, audio) {
            (Some(v), Some(a)) => Some((register(v)?, Some(register(a)?))),
            (Some(f), None) | (None, Some(f)) => Some((register(f)?, None)),
            (None, None) => None,
        }
    }

    fn close_media(&self) {
        self.trim_soon();
        self.note_progress(true);
        let _ = self.mpv.command(&["stop"]);
        self.stop_live_dvr();
        stream::clear_preloaded();
        self.file_loading.set(false);
        self.seeking.set(false);
        self.video_returning.set(false);
        self.video_hidden.set(false);
        self.video_off.set(false);
        self.wanted.set(None);
        let _ = self.mpv.set_property_string("vid", "auto");
        *self.current_url.borrow_mut() = None;
        *self.info.borrow_mut() = None;
        self.awaiting_info.set(false);
        self.info_generation.set(self.info_generation.get() + 1);
        self.reset_related();
        self.set_subtitle_tracks(Vec::new());
        let app = self.app();
        app.set_has_media(false);
        app.set_loading(false);
        app.set_player_error("".into());
        app.set_info_state(0);
        app.set_formats(model(vec![]));
        app.set_video_qualities(strings(Vec::<SharedString>::new()));
        app.set_selected_format(-1);
        app.set_fullscreen(false);
        app.window().set_fullscreen(false);
    }

    /// Opciones de calidad del reproductor: sólo las resoluciones que tiene
    /// el vídeo (hasta que llega su información, sólo la preferida), para no
    /// anunciar una resolución que no es la que se ve.
    fn set_playback_choices(&self, info: Option<&VideoInfo>) {
        let pref = self.config.borrow().playback_height;
        let (heights, labels, selected) = match info.map(|i| i.heights()).filter(|h| !h.is_empty())
        {
            None => (vec![pref], vec![playback_label(pref)], 0),
            Some(hs) => {
                let mut heights = vec![0];
                let mut labels = vec![playback_label(0)];
                for (h, fps) in &hs {
                    heights.push(*h as i32);
                    labels.push(ytdlp::quality_label(*h, *fps));
                }
                heights.push(-1);
                labels.push(playback_label(-1));
                let selected = match pref {
                    0 => 0,
                    p if p < 0 => heights.len() - 1,
                    // La mayor que no supere la preferida (la que elige yt-dlp).
                    p => heights
                        .iter()
                        .position(|h| *h > 0 && *h <= p)
                        .unwrap_or(heights.len() - 2),
                };
                (heights, labels, selected)
            }
        };
        let app = self.app();
        *self.playback_heights.borrow_mut() = heights;
        app.set_playback_qualities(strings(labels));
        app.set_playback_quality(selected as i32);
        self.refresh_auto_label();
    }

    /// «Automática · 720p»: la resolución que realmente se está viendo.
    fn refresh_auto_label(&self) {
        let app = self.app();
        if self.playback_heights.borrow().first() != Some(&0) {
            return;
        }
        let h = self.video_height.get();
        let label = if h > 0 {
            format!("Auto · {h}p")
        } else {
            playback_label(0)
        };
        let model = app.get_playback_qualities();
        if model.row_count() > 0 && model.row_data(0).as_deref() != Some(label.as_str()) {
            model.set_row_data(0, label.into());
        }
    }

    fn set_playback_quality(&self, index: i32) {
        let Some(height) = self.playback_heights.borrow().get(index as usize).copied() else {
            return;
        };
        self.config.borrow_mut().playback_height = height;
        if !net::offline() {
            self.local.borrow_mut().take();
        }
        // Si aún se espera la información, al llegar ya se elige esta calidad.
        let url = self
            .current_url
            .borrow()
            .clone()
            .filter(|_| !self.awaiting_info.get());
        if let Some(url) = url {
            self.start_playback(&url, self.resume_position());
        }
    }

    // --- Subtítulos -----------------------------------------------------------

    fn set_subtitle_tracks(&self, tracks: Vec<SubTrack>) {
        let app = self.app();
        let mut dl = vec![t!("Ninguno").to_string()];
        dl.extend(tracks.iter().map(|t| t.label.clone()));
        app.set_dl_subtitles(strings(dl));
        app.set_subtitle_short("CC".into());
        *self.sub_selected.borrow_mut() = None;
        self.sub_files.borrow_mut().clear();

        // Preferencias: la pista elegida la última vez (mismo idioma) en el
        // reproductor y, al descargar, la del idioma del usuario si se pidió.
        let pref = self.config.borrow().subtitle_pref.clone();
        let find = |pref: &str| -> Option<usize> {
            if pref.is_empty() {
                return None;
            }
            if pref == "orig" {
                return tracks
                    .iter()
                    .position(|t| t.auto && t.key.ends_with("-orig"));
            }
            let find = |auto: bool| {
                tracks
                    .iter()
                    .position(|t| t.auto == auto && ytdlp::lang_base(&t.key) == pref)
            };
            find(false).or_else(|| find(true))
        };
        let mut player_pick = find(&pref);
        let dl_pick = if self.ajustes().embed_subs.unwrap_or(true) {
            find(&pref)
                .or_else(|| find(self.src().ui_language()))
                .or_else(|| (!tracks.is_empty()).then_some(0))
        } else {
            None
        };
        *self.sub_tracks.borrow_mut() = tracks;
        // La última vez se tradujeron a otro idioma: también ahora.
        if player_pick.is_none() && !pref.is_empty() && pref != "orig" {
            player_pick = self.add_translation(&pref);
        }
        self.show_subtitle_menu();
        app.set_dl_subtitle_index(dl_pick.map_or(0, |i| i as i32 + 1));
        if let Some(i) = player_pick {
            self.select_subtitle(i + 1, false);
        }
    }

    /// Menú de subtítulos del reproductor: desactivados, las pistas y, si hay
    /// alguna, «Traducir a otro idioma…» (si se puede) y «Apariencia…».
    fn show_subtitle_menu(&self) {
        let app = self.app();
        self.sub_languages.borrow_mut().clear();
        let tracks = self.sub_tracks.borrow();
        let mut items = vec![t!("Desactivados").to_string()];
        items.extend(tracks.iter().map(|t| t.label.clone()));
        if !tracks.is_empty() {
            if self.can_translate() {
                items.push(i18n::tr(SUB_TRANSLATE).into());
            }
            items.push(i18n::tr(SUB_STYLE).into());
        }
        app.set_subtitles(strings(items));
        app.set_subtitle_index(self.sub_selected.borrow().map_or(0, |i| i as i32 + 1));
    }

    fn can_translate(&self) -> bool {
        self.info.borrow().as_ref().is_some_and(|i| {
            i.translation_langs
                .first()
                .is_some_and(|l| i.translation(&l.0).is_some())
        })
    }

    /// Añade (si no estaba) la pista de los generados traducidos a `lang` y
    /// devuelve su posición.
    fn add_translation(&self, lang: &str) -> Option<usize> {
        let track = self.info.borrow().as_ref()?.translation(lang)?;
        let mut tracks = self.sub_tracks.borrow_mut();
        Some(
            tracks
                .iter()
                .position(|t| t.translated && t.key == track.key)
                .unwrap_or_else(|| {
                    tracks.push(track);
                    tracks.len() - 1
                }),
        )
    }

    /// La lista de idiomas a los que traducir, en el mismo menú (el primero
    /// vuelve atrás).
    fn show_translation_menu(&self) {
        let Some(langs) = self
            .info
            .borrow()
            .as_ref()
            .map(|i| i.translation_langs.clone())
        else {
            return;
        };
        let mut named: Vec<(String, String)> = langs
            .into_iter()
            .map(|(code, english)| {
                // En el idioma de la app y en el suyo; si no se conoce, el
                // nombre en inglés que da YouTube.
                let (name, native) = (ytdlp::language_name(&code), ytdlp::language_endonym(&code));
                let label = match (name != code, native != code) {
                    (true, true) if name != native => format!("{name} · {native}"),
                    (true, _) => name,
                    (false, true) => native,
                    (false, false) => english,
                };
                (label, code)
            })
            .collect();
        named.sort_by_key(|(label, _)| label.to_lowercase());
        let mut items = vec![format!("← {}", t!("Volver"))];
        items.extend(named.iter().map(|(l, _)| l.clone()));
        *self.sub_languages.borrow_mut() = named.into_iter().map(|(_, c)| c).collect();
        let app = self.app();
        app.set_subtitles(strings(items));
        app.set_subtitle_index(-1);
        self.reopen_subtitle_menu();
    }

    /// Vuelve a abrir el menú (se cierra al elegir) cuando ha cambiado de lista.
    fn reopen_subtitle_menu(&self) {
        let weak = self.app.clone();
        slint::Timer::single_shot(Duration::from_millis(30), move || {
            if let Some(app) = weak.upgrade() {
                app.invoke_open_subtitle_menu();
            }
        });
    }

    /// Elección en el menú de subtítulos del reproductor.
    fn subtitle_menu_selected(&self, index: usize) {
        let langs = self.sub_languages.borrow().clone();
        if !langs.is_empty() {
            self.show_subtitle_menu();
            match index
                .checked_sub(1)
                .and_then(|i| langs.get(i))
                .and_then(|lang| self.add_translation(lang))
            {
                Some(i) => {
                    self.show_subtitle_menu();
                    self.select_subtitle(i + 1, true);
                }
                None => self.reopen_subtitle_menu(),
            }
            return;
        }
        let n = self.sub_tracks.borrow().len();
        let extra = index.checked_sub(n + 1);
        let translate = self.can_translate();
        match extra {
            None => self.select_subtitle(index, true),
            Some(0) if translate => self.show_translation_menu(),
            Some(_) => {
                self.show_subtitle_menu();
                self.app().set_subtitle_style_open(true);
            }
        }
    }

    // --- Protección contra bloqueos ---------------------------------------------

    fn enable_antibot(&self) {
        let app = self.app();
        if app.get_antibot_busy() {
            return;
        }
        app.set_antibot_busy(true);
        background(
            || {
                potoken::install()
                    .and_then(|_| potoken::files().ok_or_else(|| "faltan archivos".to_string()))
            },
            |st, result| {
                let app = st.app();
                app.set_antibot_busy(false);
                match result {
                    Ok(files) => {
                        st.tools.borrow_mut().antibot = Some(files);
                        st.config.borrow_mut().antibot = true;
                        st.config.borrow().save();
                        app.set_antibot(true);
                        ytdlp::restart_worker();
                        st.toast(t!("Protección contra bloqueos activada."));
                    }
                    Err(e) => {
                        potoken::remove();
                        app.set_antibot(false);
                        st.toast(t!(
                            "No se pudo activar la protección contra bloqueos: {}",
                            e
                        ));
                    }
                }
            },
        );
    }

    fn disable_antibot(&self) {
        self.tools.borrow_mut().antibot = None;
        self.config.borrow_mut().antibot = false;
        self.config.borrow().save();
        ytdlp::restart_worker();
        potoken::remove();
    }

    // --- Apariencia de los subtítulos -----------------------------------------

    fn apply_subtitle_style(&self) {
        let s = self.config.borrow().subtitle_style.clone();
        let color = SUB_COLORS
            .iter()
            .position(|c| c.eq_ignore_ascii_case(&s.color))
            .unwrap_or(0);
        self.app().set_subtitle_style(SubtitleStyle {
            scale: s.scale,
            color: color as i32,
            outline: s.outline,
            background: s.background,
            opacity: s.background_opacity,
            position: s.position,
        });
        // Con fondo, una caja detrás de cada línea («sub-back-color»); sin
        // él, ese color es el de la sombra.
        let back = if s.background {
            (s.background_opacity.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            0x80
        };
        let props = [
            ("sub-scale", format!("{:.2}", s.scale.clamp(0.5, 2.0))),
            ("sub-color", SUB_COLORS[color].to_string()),
            (
                "sub-border-style",
                if s.background {
                    "background-box"
                } else {
                    "outline-and-shadow"
                }
                .to_string(),
            ),
            ("sub-back-color", format!("#{back:02X}000000")),
            (
                "sub-border-size",
                if s.outline { "3" } else { "0" }.to_string(),
            ),
            (
                "sub-shadow-offset",
                if s.outline && !s.background { "1" } else { "0" }.to_string(),
            ),
            ("sub-pos", s.position.clamp(10, 100).to_string()),
        ];
        for (k, v) in props {
            let _ = self.mpv.set_property_string(k, &v);
        }
    }

    fn subtitle_style_changed(&self) {
        let ui = self.app().get_subtitle_style();
        {
            let mut c = self.config.borrow_mut();
            let s = &mut c.subtitle_style;
            s.scale = ui.scale;
            s.color = SUB_COLORS
                .get(ui.color.max(0) as usize)
                .unwrap_or(&SUB_COLORS[0])
                .to_string();
            s.outline = ui.outline;
            s.background = ui.background;
            s.background_opacity = ui.opacity;
            s.position = ui.position;
        }
        self.apply_subtitle_style();
        self.config.borrow().save();
    }

    /// Elige subtítulos en el reproductor (0 = desactivados).
    fn select_subtitle(&self, index: usize, remember: bool) {
        let app = self.app();
        app.set_subtitle_index(index as i32);
        if index == 0 {
            *self.sub_selected.borrow_mut() = None;
            let _ = self.mpv.set_property_string("sid", "no");
            app.set_subtitle_short("CC".into());
            if remember {
                self.config.borrow_mut().subtitle_pref.clear();
            }
            return;
        }
        let Some(track) = self.sub_tracks.borrow().get(index - 1).cloned() else {
            return;
        };
        *self.sub_selected.borrow_mut() = Some(index - 1);
        app.set_subtitle_short(track.short.as_str().into());
        if remember {
            self.config.borrow_mut().subtitle_pref = if track.key.ends_with("-orig") {
                "orig".into()
            } else {
                ytdlp::lang_base(&track.key)
            };
        }
        let generation = self.info_generation.get();
        let t = track.clone();
        self.with_subtitle_file(&track, move |st, path| {
            if st.info_generation.get() == generation
                && *st.sub_selected.borrow() == Some(index - 1)
            {
                st.add_subtitle_to_player(&path, &t);
            }
        });
    }

    /// mpv olvida los subtítulos externos al recargar (p. ej. al cambiar de
    /// calidad): se vuelven a añadir.
    fn restore_subtitle(&self) {
        let Some(i) = *self.sub_selected.borrow() else {
            return;
        };
        let Some(track) = self.sub_tracks.borrow().get(i).cloned() else {
            return;
        };
        if let Some(path) = self.sub_files.borrow().get(&track.key).cloned() {
            self.add_subtitle_to_player(&path, &track);
        }
    }

    fn add_subtitle_to_player(&self, path: &std::path::Path, track: &SubTrack) {
        let lang = ytdlp::lang_base(&track.key);
        let path = path.to_string_lossy();
        // «cached»: si ya se añadió ese archivo, lo selecciona sin duplicarlo.
        if let Err(e) = self
            .mpv
            .command_async(&["sub-add", &path, "cached", &track.label, &lang])
        {
            self.toast(t!("No se pudieron cargar los subtítulos: {}", e));
        }
    }

    /// Descarga (una vez por vídeo) el archivo de subtítulos y llama a `f`.
    fn with_subtitle_file(
        &self,
        track: &SubTrack,
        f: impl FnOnce(&Rc<State>, PathBuf) + Send + 'static,
    ) {
        if let Some(path) = self.sub_files.borrow().get(&track.key).cloned() {
            with_state(|st| f(st, path));
            return;
        }
        let id = self
            .info
            .borrow()
            .as_ref()
            .map(|i| i.id.clone())
            .unwrap_or_else(|| "video".into());
        let generation = self.info_generation.get();
        let (track, key) = (track.clone(), track.key.clone());
        let translated = track.translated.then(|| track.url.clone());
        let original = self
            .sub_tracks
            .borrow()
            .iter()
            .find(|t| t.auto && !t.translated)
            .cloned()
            .filter(|_| track.translated);
        let dir = subs_cache_dir();
        let path = dir.join(format!(
            "{}.{}.{}",
            safe_component(&id),
            safe_component(&key),
            safe_component(track.file_ext())
        ));
        let dest = path.clone();
        let fuente = self.src();
        background(
            move || {
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let fetch = |t: &SubTrack, retries: u32| -> Result<Vec<u8>, String> {
                    let data = fuente
                        .subtitles(&t.url, retries)
                        .map_err(|f| crate::fail::texto(&f))?;
                    Ok(if t.ext == "json3" {
                        let json = String::from_utf8_lossy(&data);
                        ytdlp::auto_captions_srt(&json, &t.key)
                            .ok_or(t!("subtítulos vacíos o no válidos"))?
                            .into_bytes()
                    } else if t.auto && t.ext == "srt" {
                        // Los generados se solapan («subtítulos que van rodando»).
                        ytdlp::tidy_rolling_srt(&String::from_utf8_lossy(&data), &t.key)
                            .into_bytes()
                    } else {
                        data
                    })
                };
                let data =
                    match original.filter(|o| o.file_ext() == "srt" && track.file_ext() == "srt") {
                        // La traducción automática es lo que más limita YouTube (sin
                        // un token que sólo genera su web): si la niega, se traducen
                        // aquí los originales, que sí los da.
                        Some(original) => fetch(&track, 0).or_else(|e| {
                            let srt = fetch(&original, 2)?;
                            ytdlp::translate_srt(&String::from_utf8_lossy(&srt), |texts| {
                                fuente
                                    .translate(texts, &original.key, &track.key)
                                    .map_err(|f| crate::fail::texto(&f))
                            })
                            .map_err(|e2| {
                                dbg_log(&format!("traducción propia: {e2}"));
                                e
                            })
                            .map(String::into_bytes)
                        })?,
                        None => fetch(&track, 2)?,
                    };
                std::fs::write(&dest, data).map_err(|e| e.to_string())
            },
            move |st, result| match result {
                Ok(()) => {
                    if st.info_generation.get() == generation {
                        st.sub_files.borrow_mut().insert(key, path.clone());
                    }
                    f(st, path);
                }
                Err(e) => {
                    // Si la traducción falla de las dos maneras, los originales.
                    let tracks = st.sub_tracks.borrow().clone();
                    let original = tracks.iter().position(|t| t.auto && !t.translated);
                    // Sólo si es la que se está viendo (no al guardarla en el panel).
                    let watching = st
                        .sub_selected
                        .borrow()
                        .and_then(|i| tracks.get(i))
                        .is_some_and(|t| Some(&t.url) == translated.as_ref());
                    match original.filter(|_| {
                        watching && e.contains("429") && st.info_generation.get() == generation
                    }) {
                        Some(i) => {
                            st.toast(t!("YouTube no deja descargar ahora la traducción automática (error 429): se muestran los subtítulos generados en el idioma original."));
                            st.select_subtitle(i + 1, false);
                        }
                        None => st.toast(t!(
                            "No se pudieron descargar los subtítulos: {}",
                            ellipsize(&e, 140)
                        )),
                    }
                }
            },
        );
    }

    /// Guarda los subtítulos elegidos en el panel como archivo aparte.
    fn save_subtitles(self: &Rc<Self>) {
        let index = self.app().get_dl_subtitle_index();
        let Some(track) = self
            .sub_tracks
            .borrow()
            .get((index - 1).max(0) as usize)
            .cloned()
            .filter(|_| index > 0)
        else {
            return;
        };
        let Some(title) = self
            .info
            .borrow()
            .as_ref()
            .map(|i| i.title.clone().unwrap_or_else(|| i.id.clone()))
        else {
            return;
        };
        let dir = self.config.borrow().download_dir();
        // Sin el «[id]» de las descargas: yt-dlp usa ese mismo nombre para los
        // subtítulos que incrusta y lo borra al terminar.
        let name = format!(
            "{}.{}.{}",
            sanitize_file_name(&title),
            safe_component(&track.key),
            safe_component(track.file_ext())
        );
        let label = track.label.clone();
        self.with_subtitle_file(&track, move |st, path| {
            let dest = dir.join(&name);
            match std::fs::copy(&path, &dest) {
                Ok(bytes) => {
                    let entry = DownloadEntry {
                        path: Some(dest),
                        dir,
                        ..Default::default()
                    };
                    let id = st.push_download(&title, t!("Subtítulos · {}", label), false, entry);
                    st.update_download(id, |d| {
                        d.state = DL_DONE;
                        d.progress = 1.0;
                        d.indeterminate = false;
                        d.status = format!("{name} · {}", ytdlp::human_size(bytes as f64)).into();
                    });
                    st.toast(t!("Subtítulos guardados: {}", name));
                }
                Err(e) => st.toast(t!("No se pudieron guardar los subtítulos: {}", e)),
            }
        });
    }

    fn handle_mpv_events(&self) {
        let app = self.app();
        while let Some(ev) = self.mpv.next_event() {
            match ev {
                mpv::Event::StartFile => {
                    self.file_loading.set(true);
                    self.update_loading();
                }
                mpv::Event::FileLoaded => self.restore_subtitle(),
                mpv::Event::PlaybackRestart => {
                    self.app().set_video_ready(true);
                    self.app().set_poster(slint::Image::default());
                    self.wanted.set(None);
                    self.live_started.set(Some(Instant::now()));
                    if debug() {
                        dbg_log(&format!(
                            "códec={:?} hwdec={:?}",
                            self.mpv.get_string("video-codec"),
                            self.mpv.get_string("hwdec-current")
                        ));
                        let mpv = self.mpv.clone();
                        slint::Timer::single_shot(Duration::from_secs(6), move || {
                            dbg_log(&format!(
                                "búfer a los 6 s: {:?} s por delante, {:?} B/s",
                                mpv.get_double("demuxer-cache-duration").map(|d| d.round()),
                                mpv.get_double("cache-speed").map(|d| d.round())
                            ));
                        });
                    }
                    self.file_loading.set(false);
                    self.seeking.set(false);
                    self.update_loading();
                }
                // En directo mpv hace saltos internos al recargar la lista HLS:
                // no son búsquedas del usuario y no deben mostrar la rueda.
                mpv::Event::Seek if self.live.get() && self.live_dvr.borrow().is_none() => {}
                mpv::Event::Seek => {
                    self.seeking.set(true);
                    self.update_loading();
                }
                // Se ha parado para abrir otro (que ya puede estar cargando) o al cerrar.
                mpv::Event::EndFile {
                    reason: mpv::END_FILE_REASON_STOP | mpv::END_FILE_REASON_REDIRECT,
                    ..
                } => {}
                mpv::Event::EndFile { reason, error } => {
                    self.file_loading.set(false);
                    self.seeking.set(false);
                    self.update_loading();
                    if reason == mpv::END_FILE_REASON_EOF
                        && self.live_dvr.borrow().as_ref().is_some_and(|l| l.ended())
                    {
                        app.set_player_error(t!("El directo ha terminado.").into());
                    } else if reason == mpv::END_FILE_REASON_EOF
                        && self.live.get()
                        && app.get_has_media()
                    {
                        // Corte de un directo: se vuelve a abrir en el punto en vivo
                        // (con un límite para no entrar en bucle si ha terminado).
                        // Tras un rato reproduciendo bien, el contador vuelve a empezar.
                        let fresh = self
                            .live_started
                            .get()
                            .is_some_and(|t| t.elapsed() > Duration::from_secs(60));
                        let n = if fresh {
                            1
                        } else {
                            self.live_reconnects.get() + 1
                        };
                        self.live_reconnects.set(n);
                        let url = self.current_url.borrow().clone();
                        match url {
                            Some(url) if n <= 5 => self.start_playback(&url, None),
                            _ => app.set_player_error(t!("El directo se ha interrumpido").into()),
                        }
                    } else if reason == mpv::END_FILE_REASON_ERROR && app.get_has_media() {
                        self.recover_playback(error);
                    }
                }
                mpv::Event::Log {
                    prefix,
                    level,
                    text,
                } => {
                    // Al abrir un vídeo mpv prueba la decodificación por hardware
                    // (CUDA, VA-API, Vulkan…) y registra como error lo que no
                    // existe en el equipo, p. ej. «Cannot load libcuda.so.1».
                    // No impide reproducir, así que no debe tapar el error real.
                    let hwdec_probe = ["vd", "vaapi", "cuda", "nvdec", "vulkan", "drm"]
                        .contains(&prefix.as_str())
                        || ["AVHWDeviceContext", "libcuda", "hwdec", "hardware decod"]
                            .iter()
                            .any(|k| text.contains(k));
                    if (level == "error" || level == "fatal") && !hwdec_probe {
                        let t = ytdlp::clean_error(text.trim());
                        if !t.is_empty() && !t.starts_with("youtube-dl failed") {
                            *self.last_error.borrow_mut() = t;
                        }
                    }
                }
                mpv::Event::PropertyChange { id, value } => match (id, value) {
                    (P_PAUSE, mpv::PropValue::Flag(p)) => {
                        app.set_paused(p);
                        if p {
                            self.note_progress(true);
                        }
                    }
                    (P_EOF, mpv::PropValue::Flag(true)) if self.stream_broken.replace(false) => {
                        app.set_player_error(t!("Se ha cortado la conexión con YouTube.").into());
                    }
                    (P_TIME, mpv::PropValue::Double(t)) => match self.live_dvr.borrow().as_ref() {
                        // Posición en la línea temporal del directo, que va creciendo.
                        Some(live) => {
                            app.set_position((live.offset() + t) as f32);
                            app.set_duration(live.edge() as f32);
                        }
                        None => {
                            app.set_position(t as f32);
                            if self.progress_saved.get().elapsed() > Duration::from_secs(30) {
                                self.note_progress(true);
                            }
                        }
                    },
                    (P_DURATION, _) if self.live_dvr.borrow().is_some() => {}
                    (P_DURATION, mpv::PropValue::Double(d)) => app.set_duration(d as f32),
                    (P_DURATION, mpv::PropValue::None) => app.set_duration(0.0),
                    (P_VOLUME, mpv::PropValue::Double(v)) => {
                        app.set_volume(v as f32);
                        self.config.borrow_mut().volume = v;
                    }
                    (P_MUTE, mpv::PropValue::Flag(m)) => app.set_muted(m),
                    (P_TITLE, mpv::PropValue::Str(t)) => {
                        let url = self.current_url.borrow().clone().unwrap_or_default();
                        // Mientras carga, mpv usa la URL como título.
                        if t != url && !t.starts_with("watch?v=") {
                            app.set_media_title(t.into());
                        }
                    }
                    (P_CACHE_WAIT, mpv::PropValue::Flag(w)) => {
                        self.cache_wait.set(w);
                        self.update_loading();
                    }
                    (P_CACHE_TIME, mpv::PropValue::Double(c)) => {
                        let offset = self.live_dvr.borrow().as_ref().map_or(0.0, |l| l.offset());
                        app.set_cache_end((offset + c) as f32);
                    }
                    (P_CACHE_TIME, mpv::PropValue::None) => app.set_cache_end(-1.0),
                    (P_HEIGHT, mpv::PropValue::Double(h)) => {
                        // Los vídeos verticales se nombran por su ancho («1080p»).
                        let w = self.mpv.get_double("width").unwrap_or(h);
                        self.video_height.set(h.min(w) as i32);
                        self.refresh_auto_label();
                    }
                    (P_HEIGHT, mpv::PropValue::None) => {
                        self.video_height.set(0);
                        self.refresh_auto_label();
                    }
                    (P_SPEED, mpv::PropValue::Double(s)) => {
                        if let Some(i) = SPEEDS.iter().position(|(_, v)| (v - s).abs() < 0.01) {
                            app.set_speed_index(i as i32);
                        }
                    }
                    _ => {}
                },
                mpv::Event::Shutdown => break,
                _ => {}
            }
        }
    }

    /// mpv no ha podido abrir el vídeo: se prueba de otra manera o se
    /// explica por qué.
    fn recover_playback(&self, error: i32) {
        let app = self.app();
        let log = self.last_error.borrow().clone();
        let url = self.current_url.borrow().clone().unwrap_or_default();
        if self.local.borrow().is_some() && !net::offline() {
            dbg_log(&format!(
                "la copia descargada falla, se pasa a YouTube: {log}"
            ));
            self.local.borrow_mut().take();
            self.reopen_after_info(&url);
            return;
        }
        if self.direct.get() {
            // Los enlaces rechazados ya se cambian al leerlos (ver
            // `stream::Stream::renew`): si aun así falla, lo intenta mpv con
            // su yt-dlp. Salvo los directos recién terminados, que mpv no
            // sabe abrir: con enlaces nuevos suelen ir.
            let segmented = self
                .info
                .borrow()
                .as_ref()
                .is_some_and(|i| i.formats.iter().any(ytdlp::Format::segmented));
            if !segmented {
                dbg_log(&format!("flujos directos fallidos, se pasa a mpv: {log}"));
                self.direct_stage.set(Direct::Off);
                self.start_playback(&url, self.resume_position());
            } else if self.direct_stage.replace(Direct::Renewed) == Direct::Fresh {
                dbg_log("enlaces rechazados: se piden otros");
                ytdlp::forget_info(&url);
                self.reopen_after_info(&url);
            } else {
                app.set_player_error(
                    t!("No se pudo reproducir este directo recién terminado. Mientras YouTube lo procesa puede fallar: prueba de nuevo en un rato.").into(),
                );
            }
            return;
        }
        let next =
            self.tools
                .borrow()
                .next_mode(&url, self.play_mode.get(), &ytdlp::classify(&log));
        if let Some(mode) = next {
            dbg_log(&format!("se repite en modo {mode:?}: {log}"));
            self.play_mode.set(mode);
            self.start_playback(&url, self.resume_position());
            return;
        }
        let fail = ytdlp::classify(&log);
        let msg = if log.is_empty() {
            mpv::error_string(error)
        } else {
            fail::message(
                &fail,
                &fail::MsgCx {
                    signed_in: self.src().signed_in(),
                    via: ytdlp::challenge_vpn(),
                },
            )
        };
        app.set_player_offer_sign_in(matches!(fail, fail::Fail::Challenge));
        app.set_player_error(msg.into());
    }

    // --- Información y formatos --------------------------------------------

    fn fetch_info(&self, url: &str) {
        let generation = self.info_generation.get() + 1;
        self.info_generation.set(generation);
        *self.info.borrow_mut() = None;
        let app = self.app();
        app.set_info_state(1);
        app.set_info_title("".into());
        app.set_info_subtitle("".into());
        app.set_formats(model(vec![]));
        app.set_selected_format(-1);
        app.set_video_qualities(strings(Vec::<SharedString>::new()));
        if net::offline() {
            app.set_info_state(3);
            app.set_info_error(net::OFFLINE_MESSAGE.into());
            return;
        }

        let tools = self.tools_de_fuente();
        let url = url.to_string();
        let url_for_play = url.clone();
        background(
            move || ytdlp::fetch_info(&tools, &url),
            move |st, result| {
                if st.info_generation.get() != generation {
                    return; // respuesta de un vídeo anterior
                }
                let waiting = st.awaiting_info.replace(false);
                // Contexto para componer los mensajes (idioma vigente, quién
                // pregunta y por dónde sale la conexión si hay reto).
                match result {
                    Ok((info, mode)) => {
                        dbg_log("información lista");
                        st.info_mode.set(mode);
                        st.play_mode.set(mode);
                        // Un directo abierto desde un enlace (sin tarjeta que lo
                        // dijera), o uno que ya había terminado, se detecta
                        // aquí: si ya se estaba reproduciendo, se vuelve a abrir.
                        let live_changed = st.apply_info(info);
                        if live_changed && !st.live.get() && st.resume_at.get().is_none() {
                            st.resume_at
                                .set(ytdlp::youtube_id(&url_for_play).and_then(|id| {
                                    progress::resume(&crate::ids::ContentId {
                                        source: crate::ids::SourceId::ALL[0],
                                        id,
                                    })
                                }));
                        }
                        if waiting || live_changed {
                            st.start_playback(&url_for_play, st.resume_at.take());
                        }
                    }
                    Err(fail) => {
                        let app = st.app();
                        if matches!(fail, fail::Fail::Offline) {
                            net::went_offline();
                        }
                        let cx = fail::MsgCx {
                            signed_in: st.src().signed_in(),
                            via: ytdlp::challenge_vpn(),
                        };
                        let msg = fail::message(&fail, &cx);
                        app.set_info_state(3);
                        app.set_info_error(msg.clone().into());
                        if !waiting {
                            return;
                        }
                        if fail.is_final() {
                            // Con el yt-dlp de mpv tampoco iría.
                            st.file_loading.set(false);
                            st.update_loading();
                            app.set_player_offer_sign_in(matches!(fail, fail::Fail::Challenge));
                            app.set_player_error(msg.into());
                        } else {
                            // Que lo intente mpv con su yt-dlp (y muestre su error).
                            st.start_playback(&url_for_play, st.resume_at.take())
                        }
                    }
                }
            },
        );
    }

    /// Muestra la información del vídeo. Devuelve si ha resultado ser un
    /// directo que no se sabía, o no serlo ya.
    fn apply_info(&self, info: VideoInfo) -> bool {
        self.trim_soon();
        let app = self.app();
        let ffmpeg = self.tools.borrow().ffmpeg;
        let live = info.is_live == Some(true);
        let live_changed = self.live.replace(live) != live;

        let mut meta = Vec::new();
        let author = info.author();
        if !author.is_empty() {
            meta.push(author);
        }
        if info.is_live == Some(true) {
            meta.push(t!("En directo").into());
        } else if let Some(d) = info.duration {
            meta.push(ytdlp::format_time(d));
        }
        if let Some(v) = info.view_count {
            meta.push(format!("{} visualizaciones", group_thousands(v as u64)));
        }
        if let Some(d) = info.upload_date.as_deref().filter(|d| d.len() == 8) {
            meta.push(format!("{}/{}/{}", &d[6..8], &d[4..6], &d[0..4]));
        }
        self.set_storyboard(info.storyboard());
        let chapters = info.chapters.iter().flatten();
        app.set_chapters(model(
            chapters
                .map(|c| {
                    // yt-dlp rellena así el principio cuando no tiene título.
                    let title = c
                        .title
                        .as_deref()
                        .filter(|t| !t.starts_with("<Untitled"))
                        .unwrap_or("");
                    Chapter {
                        start: c.start_time as f32,
                        title: title.into(),
                    }
                })
                .collect(),
        ));
        app.set_info_title(info.title.clone().unwrap_or_else(|| info.id.clone()).into());
        app.set_info_subtitle(meta.join(" · ").into());

        // Calidades de vídeo descargables.
        let heights: Vec<(u32, u32)> = if ffmpeg {
            info.heights()
        } else {
            let mut v: Vec<(u32, u32)> = info
                .formats
                .iter()
                .filter(|f| f.has_video() && f.has_audio() && !f.is_storyboard())
                .filter_map(|f| f.resolution().map(|h| (h, f.fps.unwrap_or(0.0) as u32)))
                .collect();
            v.sort();
            v.dedup_by_key(|x| x.0);
            v.reverse();
            v
        };
        let mut labels: Vec<SharedString> = vec![t!("Mejor disponible").into()];
        let mut hs: Vec<Option<u32>> = vec![None];
        for (h, fps) in &heights {
            labels.push(ytdlp::quality_label(*h, *fps).into());
            hs.push(Some(*h));
        }
        let pref = self.ajustes().video_max_height.unwrap_or(0);
        let sel = if pref == 0 {
            0
        } else {
            hs.iter()
                .position(|h| h.is_some_and(|h| h <= pref))
                .unwrap_or(0)
        };
        app.set_video_qualities(strings(labels));
        app.set_video_quality(sel as i32);
        *self.quality_heights.borrow_mut() = hs;

        // Lista completa de formatos.
        let list = info.useful_formats();
        let rows: Vec<FormatRow> = list
            .iter()
            .map(|f| {
                let (title, detail) = f.describe();
                FormatRow {
                    id: f.format_id.clone().into(),
                    title: title.into(),
                    detail: detail.into(),
                    video_only: f.has_video() && !f.has_audio(),
                    audio_only: !f.has_video(),
                }
            })
            .collect();
        app.set_formats(model(rows));
        app.set_selected_format(-1);
        *self.format_list.borrow_mut() = list;

        if let Some(t) = &info.title {
            if app.get_media_title().is_empty() {
                app.set_media_title(t.into());
            }
        }
        self.set_playback_choices(Some(&info));
        if let Some(d) = info.duration.filter(|_| info.is_live != Some(true)) {
            self.set_history_duration(&info.id, &ytdlp::format_time(d));
        }
        *self.info.borrow_mut() = Some(info);
        let tracks = self
            .info
            .borrow()
            .as_ref()
            .map(|i| i.subtitle_tracks(self.src().ui_language()))
            .unwrap_or_default();
        self.set_subtitle_tracks(tracks);
        app.set_info_state(2);
        live_changed
    }

    fn setup_audio_choices(&self) {
        let ffmpeg = self.tools.borrow().ffmpeg;
        let choices: Vec<(&str, AudioFormat)> = if ffmpeg {
            ytdlp::AUDIO_FORMATS.to_vec()
        } else {
            vec![ytdlp::AUDIO_FORMATS[ytdlp::AUDIO_FORMATS.len() - 1]]
        };
        let app = self.app();
        app.set_audio_formats(strings(choices.iter().map(|c| i18n::tr(c.0))));
        app.set_audio_qualities(strings(
            ytdlp::AUDIO_QUALITIES.iter().map(|q| i18n::tr(q.0)),
        ));
        let idx = (self.config.borrow().audio_format as usize).min(choices.len() - 1);
        app.set_audio_format(idx as i32);
        app.set_audio_lossy(choices[idx].1.is_lossy());
        *self.audio_choices.borrow_mut() = choices.into_iter().map(|c| c.1).collect();
        app.set_containers(strings(ytdlp::CONTAINERS.iter().map(|c| c.0)));
    }

    // --- Descargas ----------------------------------------------------------

    fn download_url(&self) -> Option<String> {
        let info = self.info.borrow();
        let info = info.as_ref()?;
        info.webpage_url
            .clone()
            .or_else(|| self.current_url.borrow().clone())
    }

    /// Recuerda la carpeta de una descarga y guarda su miniatura, para que se
    /// encuentre y se vea bien sin conexión (ver `library`).
    fn remember_download(&self, path: &std::path::Path) {
        let known = path
            .parent()
            .is_some_and(|d| self.config.borrow().library_dirs().iter().any(|x| x == d));
        if let (false, Some(dir)) = (known, path.parent()) {
            self.config
                .borrow_mut()
                .library_dirs
                .push(dir.to_path_buf());
            self.config.borrow().save();
        }
        if let Some(id) = library::id_of(path) {
            library::save_thumbs(vec![crate::ids::ContentId::from(id)]);
        }
        on_ui(|st| st.library_changed());
    }

    /// Se ha perdido o ha vuelto la conexión (ver `net`).
    fn connection_changed(self: &Rc<Self>) {
        let offline = net::offline();
        let app = self.app();
        app.set_offline(offline);
        if offline {
            self.offline_home();
            return;
        }
        self.toast(t!("Conexión recuperada"));
        if self.src().signed_in() && app.get_account_name().is_empty() {
            self.refresh_account();
        }
        self.reload_after_offline();
    }

    fn start_download(self: &Rc<Self>, req: DownloadRequest) {
        if net::offline() {
            self.toast(t!("Sin conexión a Internet: no se puede descargar ahora"));
            return;
        }
        let Some(url) = self.download_url() else {
            self.toast(t!("No hay ningún vídeo cargado"));
            return;
        };
        let title = self
            .info
            .borrow()
            .as_ref()
            .and_then(|i| i.title.clone())
            .unwrap_or_else(|| url.clone());
        let dir = self.config.borrow().download_dir();
        let is_audio = matches!(req, DownloadRequest::Audio { .. })
            || matches!(&req, DownloadRequest::Format { format_id, .. }
                if self.format_list.borrow().iter().any(|f| &f.format_id == format_id && !f.has_video()));
        let merged = self.tools.borrow().ffmpeg
            && matches!(
                req,
                DownloadRequest::Video { .. }
                    | DownloadRequest::Format {
                        video_only: true,
                        ..
                    }
            );
        let summary = req.summary();
        // Mientras el servicio de subtítulos limite peticiones, los trabajos
        // nuevos van directos sin subtítulos (los pidió el usuario: se lo
        // avisamos de una vez).
        let sin_subs_inicio = req.wants_captions() && self.caption_cooldown_active();
        let entry = DownloadEntry {
            dir,
            merged,
            job: Some((req, url)),
            captions_dropped: sin_subs_inicio.then_some(ytdlp::CaptionFailure::RateLimited),
            ..Default::default()
        };
        let id = self.push_download(&title, summary, is_audio, entry);
        // Muestra la lista para que se vea el progreso y, si falla, el motivo.
        self.app().set_panel_tab(3);
        self.run_download(id, self.info_mode.get());
        if sin_subs_inicio {
            self.toast(t!(
                "El servicio de subtítulos está limitando peticiones: se descargará sin ellos."
            ));
        }
        self.toast(t!("Descargando «{}»", ellipsize(&title, 48)));
    }

    /// Añade una fila (en espera) a la lista de descargas.
    fn push_download(
        &self,
        title: &str,
        summary: String,
        is_audio: bool,
        entry: DownloadEntry,
    ) -> i32 {
        let id = self.next_download.get();
        self.next_download.set(id + 1);
        let row = DownloadItem {
            id,
            title: title.into(),
            summary: summary.into(),
            progress: 0.0,
            status: t!("Preparando…").into(),
            state: DL_QUEUED,
            indeterminate: true,
            is_audio,
        };
        self.downloads.insert(0, row);
        self.entries.borrow_mut().insert(id, entry);
        id
    }

    fn run_download(&self, id: i32, mode: Mode) {
        // Renovar el permiso de la cuenta es una petición a Google: en segundo
        // plano. yt-dlp se lanza después desde el hilo de la interfaz porque
        // termina con el hilo que lo lanza (PR_SET_PDEATHSIG).
        if mode == Mode::Account {
            let tools = self.tools_de_fuente();
            background(
                move || tools.session_bearer(mode),
                move |st, bearer| st.launch_download(id, mode, bearer),
            );
        } else {
            self.launch_download(id, mode, None);
        }
    }

    fn launch_download(&self, id: i32, mode: Mode, bearer: Option<String>) {
        // La fila pudo cancelarse durante la ventana diferida (modo Account):
        // en ese caso no se lanza nada.
        if self
            .downloads
            .iter()
            .any(|d| d.id == id && d.state == DL_CANCELLED)
        {
            return;
        }
        let sin_subs = self
            .entries
            .borrow()
            .get(&id)
            .is_some_and(|e| e.captions_dropped.is_some());
        let Some(((req, url), dir)) = self
            .entries
            .borrow()
            .get(&id)
            .and_then(|e| Some((e.job.clone()?, e.dir.clone())))
        else {
            return;
        };
        // Degradación: los reintentos van SIN subtítulos (la petición original
        // se conserva para un reintento posterior con ellos). Todo arranque y
        // todo reintento pasan por aquí: único punto con la sustitución.
        let req = req.effective_request(sin_subs);
        // Limita las actualizaciones de progreso a ~8 por segundo.
        let last = Mutex::new(None::<Instant>);
        let result = ytdlp::spawn_download(
            &self.tools_de_fuente(),
            mode,
            bearer,
            &req,
            &url,
            &dir,
            move |ev| {
                if matches!(ev, DlEvent::Progress { .. }) {
                    let mut last = last.lock().unwrap();
                    if last.is_some_and(|t| t.elapsed() < Duration::from_millis(120)) {
                        return;
                    }
                    *last = Some(Instant::now());
                }
                on_ui(move |st| st.on_download_event(id, ev));
            },
        );
        let process = result
            .map_err(|e| {
                self.update_download(id, |d| {
                    d.state = DL_ERROR;
                    d.status = e.into();
                })
            })
            .ok();
        if let Some(e) = self.entries.borrow_mut().get_mut(&id) {
            e.process = process;
            e.mode = mode;
        }
        self.refresh_active();
    }

    /// Repite de otro modo (ver `ytdlp::Mode`) una descarga que ha fallado.
    fn retry_download(&self, id: i32, fail: &fail::Fail) -> bool {
        // Un fracaso por subtítulos no cambia de modo: se degrada a
        // «sin subtítulos» EN EL MISMO modo, una sola vez por ejecución.
        let decision = self.entries.borrow_mut().get_mut(&id).and_then(|e| {
            let (req, url) = e.job.as_ref()?;
            if let fail::Fail::Captions(kind) = fail {
                if *kind == ytdlp::CaptionFailure::RateLimited {
                    self.caption_cooldown
                        .set(Some(Instant::now() + CAPTION_COOLDOWN));
                }
                if e.captions_dropped.is_some() || !req.wants_captions() {
                    return None;
                }
                e.captions_dropped = Some(*kind);
                Some((e.mode, Some(*kind)))
            } else {
                let next = self.tools.borrow().next_mode(url, e.mode, fail)?;
                e.mode = next;
                Some((next, None))
            }
        });
        let Some((mode, caption_kind)) = decision else {
            return false;
        };
        self.update_download(id, |d| {
            d.state = DL_QUEUED;
            d.indeterminate = true;
            d.status = match caption_kind {
                Some(ytdlp::CaptionFailure::RateLimited) => {
                    t!("Subtítulos limitados por el servicio; descargando sin ellos…").into()
                }
                Some(ytdlp::CaptionFailure::Other) => {
                    t!("Subtítulos no disponibles; descargando sin ellos…").into()
                }
                None if mode == Mode::Account => t!("Reintentando con tu cuenta…").into(),
                None => t!("Reintentando con otro método…").into(),
            };
        });
        self.run_download(id, mode);
        true
    }

    /// Arrancan sin subtítulos mientras el servicio de subtítulos limite
    /// peticiones (marcado en el último 429 de subtítulos visto).
    fn caption_cooldown_active(&self) -> bool {
        self.caption_cooldown
            .get()
            .is_some_and(|t| Instant::now() < t)
    }

    fn update_download(&self, id: i32, f: impl FnOnce(&mut DownloadItem)) {
        for i in 0..self.downloads.row_count() {
            if let Some(mut d) = self.downloads.row_data(i) {
                if d.id == id {
                    f(&mut d);
                    self.downloads.set_row_data(i, d);
                    return;
                }
            }
        }
    }

    fn refresh_active(&self) {
        let n = self
            .downloads
            .iter()
            .filter(|d| d.state <= DL_PROCESSING)
            .count();
        self.app().set_active_downloads(n as i32);
    }

    fn on_download_event(&self, id: i32, ev: DlEvent) {
        let merged = self.entries.borrow().get(&id).is_some_and(|e| e.merged);
        if matches!(
            ev,
            DlEvent::Finished(_) | DlEvent::Failed(_) | DlEvent::Cancelled
        ) {
            if let Some(e) = self.entries.borrow_mut().get_mut(&id) {
                e.process = None;
            }
        }
        match ev {
            DlEvent::Progress {
                kind,
                downloaded,
                total,
                speed,
                eta,
            } => {
                self.update_download(id, |d| {
                    if d.state > DL_PROCESSING {
                        return;
                    }
                    d.state = DL_RUNNING;
                    let part = match (merged, kind) {
                        (true, StreamKind::Video) => t!("Vídeo: "),
                        (true, StreamKind::Audio) => "Audio: ",
                        _ => "",
                    };
                    let mut s = String::from(part);
                    match total.filter(|t| *t > 0) {
                        Some(t) => {
                            let p = (downloaded as f64 / t as f64).clamp(0.0, 1.0);
                            d.progress = p as f32;
                            d.indeterminate = false;
                            s.push_str(&t!(
                                "{} % · {} de {}",
                                (p * 100.0).round(),
                                ytdlp::human_size(downloaded as f64),
                                ytdlp::human_size(t as f64)
                            ));
                        }
                        None => {
                            d.indeterminate = true;
                            s.push_str(&ytdlp::human_size(downloaded as f64));
                        }
                    }
                    if let Some(sp) = speed.filter(|s| *s > 0.0) {
                        s.push_str(&format!(" · {}/s", ytdlp::human_size(sp)));
                    }
                    if let Some(e) = eta.filter(|e| *e > 0.0) {
                        s.push_str(&format!(" · quedan {}", ytdlp::format_time(e)));
                    }
                    d.status = s.into();
                });
            }
            DlEvent::PostProcess(pp) => {
                let text = match pp.as_str() {
                    "Merger" => t!("Uniendo vídeo y audio…"),
                    "ExtractAudio" => t!("Extrayendo y convirtiendo el audio…"),
                    "EmbedThumbnail" => t!("Añadiendo la miniatura…"),
                    "Metadata" | "FFmpegMetadata" => t!("Escribiendo metadatos…"),
                    "EmbedSubtitle" => t!("Incrustando subtítulos…"),
                    "VideoRemuxer" | "VideoConvertor" => t!("Convirtiendo el vídeo…"),
                    "MoveFiles" => t!("Finalizando…"),
                    p if p.starts_with("Fixup") => t!("Corrigiendo el contenedor…"),
                    _ => t!("Procesando…"),
                };
                self.update_download(id, |d| {
                    if d.state <= DL_PROCESSING {
                        d.state = DL_PROCESSING;
                        d.indeterminate = true;
                        d.status = text.into();
                    }
                });
            }
            DlEvent::Finished(path) => {
                let size = path
                    .as_ref()
                    .and_then(|p| p.metadata().ok())
                    .map(|m| ytdlp::human_size(m.len() as f64));
                let name = path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| t!("Descarga completada").into());
                if let Some(p) = &path {
                    self.remember_download(p);
                }
                if let Some(e) = self.entries.borrow_mut().get_mut(&id) {
                    e.path = path;
                }
                let mut title = String::new();
                let sin_subs = self
                    .entries
                    .borrow()
                    .get(&id)
                    .is_some_and(|e| e.captions_dropped.is_some());
                self.update_download(id, |d| {
                    d.state = DL_DONE;
                    d.progress = 1.0;
                    d.indeterminate = false;
                    d.status = match size {
                        Some(s) => format!("{name} · {s}"),
                        None => name.clone(),
                    }
                    .into();
                    if sin_subs {
                        d.status = format!("{} · {}", d.status, t!("sin subtítulos")).into();
                    }
                    title = d.title.to_string();
                });
                self.toast(t!("Descarga completada: «{}»", ellipsize(&title, 48)));
            }
            DlEvent::Failed(fail) => {
                if self.retry_download(id, &fail) {
                    return;
                }
                if matches!(fail, fail::Fail::Offline) {
                    net::went_offline();
                }
                let msg = fail::message(
                    &fail,
                    &fail::MsgCx {
                        signed_in: self.src().signed_in(),
                        via: ytdlp::challenge_vpn(),
                    },
                );
                self.update_download(id, |d| {
                    d.state = DL_ERROR;
                    d.indeterminate = false;
                    d.status = msg.as_str().into();
                });
                self.toast(t!("La descarga ha fallado: {}", ellipsize(&msg, 80)));
            }
            DlEvent::Cancelled => {
                self.update_download(id, |d| {
                    d.state = DL_CANCELLED;
                    d.indeterminate = false;
                    d.status = t!("Cancelada").into();
                });
            }
        }
        self.refresh_active();
    }

    // --- Herramientas -------------------------------------------------------

    fn apply_tools(&self) {
        let tools = self.tools_de_fuente();
        let app = self.app();
        app.set_ytdlp_ok(tools.ytdlp.is_some());
        app.set_ytdlp_outdated(tools.ytdlp_outdated.clone().unwrap_or_default().into());
        app.set_ytdlp_version(tools.ytdlp_version.clone().unwrap_or_default().into());
        app.set_has_ffmpeg(tools.ffmpeg);
        let path = tools
            .ytdlp
            .clone()
            .unwrap_or_else(|| ytdlp::app_bin_dir().join("yt-dlp"));
        let _ = self.mpv.set_property_string(
            "script-opts",
            &format!("ytdl_hook-ytdl_path={}", path.display()),
        );
        self.config.borrow_mut().ytdlp_cache = tools.version_cache();
        self.setup_audio_choices();
    }

    /// Ejecuta `work` (instalar o actualizar yt-dlp) en segundo plano, vuelve a
    /// buscar las herramientas y llama a `done` con el resultado.
    fn change_ytdlp<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
        done: impl FnOnce(&Rc<State>, Result<T, String>) + Send + 'static,
    ) {
        let app = self.app();
        if app.get_ytdlp_busy() {
            return;
        }
        app.set_ytdlp_busy(true);
        // Las mismas conexiones a la sesión por código (el composition root
        // las conoce; este método corre fuera del hilo de la interfaz).
        let hooks = ytdlp::ToolHooks {
            code_session: |id| crate::source::reg::get(id).code_session(),
            code_bearer: |id| crate::source::reg::get(id).code_bearer(),
        };
        background(
            move || (work(), ytdlp::detect_tools(&None, hooks)),
            move |st, (result, tools)| {
                st.app().set_ytdlp_busy(false);
                // La sesión no es parte de lo que se busca: se conserva.
                let (cookies, antibot) = {
                    let mut t = st.tools.borrow_mut();
                    (t.cookies.take(), t.antibot.take())
                };
                *st.tools.borrow_mut() = Tools {
                    cookies,
                    antibot,
                    ..tools
                };
                st.apply_tools();
                if result.is_ok() {
                    st.config.borrow_mut().ytdlp_checked = util::now_unix();
                }
                done(st, result);
            },
        );
    }

    /// Sin un yt-dlp actual la app no sirve para YouTube, así que se descarga
    /// solo (sin permisos de administrador) si falta y se actualiza una vez al
    /// día: YouTube cambia a menudo y las versiones antiguas dejan de funcionar.
    fn ensure_tools(&self) {
        // Lo descargaban versiones anteriores de la app (unos 100 MB) y ya no hace falta.
        let _ = std::fs::remove_file(ytdlp::app_bin_dir().join("deno"));
        const DAY: i64 = 24 * 60 * 60;
        let Some(bin) = self.tools.borrow().ytdlp.clone() else {
            self.install_ytdlp();
            return;
        };
        // Sólo el que descarga la app puede actualizarse a sí mismo.
        if !bin.starts_with(ytdlp::app_bin_dir())
            || util::now_unix() - self.config.borrow().ytdlp_checked < DAY
        {
            return;
        }
        self.change_ytdlp(
            move || ytdlp::update_ytdlp(&bin),
            |st, result| match result {
                Ok(msg) if msg.contains("Updated") => {
                    let version = st.app().get_ytdlp_version();
                    st.toast(format!("yt-dlp actualizado ({version})"));
                }
                Ok(_) => {}
                Err(e) => eprintln!("yt-mpv: no se pudo comprobar si hay un yt-dlp nuevo: {e}"),
            },
        );
    }

    fn install_ytdlp(&self) {
        self.toast(t!("Descargando yt-dlp…"));
        self.change_ytdlp(ytdlp::install_ytdlp, |st, result| {
            if let Err(e) = result {
                st.toast(t!("No se pudo instalar yt-dlp: {}", e));
                return;
            }
            st.toast(t!("yt-dlp instalado correctamente"));
            if let Some(Route::Watch(url)) = st.current_route() {
                if !st.app().get_has_media() {
                    let st = st.clone();
                    slint::Timer::single_shot(Duration::ZERO, move || st.play_url(&url));
                }
            }
        });
    }

    fn update_ytdlp(&self) {
        let Some(bin) = self.tools.borrow().ytdlp.clone() else {
            self.install_ytdlp();
            return;
        };
        self.toast(t!("Buscando actualizaciones de yt-dlp…"));
        self.change_ytdlp(
            move || ytdlp::update_ytdlp(&bin),
            |st, result| match result {
                Ok(msg) => st.toast(msg),
                Err(e) => st.toast(t!("No se pudo actualizar: {}", e)),
            },
        );
    }

    // --- Versiones nuevas -------------------------------------------------------

    fn updates_ready(&self, updater: Sender<Renew>, hub: Arc<dyn Hub>) {
        *self.updater.borrow_mut() = Some((updater, hub));
        self.show_update(Update::None, UPDATE_CHECK, "");
    }

    fn show_update(&self, now: Update, text: &'static str, version: &str) {
        self.update.set(now);
        *self.update_text.borrow_mut() = (text, version.into());
        self.app()
            .set_update_pending(matches!(now, Update::New | Update::Ready));
        self.write_update();
    }

    /// Escribe la opción del menú en el idioma de ahora.
    fn write_update(&self) {
        let (text, version) = &*self.update_text.borrow();
        let text = i18n::fill(i18n::tr(text), &[version]);
        self.app().set_update_text(text.into());
    }

    /// La opción del menú: mira si la hay, la instala o vuelve a abrir con ella.
    fn renew(&self) {
        let ask = match self.update.get() {
            Update::Busy => return,
            Update::None => Renew::Check,
            Update::New => Renew::Install,
            Update::Ready => {
                self.restart.set(true);
                self.stop_all();
                let _ = slint::quit_event_loop();
                return;
            }
        };
        if let Some((updater, _)) = &*self.updater.borrow() {
            let _ = updater.send(ask);
        }
    }

    fn updated(&self, t: Renewed) {
        match t {
            Renewed::Checking => {
                self.show_update(Update::Busy, i18n::n("Buscando actualizaciones…"), "");
                self.toast(t!("Buscando actualizaciones…"));
            }
            Renewed::New { version, asked } => {
                self.show_update(Update::New, i18n::n("Actualizar a la versión {}"), &version);
                if asked {
                    self.toast(t!(
                        "Hay una versión nueva, la {}. Se instala desde el menú.",
                        version
                    ));
                } else if let Some((_, hub)) = &*self.updater.borrow() {
                    let install = || {
                        on_ui(|st| {
                            if st.update.get() == Update::New {
                                st.renew();
                            }
                        });
                    };
                    hub.announce(&version, Box::new(install));
                }
            }
            Renewed::Current => {
                self.show_update(Update::None, UPDATE_CHECK, "");
                self.toast(t!("Tienes la última versión."));
            }
            Renewed::Installing(version) => {
                self.show_update(Update::Busy, i18n::n("Instalando la versión {}…"), &version);
                self.toast(t!("Descargando la versión {}…", version));
            }
            Renewed::Ready(version) => {
                self.show_update(
                    Update::Ready,
                    i18n::n("Reiniciar con la versión {}"),
                    &version,
                );
                self.toast(t!(
                    "Versión {} instalada. Se usará al volver a abrir; en el menú puedes reiniciar ya.",
                    version
                ));
            }
            Renewed::Failed(e) => {
                self.show_update(Update::None, UPDATE_CHECK, "");
                self.toast(e);
            }
        }
    }

    /// Antes de cerrar: guarda por dónde iba el vídeo y para lo que esté en marcha.
    fn stop_all(&self) {
        self.note_progress(true);
        let _ = self.mpv.command(&["stop"]);
        for e in self.entries.borrow().values() {
            if let Some(p) = &e.process {
                p.cancel();
            }
        }
    }

    // --- Rendimiento ------------------------------------------------------------

    /// Modo ligero: elegido en el menú o, en automático, porque no hay
    /// aceleración gráfica o el equipo ha ido perdiendo fotogramas.
    /// Lo que la fuente fija, ya resuelto contra los ajustes generales.
    fn ajustes(&self) -> crate::config::SourceCfg {
        self.config.borrow().resueltos(self.source.get())
    }

    /// ¿Se protege esta fuente contra los bloqueos? Hace falta además tener
    /// las herramientas descargadas.
    fn antibot(&self) -> bool {
        self.ajustes().antibot.unwrap_or(true) && self.tools.borrow().antibot.is_some()
    }

    /// Las herramientas tal y como las ve esta fuente: sin el antibloqueo si
    /// la fuente lo tiene apagado.
    fn tools_de_fuente(&self) -> ytdlp::Tools {
        let t = self.tools.borrow().clone();
        if self.antibot() {
            t
        } else {
            ytdlp::Tools { antibot: None, ..t }
        }
    }

    fn light(&self) -> bool {
        let c = self.config.borrow();
        match self.ajustes().performance.unwrap_or(0) {
            1 => false,
            2 => true,
            _ => {
                c.slow_since + SLOW_TTL > util::now_unix() as u64
                    || video::SOFTWARE_GL.load(std::sync::atomic::Ordering::Relaxed)
            }
        }
    }

    /// ¿Cuesta redibujar la ventana? Sin aceleración gráfica (o en el modo
    /// ligero elegido a mano), sí. Que el equipo pierda fotogramas del vídeo
    /// no cuenta: las vistas previas son imágenes pequeñas.
    fn costly_redraw(&self) -> bool {
        match self.ajustes().performance.unwrap_or(0) {
            1 => false,
            2 => true,
            _ => video::SOFTWARE_GL.load(std::sync::atomic::Ordering::Relaxed),
        }
    }

    /// Aplica el modo (dibujo de mpv y aviso del menú) y, si cambia lo que se
    /// elegiría, vuelve a abrir el vídeo en el mismo punto.
    fn apply_performance(&self, reload: bool) {
        let light = self.light();
        let values: Vec<(&str, String)> = if light {
            LIGHT_OPTIONS
                .iter()
                .map(|(k, v)| (*k, v.to_string()))
                .collect()
        } else {
            self.render_defaults.borrow().clone()
        };
        for (k, v) in values {
            let _ = self.mpv.set_property_string(k, &v);
        }
        let app = self.app();
        app.set_light_active(light);
        app.set_performance(self.ajustes().performance.unwrap_or(0));
        let url = self.current_url.borrow().clone();
        if let Some(url) =
            url.filter(|_| reload && app.get_has_media() && !self.awaiting_info.get())
        {
            self.start_playback(&url, self.resume_position());
        }
    }

    /// Cambia el idioma: Slint traduce al momento lo suyo; aquí se rehacen
    /// los textos que vienen de Rust y se piden de nuevo las páginas (YouTube
    /// responde en el idioma de la interfaz).
    fn set_language(self: &Rc<Self>, index: i32) {
        let Some(&(code, _)) = i18n::LANGUAGES.get(index as usize) else {
            return;
        };
        i18n::set(code);
        self.config.borrow_mut().language = code.into();
        self.config.borrow().save();
        self.subs_cache.take();
        self.setup_audio_choices();
        self.write_update();
        let app = self.app();
        let qualities = app.get_video_qualities();
        if qualities.row_count() > 0 {
            qualities.set_row_data(0, t!("Mejor disponible").into());
        }
        if self.info.borrow().is_some() {
            self.show_subtitle_menu();
        }
        self.reset_pages();
    }

    fn set_performance(&self, mode: i32) {
        if self.config.borrow().performance == mode {
            return;
        }
        let was = self.light();
        {
            let mut c = self.config.borrow_mut();
            c.performance = mode;
            // Elegir «Automático» vuelve a medir desde cero.
            if mode == 0 {
                c.slow_since = 0;
            }
        }
        self.config.borrow().save();
        self.apply_performance(was != self.light());
        // Lo heredado se lee de aquí: al cambiarlo hay que repintar el estado.
        self.refrescar_fuente();
    }

    /// Devuelve al sistema, pasado un momento, la memoria que ha quedado libre
    /// tras cerrar un vídeo o cargar una página: glibc se la guarda (~90 MB del
    /// búfer de un vídeo).
    fn trim_soon(&self) {
        self.trim_timer
            .start(slint::TimerMode::SingleShot, Duration::from_secs(4), || {
                // SAFETY: `malloc_trim` se puede llamar desde cualquier hilo.
                // Es de glibc: en macOS el sistema ya devuelve la memoria solo.
                #[cfg(target_os = "linux")]
                std::thread::spawn(|| unsafe { libc::malloc_trim(0) });
            });
    }

    /// En automático: si el vídeo pierde muchos fotogramas un rato seguido
    /// (el equipo no da abasto para decodificarlo o dibujarlo), pasa al modo
    /// ligero y lo recuerda.
    fn check_frame_drops(&self) {
        let app = self.app();
        let watching = app.get_has_media()
            && !app.get_paused()
            && app.get_video_ready()
            && !self.awaiting_info.get();
        if self.config.borrow().performance != 0
            || self.light()
            || !watching
            || self.video_height.get() == 0
        {
            self.drops.set(None);
            return;
        }
        let drops = self.mpv.get_double("frame-drop-count").unwrap_or(0.0)
            + self
                .mpv
                .get_double("decoder-frame-drop-count")
                .unwrap_or(0.0);
        let pos = self.mpv.get_double("time-pos").unwrap_or(0.0);
        let fps = self
            .mpv
            .get_double("container-fps")
            .filter(|f| *f > 1.0)
            .unwrap_or(30.0);
        let speed = self.mpv.get_double("speed").unwrap_or(1.0);
        let mut strikes = 0;
        if let Some((d0, p0, s0)) = self.drops.get() {
            let played = pos - p0;
            // Sin saltos entre medidas (5 s de reloj).
            if (played - DROP_CHECK.as_secs_f64() * speed).abs() < 2.0 {
                let ratio = (drops - d0) / (played * fps).max(1.0);
                strikes = if ratio > 0.08 { s0 + 1 } else { 0 };
                dbg_log(&format!(
                    "fotogramas perdidos: {:.0} % (aviso {strikes})",
                    ratio * 100.0
                ));
            }
        }
        if strikes >= 2 {
            self.drops.set(None);
            self.config.borrow_mut().slow_since = util::now_unix() as u64;
            self.config.borrow().save();
            self.toast(t!("El equipo no da abasto: se usa el modo ligero (H.264 hasta 720p). Puedes cambiarlo en el menú."));
            self.apply_performance(true);
            return;
        }
        self.drops.set(Some((drops, pos, strikes)));
    }

    // --- Cuenta de Google ------------------------------------------------------

    fn open_account_dialog(self: &Rc<Self>) {
        let browsers = account::browsers();
        let app = self.app();
        app.set_browsers(strings(browsers.iter().map(|b| b.label.as_str())));
        *self.browsers.borrow_mut() = browsers;
        app.set_account_error("".into());
        app.set_account_open(true);
        self.request_code();
    }

    /// Inicio con código: lo pide a Google y espera (en otro hilo) a que el
    /// usuario lo confirme en google.com/device.
    fn request_code(self: &Rc<Self>) {
        self.cancel_code();
        let cancel = Arc::new(AtomicBool::new(false));
        *self.code_wait.borrow_mut() = Some(cancel.clone());
        let app = self.app();
        app.set_account_code("".into());
        app.set_account_code_error("".into());
        std::thread::spawn(move || {
            let code = match account::request_code() {
                Ok(c) => c,
                Err(e) => return on_ui(move |st| st.app().set_account_code_error(e.into())),
            };
            let (shown, url) = (code.user_code.clone(), code.url.clone());
            on_ui(move |st| {
                st.app().set_account_code(shown.into());
                st.app().set_account_code_url(url.into());
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(code.expires_in);
            let mut interval = code.interval;
            while std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_secs(interval));
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                match account::poll(&code) {
                    account::Poll::Waiting(slow) => interval += if slow { 5 } else { 0 },
                    account::Poll::Done(token) => {
                        let saved = token.save();
                        return on_ui(move |st| match saved {
                            Ok(()) => st.finish_sign_in(
                                account::Auth::Code(token),
                                t!("Sesión iniciada con tu cuenta de Google").into(),
                            ),
                            Err(e) => st.app().set_account_code_error(e.into()),
                        });
                    }
                    account::Poll::Failed(e) => {
                        return on_ui(move |st| st.app().set_account_code_error(e.into()))
                    }
                }
            }
            on_ui(|st| {
                st.app()
                    .set_account_code_error(t!("El código ha caducado: pide otro.").into())
            });
        });
    }

    fn cancel_code(&self) {
        if let Some(c) = self.code_wait.borrow_mut().take() {
            c.store(true, Ordering::Relaxed);
        }
    }

    fn finish_sign_in(self: &Rc<Self>, auth: account::Auth, message: String) {
        self.cancel_code();
        account::keep_only(&auth);
        sidebar::forget_saved();
        if let account::Auth::Code(_) = auth {
            self.config.borrow_mut().account_browser = None;
            self.config.borrow().save();
        }
        self.app().set_account_open(false);
        self.set_session(Some(auth));
        self.refresh_account();
        self.toast(message);
        let url = self.current_url.borrow().clone();
        if let Some(url) = url.filter(|_| !self.app().get_player_error().is_empty()) {
            self.play_url(&url);
        }
    }

    fn set_session(self: &Rc<Self>, session: Option<account::Auth>) {
        let signed_in = session.is_some();
        // yt-dlp sólo sabe usar las cookies (vídeos con restricción de edad).
        let cookies = matches!(session, Some(account::Auth::Cookies(_)));
        self.src().set_session(session);
        self.tools.borrow_mut().cookies = cookies.then(account::cookies_path);
        let app = self.app();
        app.set_signed_in(signed_in);
        if !signed_in {
            app.set_account_name("".into());
            app.set_account_avatar(slint::Image::default());
        }
        *self.subs_cache.borrow_mut() = None;
        self.side_session_changed();
        self.reset_pages();
    }

    /// Nombre y foto de la cuenta; si YouTube ya no acepta la sesión, se cierra.
    fn refresh_account(self: &Rc<Self>) {
        let s = self.src();
        background(
            move || s.account().map_err(|f| crate::fail::texto(&f)),
            |st, result| match result {
                Ok(Some((name, avatar))) => {
                    st.app().set_account_name(name.into());
                    thumbs::request(
                        &avatar,
                        || true,
                        |px| on_ui(move |st| st.app().set_account_avatar(px.into_image())),
                    );
                }
                Ok(None) => {
                    st.toast(t!(
                        "YouTube ya no acepta la sesión: vuelve a iniciarla desde el menú"
                    ));
                    st.sign_out();
                }
                // Sin conexión: se mantiene.
                Err(e) => eprintln!("yt-mpv: no se pudo comprobar la cuenta: {e}"),
            },
        );
    }

    fn sign_in(self: &Rc<Self>, index: i32) {
        let Some(browser) = self.browsers.borrow().get(index.max(0) as usize).cloned() else {
            return;
        };
        let Some(ytdlp) = self.tools.borrow().ytdlp.clone() else {
            self.app().set_account_error(
                t!("Primero hay que instalar yt-dlp (panel de descargas).").into(),
            );
            return;
        };
        let app = self.app();
        app.set_account_busy(true);
        app.set_account_error("".into());
        background(
            move || account::import(&ytdlp, &browser).map(|s| (s, browser)),
            |st, result| {
                let app = st.app();
                app.set_account_busy(false);
                match result {
                    Ok((session, browser)) => {
                        st.config.borrow_mut().account_browser =
                            Some((browser.id.clone(), browser.dir.clone()));
                        st.config.borrow().save();
                        st.finish_sign_in(
                            account::Auth::Cookies(session),
                            t!("Sesión iniciada con tu cuenta de {}", browser.label),
                        );
                    }
                    Err(e) => app.set_account_error(e.into()),
                }
            },
        );
    }

    fn sign_out(self: &Rc<Self>) {
        // Antes de borrar los archivos: una renovación en marcha los volvería a crear.
        self.src().set_session(None);
        account::sign_out();
        self.config.borrow_mut().account_browser = None;
        self.config.borrow().save();
        self.set_session(None);
    }

    /// Al arrancar: la sesión guardada y, en segundo plano, una copia nueva
    /// del navegador (YouTube renueva las cookies y la copia se queda vieja).
    fn restore_session(self: &Rc<Self>) {
        let Some(auth) = account::Auth::load() else {
            return;
        };
        let browser = matches!(auth, account::Auth::Cookies(_));
        self.set_session(Some(auth));
        if !browser {
            self.refresh_account();
            return;
        }
        let saved = self.config.borrow().account_browser.clone();
        let ytdlp = self.tools.borrow().ytdlp.clone();
        let (Some((id, dir)), Some(ytdlp)) = (saved, ytdlp) else {
            self.refresh_account();
            return;
        };
        background(
            move || account::import(&ytdlp, &account::Browser::saved(&id, &dir)),
            |st, result| {
                if let Ok(session) = result {
                    st.src().set_session(Some(account::Auth::Cookies(session)));
                }
                st.refresh_account();
            },
        );
    }

    // --- Tamaño de la interfaz ------------------------------------------------

    /// Amplía o reduce toda la interfaz (texto, iconos y márgenes) cambiando la
    /// escala de la ventana, como el zoom de un navegador.
    fn apply_zoom(&self) {
        let app = self.app();
        let window = app.window();
        let zoom = self.config.borrow().zoom;
        let scale = self.system_scale.get() * zoom;
        app.set_zoom(zoom);
        if (window.scale_factor() - scale).abs() > 0.001 {
            let size = window.size();
            window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            });
            window.dispatch_event(slint::platform::WindowEvent::Resized {
                size: size.to_logical(scale),
            });
            window.request_redraw();
        }
        self.window_scale.set(scale);
    }

    /// `step`: +1 amplía, -1 reduce, 0 vuelve al tamaño normal.
    fn change_zoom(&self, step: i32) {
        const LEVELS: [f32; 11] = [0.7, 0.8, 0.9, 1.0, 1.1, 1.25, 1.4, 1.6, 1.8, 2.0, 2.4];
        let app = self.app();
        // Sin pasar de lo que cabe en la ventana con su ancho mínimo.
        let size = app.window().size();
        let max = (size.width as f32 / MIN_WIDTH).min(size.height as f32 / MIN_HEIGHT)
            / self.system_scale.get();
        let zoom = self.config.borrow().zoom;
        let new = match step {
            0 => Some(1.0),
            s if s > 0 => LEVELS.into_iter().find(|l| *l > zoom + 0.01 && *l <= max),
            _ => LEVELS.into_iter().rev().find(|l| *l < zoom - 0.01),
        };
        let Some(new) = new else { return };
        self.config.borrow_mut().zoom = new;
        self.config.borrow().save();
        self.apply_zoom();
    }

    /// Se llama antes de dibujar: si el escritorio ha puesto otra escala (al
    /// abrir la ventana o cambiar de pantalla) se le vuelve a sumar la nuestra.
    fn check_scale(&self) {
        let current = self.app().window().scale_factor();
        if (current - self.window_scale.get()).abs() > 0.001 {
            self.system_scale.set(current);
            self.window_scale.set(current);
            on_ui(|st| st.apply_zoom());
        }
    }

    // --- Tema GTK -----------------------------------------------------------

    fn apply_theme(&self, t: &gtk_theme::ThemeData) {
        // Sin cambios (aviso repetido): nada que redibujar.
        if self.theme.borrow().as_ref() == Some(t) {
            return;
        }
        let old = self.theme.replace(Some(t.clone()));
        let app = self.app();
        let th = app.global::<Theme>();
        th.set_dark(t.dark);
        th.set_window_bg(t.window_bg.to_slint());
        th.set_window_fg(t.window_fg.to_slint());
        th.set_view_bg(t.view_bg.to_slint());
        th.set_headerbar_bg(t.headerbar_bg.to_slint());
        th.set_accent_bg(t.accent_bg.to_slint());
        th.set_accent_fg(t.accent_fg.to_slint());
        th.set_accent(t.accent.to_slint());
        th.set_border(t.border.to_slint());
        th.set_error(t.error.to_slint());
        th.set_warning(t.warning.to_slint());
        th.set_success(t.success.to_slint());
        th.set_font_family(t.font_family.clone().unwrap_or_default().into());
        let pt = t.font_size_pt.unwrap_or(11.0);
        th.set_font_size((pt * 96.0 / 72.0) as f32);

        if old.is_none_or(|o| o.icon_theme != t.icon_theme) {
            load_icon_theme(t.icon_theme.clone());
        }
    }
}

/// YTMPV_DEBUG=1: registro de lo que hace la app (diagnóstico).
fn debug() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("YTMPV_DEBUG").is_some());
    *ON
}

fn dbg_log(msg: &str) {
    if debug() {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        eprintln!(
            "[{}.{:03}] yt-mpv: {msg}",
            t.as_secs() % 1000,
            t.subsec_millis()
        );
    }
}

fn sanitize_file_name(s: &str) -> String {
    let clean: String = s
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    ellipsize(clean.trim(), 150)
}

fn group_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    out
}

fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max - 1).collect::<String>())
    }
}

/// Colores del texto de los subtítulos (los de `SubtitleColors` en Slint).
const SUB_COLORS: [&str; 5] = ["#FFFFFF", "#FFE14D", "#5CE1FF", "#7CFF7C", "#FF8AD8"];
/// Entradas fijas al final del menú de subtítulos del reproductor.
const SUB_TRANSLATE: &str = i18n::n("Traducir a otro idioma…");
const SUB_STYLE: &str = i18n::n("Apariencia…");

/// Iconos de la interfaz: propiedad de `Icons` en Slint → nombre del icono
/// simbólico del tema GTK.
macro_rules! icons {
    ($($set:ident => $name:literal,)*) => {
        const ICON_NAMES: &[&str] = &[$($name),*];
        fn set_icons(icons: &Icons, image: impl Fn(&str) -> Option<slint::Image>) {
            $(if let Some(img) = image($name) { icons.$set(img); })*
        }
    };
}

icons! {
    set_play => "media-playback-start",
    set_pause => "media-playback-pause",
    set_seek_backward => "media-seek-backward",
    set_seek_forward => "media-seek-forward",
    set_volume_high => "audio-volume-high",
    set_volume_medium => "audio-volume-medium",
    set_volume_low => "audio-volume-low",
    set_volume_muted => "audio-volume-muted",
    set_fullscreen => "view-fullscreen",
    set_restore => "view-restore",
    set_download => "folder-download",
    set_folder => "folder",
    set_folder_open => "folder-open",
    set_paste => "edit-paste",
    set_menu => "open-menu",
    set_stop => "process-stop",
    set_close => "window-close",
    set_trash => "user-trash",
    set_check => "object-select",
    set_error => "dialog-error",
    set_warning => "dialog-warning",
    set_info => "dialog-information",
    set_video => "video-x-generic",
    set_audio => "audio-x-generic",
    set_open => "document-open",
    set_refresh => "view-refresh",
    set_display => "video-display",
    set_expand => "pan-down",
    set_back => "go-previous",
    set_home => "go-home",
    set_search => "system-search",
    set_avatar => "avatar-default",
    set_starred => "starred",
    set_non_starred => "non-starred",
    set_related => "view-list-bullet",
    set_history => "document-open-recent",
    set_sidebar => "sidebar-show",
    set_offline => "network-offline",
    set_up => "go-up",
    set_down => "go-down",
    set_plus => "list-add",
    set_minus => "list-remove",
    set_subtitles => "media-view-subtitles",
}

/// Busca los iconos en el tema GTK (en otro hilo) y los aplica.
fn load_icon_theme(theme: Option<String>) {
    background(
        move || gtk_theme::find_icons(theme.as_deref(), ICON_NAMES),
        |st, found| {
            set_icons(&st.app().global::<Icons>(), |name| {
                slint::Image::load_from_path(found.get(name)?).ok()
            })
        },
    );
}

fn native_display(window: &slint::Window) -> mpv::NativeDisplay {
    let wh = window.window_handle();
    let Ok(handle) = wh.display_handle() else {
        return mpv::NativeDisplay::None;
    };
    match handle.as_raw() {
        RawDisplayHandle::Xlib(h) => h
            .display
            .map(|d| mpv::NativeDisplay::X11(d.as_ptr()))
            .unwrap_or(mpv::NativeDisplay::None),
        RawDisplayHandle::Wayland(h) => mpv::NativeDisplay::Wayland(h.display.as_ptr()),
        _ => mpv::NativeDisplay::None,
    }
}

fn parent_window_id(window: &slint::Window) -> Option<String> {
    let handle = window.window_handle();
    let h = handle.window_handle().ok()?;
    match h.as_raw() {
        RawWindowHandle::Xlib(x) => Some(format!("x11:{:x}", x.window)),
        RawWindowHandle::Xcb(x) => Some(format!("x11:{:x}", x.window.get())),
        _ => None,
    }
}

fn create_mpv(config: &Config) -> Result<mpv::Mpv, String> {
    let mpv = mpv::Mpv::new()?;
    let volume = format!("{}", config.volume.clamp(0.0, 100.0));
    let required = [("vo", "libmpv"), ("idle", "yes")];
    for (k, v) in required {
        mpv.set_option(k, v)?;
    }
    let optional = [
        ("hwdec", "auto-safe"),
        ("ytdl", "yes"),
        ("keep-open", "yes"),
        ("osc", "no"),
        ("osd-level", "0"),
        ("input-default-bindings", "no"),
        ("input-vo-keyboard", "no"),
        ("terminal", "no"),
        ("config", "no"),
        ("load-scripts", "no"),
        ("load-stats-overlay", "no"),
        ("load-console", "no"),
        ("load-auto-profiles", "no"),
        ("load-select", "no"),
        ("load-positioning", "no"),
        ("load-commands", "no"),
        ("load-context-menu", "no"),
        ("audio-client-name", "yt-mpv"),
        ("volume", volume.as_str()),
        ("volume-max", "100"),
        ("cache", "yes"),
        // Búsquedas exactas también con las flechas: el audio va en un flujo
        // aparte y mpv lo lleva al punto pedido, mientras que el vídeo iría
        // al fotograma clave anterior y avanzaría sin sonido hasta alcanzarlo.
        ("hr-seek", "yes"),
        // Memoria máxima para vídeo descargado por delante y por detrás, y no
        // más de dos minutos por delante (sin límite, el audio de un vídeo
        // entero cabría y se guardaría todo en memoria).
        ("cache-secs", "120"),
        ("demuxer-max-bytes", "64MiB"),
        ("demuxer-max-back-bytes", "24MiB"),
        // Sin esto, lo ya visto ocupa también lo que no use lo de delante: hasta
        // 88 MiB con el vídeo y otros tantos con el audio.
        ("demuxer-donate-buffer", "no"),
    ];
    for (k, v) in optional {
        let _ = mpv.set_option(k, v);
    }
    // Pruebas: YT_MPV_AO=null reproduce sin sonido.
    if let Some(ao) = std::env::var_os("YT_MPV_AO") {
        let _ = mpv.set_option("ao", &ao.to_string_lossy());
    }
    // Diagnóstico: YT_MPV_MPV_LOG=/ruta/mpv.log guarda el registro de mpv.
    if let Some(log) = std::env::var_os("YT_MPV_MPV_LOG") {
        let _ = mpv.set_option("log-file", &log.to_string_lossy());
    }
    mpv.initialize()?;
    // Sin el protocolo propio se reproduce como antes (mpv con su yt-dlp).
    // YTMPV_NO_DIRECT=1 fuerza ese modo (diagnóstico).
    if std::env::var_os("YTMPV_NO_DIRECT").is_none() {
        if let Err(e) = stream::install(mpv.raw()) {
            eprintln!("yt-mpv: no se pudo registrar el protocolo ytc: {e}");
        }
    }
    let _ = mpv.request_log_messages("error");
    for (id, name, fmt) in [
        (P_PAUSE, "pause", mpv::Format::Flag),
        (P_TIME, "time-pos", mpv::Format::Double),
        (P_DURATION, "duration", mpv::Format::Double),
        (P_VOLUME, "volume", mpv::Format::Double),
        (P_MUTE, "mute", mpv::Format::Flag),
        (P_TITLE, "media-title", mpv::Format::String),
        (P_CACHE_WAIT, "paused-for-cache", mpv::Format::Flag),
        (P_CACHE_TIME, "demuxer-cache-time", mpv::Format::Double),
        (P_SPEED, "speed", mpv::Format::Double),
        (P_HEIGHT, "height", mpv::Format::Double),
        (P_EOF, "eof-reached", mpv::Format::Flag),
    ] {
        let _ = mpv.observe(id, name, fmt);
    }
    Ok(mpv)
}

/// Un fallo al arrancar sólo se vería en una terminal: desde el menú del
/// escritorio parecería que la app no hace nada. Se guarda en
/// ~/.cache/yt-mpv/error.log y se muestra con la herramienta de diálogos que
/// tenga el escritorio.
fn report_fatal(msg: &str) {
    eprintln!("yt-mpv: {msg}");
    let log = util::app_cache_dir().join("error.log");
    let _ = std::fs::create_dir_all(log.parent().unwrap());
    let _ = std::fs::write(&log, format!("{msg}\n"));
    let text = t!(
        "YT-MPV no ha podido arrancar:\n\n{}\n\n(Guardado en {})",
        msg,
        log.display()
    );
    let dialogs: [(&str, &[&str]); 4] = [
        (
            "zenity",
            &["--error", "--title=YT-MPV", "--no-wrap", "--text"],
        ),
        ("kdialog", &["--title", "YT-MPV", "--error"]),
        ("notify-send", &["-u", "critical", "-a", "YT-MPV", "YT-MPV"]),
        ("xmessage", &["-center"]),
    ];
    for (cmd, args) in dialogs {
        // zenity interpreta marcado: se escapan los caracteres especiales.
        let body = if cmd == "zenity" {
            text.replace('&', "&amp;").replace('<', "&lt;")
        } else {
            text.clone()
        };
        if std::process::Command::new(cmd)
            .args(args)
            .arg(&body)
            .status()
            .is_ok()
        {
            break;
        }
    }
}

fn main() {
    // Antes de ponerse en marcha, una actualización comprueba así que funciona.
    if std::env::args_os().nth(1).is_some_and(|a| a == "--version") {
        println!("YT-MPV {APP_VERSION}");
        return;
    }
    // Mesa daña al azar bloques de 4×4 píxeles de los iconos en gráficas Intel
    // mientras hay vídeo (visto en Mesa 26.1 con Iris Xe): no pasa sin su
    // compresión de color, que aquí no ahorra nada apreciable. Los demás
    // controladores no miran esta variable.
    if std::env::var_os("INTEL_DEBUG").is_none() {
        std::env::set_var("INTEL_DEBUG", "noccs");
    }
    // Con panic=abort el proceso muere tras el gancho: es el último momento
    // para avisar.
    let main_thread = std::thread::current().id();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        // Barrido de emergencia antes de cualquier diálogo bloqueante, pero
        // solo si el pánico es realmente fatal (compilado con abort) o del
        // hilo principal; en compiles con unwind, un pánico de un hilo
        // secundario no debe matar descargas sanas.
        if cfg!(panic = "abort") || std::thread::current().id() == main_thread {
            proc::emergency_sweep();
        }
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned());
        let at = info
            .location()
            .map(|l| format!(" ({}:{})", l.file(), l.line()))
            .unwrap_or_default();
        report_fatal(&format!(
            "{}{at}",
            msg.unwrap_or_else(|| "error interno".into())
        ));
    }));
    if let Err(e) = run() {
        proc::emergency_sweep();
        report_fatal(&e.to_string());
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    // Tras actualizarse, preguntarlo daría el archivo que ya no existe.
    let exe = std::env::current_exe()?;
    net::ipv6(); // Lo comprueba en otro hilo antes de abrir nada.
                 // yt-dlp instalado por la app también debe ser visible para el hook de mpv.
    let bin_dir = ytdlp::app_bin_dir();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths: Vec<PathBuf> = vec![bin_dir];
    paths.extend(std::env::split_paths(&path));
    std::env::set_var("PATH", std::env::join_paths(paths)?);

    if std::env::args().any(|a| a == "--print-theme") {
        let t = gtk_theme::load();
        println!("{t:#?}");
        let icons = gtk_theme::find_icons(t.icon_theme.as_deref(), ICON_NAMES);
        println!(
            "Iconos del tema encontrados: {}/{}",
            icons.len(),
            ICON_NAMES.len()
        );
        return Ok(());
    }

    // El tema (varios subprocesos y D-Bus, ~50 ms; más en equipos lentos) se
    // lee mientras se prepara lo demás.
    let theme_job = std::thread::spawn(gtk_theme::load);
    let _ = slint::set_xdg_app_id("yt-mpv");
    let config = Config::load();
    i18n::set(&config.language);
    let mut tools = ytdlp::detect_tools(
        &config.ytdlp_cache,
        ytdlp::ToolHooks {
            code_session: |id| crate::source::reg::get(id).code_session(),
            code_bearer: |id| crate::source::reg::get(id).code_bearer(),
        },
    );
    tools.antibot = potoken::files().filter(|_| config.antibot);

    // mpv usa LC_NUMERIC para interpretar números.
    unsafe {
        libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
    }
    let mut mpv = create_mpv(&config).map_err(|e| t!("No se pudo iniciar mpv: {}", e))?;
    let mpv_version = mpv.get_string("mpv-version").unwrap_or_default();

    let app = AppWindow::new()?;
    // Ya hay interfaz donde aplicarlo.
    i18n::set(&config.language);
    app.set_languages(strings(i18n::LANGUAGES.iter().map(|l| l.1)));
    app.set_language(
        i18n::LANGUAGES
            .iter()
            .position(|l| l.0 == i18n::current())
            .unwrap_or(0) as i32,
    );
    let wakeup_pending = Arc::new(AtomicBool::new(false));
    {
        let pending = wakeup_pending.clone();
        mpv.set_wakeup_callback(move || {
            if !pending.swap(true, Ordering::AcqRel) {
                let p = pending.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    p.store(false, Ordering::Release);
                    with_state(|st| st.handle_mpv_events());
                });
            }
        });
    }
    let mpv = Rc::new(mpv);

    let downloads = Rc::new(VecModel::<DownloadItem>::default());
    // En depuración se puede arrancar en otra fuente (la de prueba): la
    // interfaz no tiene aún selector y así se puede recorrer a mano.
    #[cfg(debug_assertions)]
    let fuente_inicial = std::env::var("YTMPV_SOURCE")
        .ok()
        .and_then(|k| crate::ids::SourceId::from_key(&k))
        .unwrap_or_default();
    #[cfg(not(debug_assertions))]
    let fuente_inicial = crate::ids::SourceId::ALL[0];
    let state = Rc::new(State {
        app: app.as_weak(),
        mpv: mpv.clone(),
        tools: RefCell::new(tools),
        config: RefCell::new(config.clone()),
        current_url: RefCell::new(None),
        info: RefCell::new(None),
        info_generation: Cell::new(0),
        awaiting_info: Cell::new(false),
        direct: Cell::new(false),
        direct_stage: Cell::new(Direct::Fresh),
        render_defaults: RefCell::new(
            LIGHT_OPTIONS
                .iter()
                .filter_map(|(k, _)| Some((*k, mpv.get_string(k)?)))
                .collect(),
        ),
        drops: Cell::new(None),
        drop_timer: slint::Timer::default(),
        trim_timer: slint::Timer::default(),
        resume_at: Cell::new(None),
        wanted: Cell::new(None),
        play_mode: Cell::default(),
        info_mode: Cell::default(),
        browsers: RefCell::default(),
        code_wait: RefCell::default(),
        quality_heights: RefCell::new(vec![None]),
        live: Cell::new(false),
        hint: RefCell::new(OpenHint::default()),
        progress_saved: Cell::new(Instant::now()),
        stream_broken: Cell::new(false),
        caption_cooldown: Cell::new(None),
        video_hidden: Cell::new(false),
        video_off: Cell::new(false),
        warm_timer: slint::Timer::default(),
        video_returning: Cell::new(false),
        returning_timer: slint::Timer::default(),
        live_reconnects: Cell::new(0),
        live_started: Cell::new(None),
        live_dvr: RefCell::new(None),
        live_opening: Cell::new(0),
        source: Cell::new(fuente_inicial),
        cancela: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        shorts: RefCell::default(),
        playback_heights: RefCell::new(vec![config.playback_height]),
        video_height: Cell::new(0),
        sub_tracks: RefCell::new(Vec::new()),
        sub_selected: RefCell::new(None),
        sub_languages: RefCell::new(Vec::new()),
        storyboard: RefCell::new(None),
        seek_sheet: Cell::new(None),
        seek_cell: Cell::new((0, 0)),
        side: sidebar::SideChannels::default(),
        sub_files: RefCell::new(HashMap::new()),
        nav: RefCell::new(nav::Nav::default()),
        related: RefCell::new(nav::Related::default()),
        subs_cache: RefCell::new(None),
        format_list: RefCell::new(Vec::new()),
        audio_choices: RefCell::new(Vec::new()),
        downloads: downloads.clone(),
        entries: RefCell::new(HashMap::new()),
        next_download: Cell::new(1),
        autoload: slint::Timer::default(),
        file_loading: Cell::new(false),
        cache_wait: Cell::new(false),
        seeking: Cell::new(false),
        last_error: RefCell::new(String::new()),
        theme: RefCell::default(),
        system_scale: Cell::new(1.0),
        window_scale: Cell::new(0.0),
        video_error: Rc::default(),
        local: RefCell::default(),
        updater: RefCell::default(),
        update: Cell::default(),
        update_text: RefCell::new((UPDATE_CHECK, String::new())),
        restart: Cell::new(false),
    });
    STATE.with(|s| *s.borrow_mut() = Some(state.clone()));

    // --- Estado inicial de la interfaz ----------------------------------------
    let theme = theme_job.join().unwrap_or_else(|_| gtk_theme::load());
    state.apply_theme(&theme);
    state.apply_tools();
    state.ensure_tools();
    app.set_app_version(APP_VERSION.into());
    app.set_mpv_version(mpv_version.trim_start_matches("mpv ").into());
    app.set_downloads(ModelRc::from(downloads.clone()));
    state.set_playback_choices(None);
    app.set_speeds(strings(SPEEDS.iter().map(|s| s.0)));
    app.set_speed_index(2);
    app.set_volume(config.volume as f32);
    app.set_video_container(config.video_container.clamp(0, 2));
    app.set_prefer_h264(config.prefer_h264);
    state.refrescar_fuente();
    state.aplicar_fuente();
    app.set_embed_meta(config.embed_meta);
    app.set_audio_quality(
        config
            .audio_quality
            .clamp(0, ytdlp::AUDIO_QUALITIES.len() as i32 - 1),
    );
    app.set_sidebar_visible(config.sidebar_visible);
    app.set_sidebar_mode(config.sidebar_mode.clamp(0, 1));
    clean_stale(&subs_cache_root());
    clean_stale(&stream::playlist_root());
    app.set_download_dir(config::pretty_path(&config.download_dir()).into());
    app.window().set_size(slint::LogicalSize::new(
        config.window_width.max(MIN_WIDTH),
        config.window_height.max(MIN_HEIGHT),
    ));
    app.set_zoom(config.zoom);
    app.set_thumb_size(config.thumb_size.clamp(140.0, 480.0));
    app.set_panel_width(config.panel_width.max(300.0));
    app.set_show_shorts(!config.hide_shorts);

    // --- Vídeo embebido: mpv dibuja en una textura OpenGL de Slint -------------
    // La celda de superficie vive FUERA del bloque para poder vaciarla tras
    // salir del bucle de eventos si el desmontaje del renderizador no avisó.
    let surface = Rc::new(RefCell::new(None::<video::VideoSurface>));
    {
        let weak = app.as_weak();
        let mpv = mpv.clone();
        // La celda se comparte con el cierre del renderizador para poder
        // vaciarla tras salir del bucle si el desmontaje no llegó a avisar.
        let video_error = state.video_error.clone();
        let redraw_pending = Arc::new(AtomicBool::new(false));
        let result = app.window().set_rendering_notifier({
            let surface = surface.clone();
            move |rstate, api| {
                let slint::GraphicsAPI::NativeOpenGL { get_proc_address } = api else {
                    return;
                };
                match rstate {
                    slint::RenderingState::RenderingSetup => {
                        let Some(app) = weak.upgrade() else { return };
                        let w = weak.clone();
                        let pending = redraw_pending.clone();
                        let on_frame = move || {
                            if !pending.swap(true, Ordering::AcqRel) {
                                let w = w.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(a) = w.upgrade() {
                                        a.window().request_redraw();
                                    }
                                });
                            }
                        };
                        match video::VideoSurface::new(
                            mpv.clone(),
                            *get_proc_address,
                            native_display(app.window()),
                            on_frame,
                        ) {
                            Ok(s) => {
                                *surface.borrow_mut() = Some(s);
                                // Ya se sabe si hay aceleración gráfica (modo ligero).
                                slint::Timer::single_shot(Duration::ZERO, || {
                                    with_state(|st| st.apply_performance(false))
                                });
                            }
                            Err(e) => {
                                eprintln!("yt-mpv: no se pudo crear el contexto de vídeo: {e}");
                                *video_error.borrow_mut() =
                                    t!("No se pudo inicializar el vídeo: {}", e);
                            }
                        }
                    }
                    slint::RenderingState::BeforeRendering => {
                        redraw_pending.store(false, Ordering::Release);
                        let Some(app) = weak.upgrade() else { return };
                        with_state(|st| st.check_scale());
                        let mut guard = surface.borrow_mut();
                        let Some(s) = guard.as_mut() else { return };
                        if !app.get_has_media() {
                            s.draw(0, 0, *get_proc_address);
                            return;
                        }
                        let sf = app.window().scale_factor();
                        let w = (app.get_video_width() * sf).round().max(0.0) as u32;
                        let h = (app.get_video_height() * sf).round().max(0.0) as u32;
                        if let Some(img) = s.draw(w, h, *get_proc_address) {
                            app.set_video_frame(img);
                        }
                        if s.take_new_frame() {
                            with_state(|st| st.video_frame_shown());
                        }
                    }
                    slint::RenderingState::AfterRendering => {
                        if let Some(s) = surface.borrow().as_ref() {
                            s.report_swap();
                        }
                    }
                    slint::RenderingState::RenderingTeardown => {
                        *surface.borrow_mut() = None;
                    }
                    _ => {}
                }
            }
        });
        if let Err(e) = result {
            *state.video_error.borrow_mut() =
                t!("El renderizador no admite OpenGL: {}", format!("{:?}", e));
        }
    }

    // --- Callbacks ---------------------------------------------------------------
    app.on_load_url(|text| with_state(|st| st.open_input(&text)));
    app.on_url_edited(|text| {
        dbg_log(&format!("editado: {text}"));
        // Adaptador estático: un `fn` de la interfaz puede capturarlo.
        let fuente = crate::source::reg::get(crate::ids::SourceId::ALL[0]);
        with_state(|st| {
            let Some(url) = ytdlp::normalize_url(&text) else {
                st.autoload.stop();
                return;
            };
            let current = st.current_url.borrow().as_deref() == Some(url.as_str());
            if ytdlp::youtube_id(&url).is_none() || (current && fuente.link_start(&text).is_none())
            {
                st.autoload.stop();
                return;
            }
            // Al pegar o escribir un enlace de YouTube válido se reproduce solo.
            dbg_log("autoload programado");
            st.autoload.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(700),
                move || {
                    dbg_log("autoload disparado");
                    // El texto tal cual: la URL normalizada pierde el «t=» y si es un Short.
                    with_state(|st| st.open_input(&text));
                },
            );
        })
    });
    app.on_toggle_pause(|| {
        with_state(|st| {
            let _ = st.mpv.command(&["cycle", "pause"]);
        })
    });
    app.on_seek_to(|t| with_state(|st| st.seek_to(t as f64)));
    app.on_chapter_at(|t| {
        let mut title = SharedString::default();
        with_state(|st| title = st.chapter_at(t));
        title
    });
    // Tiempos de la descripción («t:83»).
    app.on_open_timestamp(|link| {
        if let Some(t) = link.strip_prefix("t:").and_then(|t| t.parse().ok()) {
            with_state(|st| st.seek_to(t));
        }
    });
    app.on_seek_relative(|d| with_state(|st| st.seek_relative(d as f64)));
    app.on_go_live(|| with_state(|st| st.seek_to(f64::MAX)));
    app.on_set_volume(|v| {
        with_state(|st| {
            let _ = st.mpv.set_double("volume", v.clamp(0.0, 100.0) as f64);
            let _ = st.mpv.set_flag("mute", false);
        })
    });
    app.on_toggle_mute(|| {
        with_state(|st| {
            let _ = st.mpv.command(&["cycle", "mute"]);
        })
    });
    app.on_toggle_fullscreen(|| {
        with_state(|st| {
            let app = st.app();
            let fs = !app.window().is_fullscreen();
            app.window().set_fullscreen(fs);
            app.set_fullscreen(fs);
            app.invoke_focus_player();
        })
    });
    app.on_set_playback_quality(|i| with_state(|st| st.set_playback_quality(i)));
    app.on_set_speed(|i| {
        with_state(|st| {
            if let Some((_, s)) = SPEEDS.get(i as usize) {
                let _ = st.mpv.set_double("speed", *s);
            }
        })
    });
    app.on_close_media(|| with_state(|st| st.close_media()));
    app.on_set_subtitle(|i| with_state(|st| st.subtitle_menu_selected(i.max(0) as usize)));
    app.on_save_subtitles(|| with_state(|st| st.save_subtitles()));
    app.on_subtitle_style_changed(|| with_state(|st| st.subtitle_style_changed()));
    app.on_antibot_accept(|| with_state(|st| st.enable_antibot()));
    app.on_antibot_changed(|on| {
        with_state(|st| {
            if !on {
                st.disable_antibot()
            }
            st.refrescar_fuente();
        })
    });
    app.on_source_chosen(|i, o| with_state(|st| st.fuente_cambiada(i, o)));
    app.on_subtitle_style_reset(|| {
        with_state(|st| {
            st.config.borrow_mut().subtitle_style = config::SubStyle::default();
            st.apply_subtitle_style();
            st.config.borrow().save();
        })
    });
    // Sube los subtítulos por encima de la barra de controles cuando se ve
    // (sub-margin-y va en píxeles de una pantalla de 720 de alto; 22 por defecto).
    app.on_subtitle_lift(|f| {
        with_state(|st| {
            let _ = st.mpv.set_property_string(
                "sub-margin-y",
                &format!("{}", 22 + (f.clamp(0.0, 0.5) * 720.0) as i32),
            );
        })
    });
    app.on_go_back(|| with_state(|st| st.go_back()));
    app.on_go_home(|| with_state(|st| st.go_home()));
    app.on_show_watch(|| with_state(|st| st.show_watch()));
    app.on_mini_player_hovered(|on| with_state(|st| st.warm_video(on)));
    app.on_open_card(|i| with_state(|st| st.open_card(i)));
    app.on_hover_card(|i| with_state(|st| st.hover_card(i)));
    app.on_hover_related(|i| with_state(|st| st.hover_related(i)));
    app.on_hover_end(|| with_state(|st| st.stop_preview()));
    app.on_open_card_channel(|i| with_state(|st| st.open_card_channel(i)));
    app.on_browse_load_more(|| with_state(|st| st.browse_load_more()));
    app.on_browse_tab_selected(|i| with_state(|st| st.browse_tab_selected(i)));
    app.on_browse_toggle_follow(|| with_state(|st| st.browse_toggle_follow()));
    app.on_browse_search(|q| with_state(|st| st.browse_search(&q)));
    app.on_browse_visible(|first, end| with_state(|st| st.browse_visible(first, end)));
    app.on_browse_cols_changed(|cols| with_state(|st| st.browse_cols_changed(cols)));
    app.on_related_visible(|first, end| with_state(|st| st.related_visible(first, end)));
    app.on_step_short(|step| with_state(|st| st.step_short(step)));
    app.on_change_zoom(|step| with_state(|st| st.change_zoom(step)));
    app.on_open_account(|| with_state(|st| st.open_account_dialog()));
    app.on_sign_in(|i| with_state(|st| st.sign_in(i)));
    app.on_sign_out(|| with_state(|st| st.sign_out()));
    app.on_open_login_page(|| {
        portal::open_path(Path::new("https://accounts.google.com/ServiceLogin?service=youtube&continue=https://www.youtube.com/"));
    });
    app.on_new_code(|| with_state(|st| st.request_code()));
    app.on_account_closed(|| with_state(|st| st.cancel_code()));
    {
        let weak = app.as_weak();
        app.on_open_device_page(move || {
            let url = weak
                .upgrade()
                .map(|a| a.get_account_code_url().to_string())
                .filter(|u| u.starts_with("https://"));
            portal::open_path(Path::new(
                &url.unwrap_or_else(|| "https://www.google.com/device".into()),
            ));
        });
    }
    watch_pointer(&app);
    app.on_performance_changed(|m| with_state(|st| st.set_performance(m)));
    // El interruptor del panel es el ajuste general: se guarda, y la pestaña
    // se repinta porque el valor heredado de esa fila cambia.
    app.on_h264_changed(|on| {
        with_state(|st| {
            st.config.borrow_mut().prefer_h264 = on;
            st.config.borrow().save();
            st.refrescar_fuente();
            st.aplicar_fuente();
        })
    });
    app.on_language_changed(|i| with_state(|st| st.set_language(i)));
    app.on_seek_hover(|t| with_state(|st| st.seek_hover(t)));
    app.on_side_section_selected(|i| with_state(|st| st.side_section_selected(i)));
    app.on_side_channel_selected(|i| with_state(|st| st.side_channel_selected(i)));
    // Al crearse la lista: después, para no cambiar el modelo a medias.
    app.on_side_opened(|| on_ui(|st| st.side_opened()));
    app.on_side_filter(|t| with_state(|st| st.side_filter(&t)));
    app.on_side_visible_channels(|first, end| with_state(|st| st.side_visible(first, end)));
    app.on_sidebar_toggled(|open| {
        with_state(|st| {
            st.config.borrow_mut().sidebar_open = open;
            st.config.borrow().save();
        })
    });
    app.on_show_shorts_changed(|show| with_state(|st| st.set_hide_shorts(!show)));
    app.on_browse_retry(|| with_state(|st| st.browse_retry()));
    app.on_open_downloaded(|| with_state(|st| st.show_downloads()));
    app.on_open_related(|i| with_state(|st| st.open_related(i)));
    app.on_related_load_more(|| with_state(|st| st.related_load_more()));
    app.on_related_retry(|| with_state(|st| st.related_retry()));
    app.on_open_watch_channel(|| with_state(|st| st.open_watch_channel()));
    app.on_watch_toggle_follow(|| with_state(|st| st.watch_toggle_follow()));
    app.on_clear_history(|| with_state(|st| st.clear_history()));
    app.on_retry_playback(|| {
        with_state(|st| {
            let url = st.current_url.borrow().clone();
            if let Some(url) = url {
                // Como al abrirlo: busca la copia descargada y mira la conexión.
                st.play_url(&url);
            }
        })
    });
    app.on_retry_info(|| {
        with_state(|st| {
            let url = st.current_url.borrow().clone();
            if let Some(url) = url {
                st.fetch_info(&url);
            }
        })
    });

    app.on_download_video(|| {
        with_state(|st| {
            // La fuente abierta tiene que saber descargar.
            if !st.ofrece(crate::source::cap::Cap::Downloads) {
                st.toast(crate::fail::texto(&fail::Fail::NotSupported(
                    crate::source::cap::Cap::Downloads,
                )));
                return;
            }
            let app = st.app();
            let max_height = st
                .quality_heights
                .borrow()
                .get(app.get_video_quality() as usize)
                .copied()
                .flatten();
            let container = ytdlp::CONTAINERS
                .get(app.get_video_container() as usize)
                .map(|c| c.1)
                .unwrap_or(Container::Mp4);
            if st.tools.borrow().ffmpeg {
                st.config.borrow_mut().video_max_height = max_height.unwrap_or(0);
            }
            let sub_index = app.get_dl_subtitle_index();
            let subtitles = (sub_index > 0)
                .then(|| {
                    st.sub_tracks
                        .borrow()
                        .get(sub_index as usize - 1)
                        .map(|t| (t.key.clone(), t.auto))
                })
                .flatten();
            st.config.borrow_mut().embed_subs = subtitles.is_some();
            st.refrescar_fuente();
            st.start_download(DownloadRequest::Video {
                max_height,
                container,
                prefer_h264: app.get_h264_efectivo() && container == Container::Mp4,
                subtitles,
                metadata: app.get_embed_meta(),
            });
        })
    });
    app.on_download_audio(|| {
        with_state(|st| {
            // La fuente abierta tiene que saber descargar.
            if !st.ofrece(crate::source::cap::Cap::Downloads) {
                st.toast(crate::fail::texto(&fail::Fail::NotSupported(
                    crate::source::cap::Cap::Downloads,
                )));
                return;
            }
            let app = st.app();
            let format = st
                .audio_choices
                .borrow()
                .get(app.get_audio_format() as usize)
                .copied()
                .unwrap_or(AudioFormat::Original);
            let quality = ytdlp::AUDIO_QUALITIES
                .get(app.get_audio_quality() as usize)
                .map(|q| q.1)
                .unwrap_or("0");
            st.start_download(DownloadRequest::Audio {
                format,
                quality,
                metadata: app.get_embed_meta(),
            });
        })
    });
    app.on_download_format(|id, video_only| {
        with_state(|st| {
            // La fuente abierta tiene que saber descargar.
            if !st.ofrece(crate::source::cap::Cap::Downloads) {
                st.toast(crate::fail::texto(&fail::Fail::NotSupported(
                    crate::source::cap::Cap::Downloads,
                )));
                return;
            }
            let metadata = st.app().get_embed_meta();
            st.start_download(DownloadRequest::Format {
                format_id: id.to_string(),
                video_only,
                metadata,
            });
        })
    });
    app.on_audio_format_changed(|i| {
        with_state(|st| {
            let lossy = st
                .audio_choices
                .borrow()
                .get(i as usize)
                .is_some_and(|f| f.is_lossy());
            st.app().set_audio_lossy(lossy);
        })
    });

    app.on_choose_folder(|| {
        with_state(|st| {
            let current = st.config.borrow().download_dir();
            let parent = parent_window_id(st.app().window());
            background(
                move || portal::choose_folder(parent, t!("Carpeta de descargas"), &current),
                |st, result| match result {
                    Ok(Some(dir)) => {
                        st.app().set_download_dir(config::pretty_path(&dir).into());
                        st.config.borrow_mut().download_dir = Some(dir);
                        st.config.borrow().save();
                    }
                    Ok(None) => {}
                    Err(()) => st.toast(t!(
                        "No hay ningún selector de carpetas disponible (portal XDG o zenity)"
                    )),
                },
            );
        })
    });
    app.on_open_folder(|| with_state(|st| portal::open_path(&st.config.borrow().download_dir())));
    app.on_install_ytdlp(|| with_state(|st| st.install_ytdlp()));
    app.on_update_ytdlp(|| with_state(|st| st.update_ytdlp()));
    app.on_renew(|| with_state(|st| st.renew()));

    app.on_cancel_download(|id| {
        with_state(|st| {
            let señal = {
                let entries = st.entries.borrow();
                match entries.get(&id).and_then(|e| e.process.as_ref()) {
                    Some(p) => {
                        p.cancel();
                        true
                    }
                    None => false,
                }
            };
            if !señal {
                // Sin proceso todavía (ventana diferida del modo Account): marcar
                // la fila cancelada para que el lanzamiento posterior se rinda.
                st.update_download(id, |d| {
                    if d.state <= DL_RUNNING {
                        d.state = DL_CANCELLED;
                        d.indeterminate = false;
                        d.status = t!("Cancelada").into();
                    }
                });
            }
        })
    });
    app.on_remove_download(|id| {
        with_state(|st| {
            st.entries.borrow_mut().remove(&id);
            if let Some(i) = st.downloads.iter().position(|d| d.id == id) {
                st.downloads.remove(i);
            }
            st.refresh_active();
        })
    });
    app.on_open_download(|id| {
        with_state(|st| {
            if let Some(e) = st.entries.borrow().get(&id) {
                portal::open_path(e.path.as_deref().unwrap_or(&e.dir));
            }
        })
    });
    app.on_reveal_download(|id| {
        with_state(|st| {
            if let Some(e) = st.entries.borrow().get(&id) {
                match &e.path {
                    Some(p) => portal::reveal_path(p),
                    None => portal::open_path(&e.dir),
                }
            }
        })
    });
    app.on_clear_downloads(|| {
        with_state(|st| {
            let mut i = 0;
            while i < st.downloads.row_count() {
                let d = st.downloads.row_data(i).unwrap();
                if d.state >= DL_DONE {
                    st.entries.borrow_mut().remove(&d.id);
                    st.downloads.remove(i);
                } else {
                    i += 1;
                }
            }
            st.refresh_active();
        })
    });

    app.window().on_close_requested(|| {
        with_state(|st| st.stop_all());
        slint::CloseRequestResponse::HideWindow
    });

    // --- Cambios en vivo del tema GTK -----------------------------------------
    {
        // Los avisos llegan a ráfagas (portal y gsettings a la vez): sólo se
        // relee el tema tras el último.
        let latest = Arc::new(AtomicU64::new(0));
        gtk_theme::watch(move || {
            let n = latest.fetch_add(1, Ordering::SeqCst) + 1;
            let latest = latest.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                if latest.load(Ordering::SeqCst) != n {
                    return; // llegó otro aviso: lo aplicará su hilo
                }
                let theme = gtk_theme::load();
                on_ui(move |st| st.apply_theme(&theme));
            });
        });
    }

    state.apply_performance(false);
    state.apply_subtitle_style();
    app.set_sidebar_open(state.config.borrow().sidebar_open);
    app.set_side_width(state.config.borrow().sidebar_width.clamp(190.0, 400.0));
    app.set_side_channels(ModelRc::from(state.side.model.clone()));
    state.rebuild_side_channels();
    app.set_antibot(state.tools.borrow().antibot.is_some());
    state
        .drop_timer
        .start(slint::TimerMode::Repeated, DROP_CHECK, || {
            with_state(|st| st.check_frame_drops())
        });
    // Inicio, o la URL pasada por línea de órdenes.
    state.restore_session();
    match std::env::args().nth(1).filter(|a| !a.starts_with('-')) {
        Some(arg) => {
            let st = state.clone();
            slint::Timer::single_shot(Duration::from_millis(50), move || st.open_input(&arg));
        }
        None => state.navigate(nav::Route::Home),
    }

    let hub: Arc<dyn Hub> = Arc::new(GitHub::new(exe.clone()));
    let updater = update::start(hub.clone(), |t| on_ui(move |st| st.updated(t)));
    state.updates_ready(updater, hub);

    app.run()?;
    state.note_progress(true);
    stream::clear_playlists();

    // --- Guardar preferencias -----------------------------------------------------
    {
        let mut cfg = state.config.borrow_mut();
        if !app.window().is_fullscreen() {
            let size = app.window().size().to_logical(state.system_scale.get());
            cfg.window_width = size.width.round();
            cfg.window_height = size.height.round();
        }
        cfg.sidebar_visible = app.get_sidebar_visible();
        cfg.sidebar_mode = app.get_sidebar_mode();
        cfg.thumb_size = app.get_thumb_size();
        cfg.panel_width = app.get_panel_width();
        cfg.sidebar_width = app.get_side_width();
        cfg.video_container = app.get_video_container();
        cfg.prefer_h264 = app.get_prefer_h264();
        cfg.embed_meta = app.get_embed_meta();
        if state.tools.borrow().ffmpeg {
            cfg.audio_format = app.get_audio_format();
        }
        cfg.audio_quality = app.get_audio_quality();
        cfg.save();
    }
    STATE.with(|s| s.borrow_mut().take());
    // Algún valor en la celda tras el bucle implica que ESTA superficie no
    // llegó a desmontarse: no hay garantía de contexto GL, así que se retira
    // olvidándola (las llamadas GL de su Drop serían inseguras; el Rc
    // filtrado mantiene vivo el reproductor hasta el fin del proceso).
    if let Some(s) = surface.borrow_mut().take() {
        std::mem::forget(s);
    }
    // --- Barrido de procesos ------------------------------------------------------
    // Primero el ayudante residente (nada más lo cosecha); después, TERM+KILL
    // a cualquier grupo vivo. Con esto los nietos de una descarga mueren en la
    // salida limpia, algo que PDEATHSIG no alcanza a garantizar.
    ytdlp::close_worker();
    proc::sweep(Duration::from_millis(500));
    if state.restart.get() {
        std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod pruebas_ajustes {
    use super::*;

    /// Cada opción se lee como lo que es: ida y vuelta, con el valor propio.
    #[test]
    fn las_opciones_van_y_vuelven() {
        for clase in [Clase::SiNo, Clase::Modo, Clase::Altura] {
            let n = opciones(clase).len();
            for i in 0..n {
                assert_eq!(opcion(clase, valor(clase, i)), (i as i32, false), "{i}");
            }
        }
    }

    /// Las dos tablas, la de valores y la de opciones, van y vuelven: cada
    /// opción devuelve su valor y cada valor su opción. Si se desalinean, la
    /// pestaña guardaría una cosa y enseñaría otra.
    #[test]
    fn las_tablas_van_y_vuelven() {
        for clase in [Clase::SiNo, Clase::Modo, Clase::Altura] {
            for i in 0..opciones(clase).len() {
                assert_eq!(
                    opcion(clase, valor(clase, i)),
                    (i as i32, false),
                    "opción {i} de {clase:?}"
                );
            }
        }
    }

    /// Un valor que no está en la lista se marca fuera y se añade a las
    /// opciones para no perderlo.
    #[test]
    fn lo_que_no_esta_en_la_lista_se_marca() {
        assert_eq!(opcion(Clase::Altura, Some(900)), (0, true));
        assert_eq!(opcion(Clase::Modo, Some(9)), (0, true));
        assert_eq!(opcion(Clase::Altura, None), (0, false));
    }

    /// Cada ajuste tiene su campo en la configuración: si el nombre no
    /// existe, guardar no haría nada.
    #[test]
    fn los_nombres_son_campos_de_verdad() {
        let mut c = Config::default();
        for a in AJUSTES {
            // Mismo criterio que la pestaña: booleano en los interruptores.
            let json = match a.clase {
                Clase::SiNo => serde_json::Value::Bool(true),
                _ => serde_json::Value::from(1),
            };
            c.sources
                .get_mut(crate::ids::SourceId::ALL[0])
                .meter(a.nombre, json);
            let r = c.crudo_de(crate::ids::SourceId::ALL[0]);
            let puesto = match a.nombre {
                "antibot" => r.antibot.is_some(),
                "performance" => r.performance.is_some(),
                "prefer_h264" => r.prefer_h264.is_some(),
                "embed_subs" => r.embed_subs.is_some(),
                "video_max_height" => r.video_max_height.is_some(),
                otro => panic!("campo sin comprobar: {otro}"),
            };
            assert!(puesto, "{}", a.nombre);
        }
    }
}
