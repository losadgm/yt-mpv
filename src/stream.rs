//! Lectura de los vídeos de YouTube para mpv, por trozos.
//!
//! YouTube limita una petición abierta («desde aquí hasta el final», lo que
//! hace mpv) a más o menos la velocidad del propio vídeo: el búfer se llena
//! despacio y, si la conexión flojea, se queda cargando. Pidiendo trozos de
//! 10 MiB (lo que hace yt-dlp al descargar) sirve a toda velocidad: en las
//! pruebas, 0,3 MiB/s frente a 10 MiB/s con el mismo enlace.
//!
//! mpv lee estos flujos con el protocolo propio `ytc://N` (API stream_cb).
//! No sirve dentro de una lista EDL de mpv (sus fuentes no ven los
//! protocolos propios), así que el audio va como pista externa.

use std::collections::BTreeMap;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::mpv::mpv_handle;

/// Tamaño máximo de petición que YouTube sirve sin limitar.
const CHUNK: u64 = 10 << 20;
/// Cuánto se insiste si falla la red: a mitad del vídeo el búfer sigue
/// dando imagen mientras tanto (p. ej. al cambiar de Wi-Fi); al abrirlo es
/// mejor avisar pronto.
const PATIENCE: Duration = Duration::from_secs(60);
const PATIENCE_OPENING: Duration = Duration::from_secs(4);

const MPV_ERROR_LOADING_FAILED: c_int = -13;
const MPV_ERROR_UNSUPPORTED: i64 = -18;
const MPV_ERROR_GENERIC: i64 = -20;

/// Pide otro enlace del mismo flujo cuando YouTube rechaza el que recibe.
pub type Renew = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Un flujo (vídeo o audio) y cómo pedirlo.
#[derive(Clone)]
pub struct Source {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub size: Option<u64>,
    pub renew: Option<Renew>,
}

/// Principio de los flujos que probablemente se van a abrir (los Shorts de
/// al lado), ya en memoria: así empiezan al momento. Un Short entero suele
/// ocupar menos.
const PRELOAD: u64 = 3 << 20;
/// Los del Short anterior, el actual y el siguiente (vídeo y audio).
const PRELOADED_MAX: usize = 6;

struct Preloaded {
    url: String,
    data: Arc<Vec<u8>>,
    size: Option<u64>,
}

static PRELOADED: Mutex<Vec<Preloaded>> = Mutex::new(Vec::new());

/// Lo precargado de ese enlace, que pasa a ser lo último usado (se
/// descarta lo que lleva más tiempo sin pedirse).
fn take_preloaded(url: &str) -> Option<(Arc<Vec<u8>>, Option<u64>)> {
    let mut list = PRELOADED.lock().unwrap();
    let i = list.iter().position(|p| p.url == url)?;
    let p = list.remove(i);
    let found = (p.data.clone(), p.size);
    list.push(p);
    Some(found)
}

/// Trae a memoria el principio del flujo (ver `PRELOAD`).
pub fn preload(source: Source) {
    if !available() || take_preloaded(&source.url).is_some() {
        return;
    }
    std::thread::spawn(move || {
        let mut s = Stream::new(source);
        if s.open_range(PRELOAD).is_err() {
            return;
        }
        let mut data = Vec::with_capacity((s.end - s.pos) as usize);
        if s.body.take().unwrap().read_to_end(&mut data).is_err() || data.len() as u64 != s.end {
            return;
        }
        let mut list = PRELOADED.lock().unwrap();
        if !list.iter().any(|p| p.url == s.source.url) {
            list.push(Preloaded {
                url: s.source.url,
                data: Arc::new(data),
                size: s.source.size,
            });
            if list.len() > PRELOADED_MAX {
                list.remove(0);
            }
        }
    });
}

/// Libera lo precargado (al dejar los Shorts).
pub fn clear_preloaded() {
    PRELOADED.lock().unwrap().clear();
}

/// Un flujo registrado: su origen y, si se pidió ya su primer trozo (ver
/// `register`), la conexión abierta.
struct Entry {
    source: Source,
    opened: Option<Receiver<Stream>>,
}

static SOURCES: Mutex<BTreeMap<u64, Entry>> = Mutex::new(BTreeMap::new());

/// Cierra las conexiones abiertas de antemano (ver `register`) que mpv no
/// ha llegado a usar, al abrir otro vídeo.
pub fn drop_unopened() {
    for e in SOURCES.lock().unwrap().values_mut() {
        e.opened = None;
    }
}

/// Registra un flujo y devuelve su URL para mpv. Empieza a pedirlo ya: mpv
/// abre el vídeo y el audio uno tras otro, y así las dos esperas (~0,3 s
/// cada una) se solapan entre sí y con la preparación de mpv.
pub fn register(source: Source) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = channel();
    let mut first = Stream::new(source.clone());
    if let Some((data, size)) = take_preloaded(&source.url) {
        // Ya en memoria: no hace falta conexión hasta acabarlo.
        first.mem = Some(data);
        first.source.size = first.source.size.or(size);
        let _ = tx.send(first);
    } else {
        std::thread::spawn(move || {
            let _ = first.open_chunk();
            let _ = tx.send(first);
        });
    }
    let mut map = SOURCES.lock().unwrap();
    map.insert(
        id,
        Entry {
            source,
            opened: Some(rx),
        },
    );
    // mpv abre cada flujo al cargar el vídeo: basta con los últimos.
    while map.len() > 16 {
        map.pop_first();
    }
    format!("ytc://{id}")
}

fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(15)))
            // Sin datos durante este tiempo: se reconecta.
            .timeout_per_read(Some(Duration::from_secs(15)))
            .max_idle_connections_per_host(4)
            .build()
            .into()
    })
}

struct Stream {
    source: Source,
    pos: u64,
    /// Fin (exclusivo) del trozo pedido.
    end: u64,
    body: Option<ureq::BodyReader<'static>>,
    /// YouTube ha rechazado el enlace (403…): no sirve reintentar.
    refused: bool,
    /// Principio del flujo ya traído (ver `preload`).
    mem: Option<Arc<Vec<u8>>>,
    /// Veces que se ha cambiado de enlace, y la última.
    renewed: Option<(u32, Instant)>,
    /// Ya ha dado datos (ver `PATIENCE`).
    started: bool,
    /// Se ha avisado de que se ha perdido la conexión.
    lost: bool,
}

/// mpv tiene el protocolo `ytc://` (ver `install`).
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Se pueden leer los flujos con el protocolo propio. Si no, los abre mpv.
pub fn available() -> bool {
    INSTALLED.load(Ordering::Relaxed)
}

// --- Directos recién terminados ----------------------------------------------

/// Carpeta de las listas de trozos (ver `playlist` y `live`), con otra
/// dentro para cada instancia de la app. En memoria (XDG_RUNTIME_DIR) si se
/// puede: la de un directo se reescribe cada pocos segundos.
pub fn playlist_root() -> std::path::PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => std::path::PathBuf::from(dir).join("yt-mpv-trozos"),
        None => crate::util::cache_home().join("yt-mpv").join("trozos"),
    }
}

fn playlist_dir() -> std::path::PathBuf {
    playlist_root().join(std::process::id().to_string())
}

fn playlist_header(seconds: f64, first: u64, kind: &str) -> String {
    format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{}\n#EXT-X-PLAYLIST-TYPE:{kind}\n#EXT-X-MEDIA-SEQUENCE:{first}\n",
        seconds.ceil()
    )
}

fn push_segments(text: &mut String, base: &str, seconds: f64, range: std::ops::Range<u64>) {
    use std::fmt::Write;
    for sq in range {
        let _ = write!(text, "#EXTINF:{seconds:.3},\n{base}&sq={sq}\n");
    }
}

/// Escribe la lista de una vez (mpv puede estar leyéndola).
fn write_playlist(path: &std::path::Path, text: &str) -> Option<()> {
    crate::util::write_atomic(path, text.as_bytes()).ok()
}

fn create_playlist_dir() -> Option<std::path::PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = playlist_dir();
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .ok()?;
    Some(dir)
}

/// Lista HLS con los trozos de un directo recién terminado (ver
/// `ytdlp::Segments`), para que mpv sepa su duración y pueda saltar a
/// cualquier punto. Va a un archivo: dentro de una lista EDL de mpv no caben
/// (máx. 1 MB) y las que lee mpv no pueden usar el protocolo `ytc://`. Ocupa
/// ~1 KB por trozo (~5 MB por cada dos horas).
pub fn playlist(name: &str, segments: &crate::ytdlp::Segments, seconds: f64) -> Option<String> {
    let dir = create_playlist_dir()?;
    let seconds = if seconds > 0.0 { seconds } else { 2.0 };
    let mut text = playlist_header(seconds, 0, "VOD");
    text.reserve(segments.count as usize * (segments.base.len() + 32));
    push_segments(&mut text, &segments.base, seconds, 0..segments.count as u64);
    text.push_str("#EXT-X-ENDLIST\n");
    let path = dir.join(format!("{name}.m3u8"));
    write_playlist(&path, &text)?;
    Some(path.to_string_lossy().into_owned())
}

// --- Directos -----------------------------------------------------------------

/// Hasta dónde se puede retroceder en un directo (como YouTube).
const DVR: f64 = 12.0 * 3600.0;
/// En vivo se va unos trozos por detrás, como YouTube: con el último a
/// medias, mpv se quedaría esperando.
const LIVE_BEHIND: u64 = 3;

/// Un directo con línea temporal propia, como en YouTube: desde su inicio
/// (o desde hace 12 horas) hasta el momento en vivo. YouTube numera sus
/// trozos desde 0 (el inicio) y dice cuál es el último en la cabecera
/// «X-Head-Seqnum». mpv lee una lista HLS abierta (EVENT) que empieza donde
/// se quiere ver y que un hilo va ampliando con los trozos nuevos; así la
/// posición avanza sin saltos (con la lista de YouTube, que se desliza,
/// rebotaba) y se puede ir hacia delante dentro de ella. Para ir más atrás
/// del inicio de la lista se vuelve a abrir desde ese punto.
pub struct Live {
    stop: Arc<AtomicBool>,
    head: Arc<AtomicU64>,
    ended: Arc<AtomicBool>,
    /// Primer trozo de la línea temporal (posición 0).
    first: u64,
    /// Primer trozo de la lista que lee mpv (su posición 0).
    window: u64,
    pub seconds: f64,
}

impl Live {
    /// Posición del momento en vivo.
    pub fn edge(&self) -> f64 {
        (self.head.load(Ordering::Relaxed) + 1 - self.first) as f64 * self.seconds
    }

    /// Lo más cerca del momento en vivo que se puede ver (ver `LIVE_BEHIND`).
    pub fn live_point(&self) -> f64 {
        (self.edge() - self.seconds * LIVE_BEHIND as f64).max(0.0)
    }

    /// Distancia al momento en vivo a partir de la cual ya no se está «en directo».
    pub fn margin(&self) -> f64 {
        self.seconds * (LIVE_BEHIND + 1) as f64 + 2.0
    }

    /// Posición en la línea temporal del inicio de la lista de mpv.
    pub fn offset(&self) -> f64 {
        (self.window - self.first) as f64 * self.seconds
    }

    /// El directo ha terminado (ya no salen trozos nuevos).
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Lo que dice YouTube del último trozo publicado de un directo.
enum Head {
    Seq(u64),
    /// El enlace ya no vale (caducan a las ~6 h) o el directo ya no existe.
    Refused,
    /// Sin red, o un fallo pasajero del servidor.
    Unreachable,
}

fn head_seq(url: &str) -> Head {
    let request = agent()
        .head(url)
        .config()
        .http_status_as_error(false)
        .build();
    let Ok(resp) = request.call() else {
        return Head::Unreachable;
    };
    // Aunque responda con un error, la cabecera suele venir.
    let seq = resp
        .headers()
        .get("x-head-seqnum")
        .and_then(|v| v.to_str().ok()?.trim().parse().ok());
    match seq {
        Some(n) => Head::Seq(n),
        None if resp.status().is_server_error() => Head::Unreachable,
        None => Head::Refused,
    }
}

/// Lista HLS de uno de los flujos de un directo.
struct LiveList {
    source: Source,
    path: std::path::PathBuf,
}

impl LiveList {
    /// Escribe la lista con los trozos `from..=last`; `ended`: no habrá más.
    /// Se genera entera cada vez en lugar de guardarla en memoria: en un
    /// directo largo son varios MB.
    fn write(&self, seconds: f64, from: u64, last: u64, ended: bool) -> Option<()> {
        let mut text = playlist_header(seconds, from, "EVENT");
        text.reserve((last + 1 - from) as usize * (self.source.url.len() + 32));
        push_segments(&mut text, &self.source.url, seconds, from..last + 1);
        if ended {
            text.push_str("#EXT-X-ENDLIST\n");
        }
        write_playlist(&self.path, &text)
    }

    /// Cambia el enlace caducado por otro (en toda la lista, para poder
    /// retroceder).
    fn renew(&mut self) -> bool {
        let Some(url) = self.source.renew.as_ref().and_then(|r| r(&self.source.url)) else {
            return false;
        };
        if !matches!(head_seq(&url), Head::Seq(_)) {
            return false;
        }
        self.source.url = url;
        true
    }
}

/// Prepara un directo (`video` y `audio`, sus formatos en trozos de
/// `seconds` segundos) para verlo desde `at` segundos de su línea temporal,
/// o en vivo. Devuelve las listas para mpv (vídeo y audio). Hace una
/// petición a YouTube: no llamarla en el hilo de la interfaz.
pub fn live(
    video: Source,
    audio: Option<Source>,
    seconds: f64,
    at: Option<f64>,
) -> Option<(Live, String, Option<String>)> {
    let seconds = if seconds > 0.0 { seconds } else { 5.0 };
    let Head::Seq(head) = head_seq(&video.url) else {
        return None;
    };
    let first = head.saturating_sub((DVR / seconds) as u64);
    let window = match at {
        Some(t) => (first + (t.max(0.0) / seconds) as u64).min(head.saturating_sub(1)),
        None => head.saturating_sub(LIVE_BEHIND).max(first),
    };
    let dir = create_playlist_dir()?;
    // Nombres propios: el hilo de la apertura anterior aún puede escribir las suyas.
    static OPENED: AtomicU64 = AtomicU64::new(0);
    let n = OPENED.fetch_add(1, Ordering::Relaxed);
    let mut lists: Vec<LiveList> = Vec::new();
    for (name, source) in [("video", Some(video)), ("audio", audio)] {
        let Some(source) = source else { continue };
        let list = LiveList {
            source,
            path: dir.join(format!("directo-{n}-{name}.m3u8")),
        };
        list.write(seconds, window, head, false)?;
        lists.push(list);
    }
    let paths: Vec<String> = lists
        .iter()
        .map(|l| l.path.to_string_lossy().into_owned())
        .collect();
    let live = Live {
        stop: Arc::new(AtomicBool::new(false)),
        head: Arc::new(AtomicU64::new(head)),
        ended: Arc::new(AtomicBool::new(false)),
        first,
        window,
        seconds,
    };
    let (stop, shared_head, ended) = (live.stop.clone(), live.head.clone(), live.ended.clone());
    std::thread::spawn(move || {
        let mut last = head;
        let mut changed = Instant::now();
        let mut renewed: Option<Instant> = None;
        // Sin trozos nuevos durante este tiempo: ha terminado.
        let quiet = Duration::from_secs_f64((seconds * 6.0).max(60.0));
        let write_all = |lists: &[LiveList], last: u64, end: bool| {
            for l in lists {
                let _ = l.write(seconds, window, last, end);
            }
        };
        loop {
            std::thread::sleep(Duration::from_secs_f64(seconds));
            if stop.load(Ordering::Relaxed) {
                for l in &lists {
                    let _ = std::fs::remove_file(&l.path);
                }
                return;
            }
            let state = head_seq(&lists[0].source.url);
            match state {
                Head::Seq(h) if h > last => {
                    last = h;
                    write_all(&lists, last, false);
                    shared_head.store(h, Ordering::Relaxed);
                    changed = Instant::now();
                }
                // Sin red no se sabe si sigue: se espera a que vuelva.
                Head::Unreachable => changed = Instant::now(),
                Head::Refused if renewed.is_none_or(|t| t.elapsed() > quiet) => {
                    renewed = Some(Instant::now());
                    if lists.iter_mut().all(LiveList::renew) {
                        crate::dbg_log("directo: enlaces caducados, se sigue con otros");
                        write_all(&lists, last, false);
                        changed = Instant::now();
                    }
                }
                _ if changed.elapsed() > quiet => {
                    write_all(&lists, last, true);
                    // Si lo que falla son los enlaces, la app vuelve a conectar.
                    ended.store(matches!(state, Head::Seq(_)), Ordering::Relaxed);
                    return;
                }
                _ => {}
            }
        }
    });
    let mut paths = paths.into_iter();
    Some((live, paths.next()?, paths.next()))
}

/// Borra las listas de trozos de esta instancia (al abrir otro vídeo y al
/// salir).
pub fn clear_playlists() {
    let _ = std::fs::remove_dir_all(playlist_dir());
}

impl Stream {
    fn new(source: Source) -> Self {
        Stream {
            source,
            pos: 0,
            end: 0,
            body: None,
            refused: false,
            mem: None,
            renewed: None,
            started: false,
            lost: false,
        }
    }

    /// YouTube rechaza a veces unos enlaces, también a mitad del vídeo: con
    /// otro del mismo formato se sigue en el mismo punto sin que se note.
    fn renew(&mut self) -> bool {
        let times = self
            .renewed
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(600))
            .map_or(0, |(n, _)| n);
        if times >= 3 {
            return false;
        }
        self.renewed = Some((times + 1, Instant::now()));
        let Some(url) = self.source.renew.as_ref().and_then(|r| r(&self.source.url)) else {
            return false;
        };
        crate::dbg_log("enlace rechazado: se sigue con otro");
        self.source.url = url;
        self.refused = false;
        self.body = None;
        true
    }

    fn open_chunk(&mut self) -> Result<(), String> {
        self.open_range(CHUNK)
    }

    /// Pide `len` bytes desde la posición actual.
    fn open_range(&mut self, len: u64) -> Result<(), String> {
        let end = match self.source.size {
            Some(size) => (self.pos + len).min(size),
            None => self.pos + len,
        };
        let mut req = agent()
            .get(&self.source.url)
            .header("Range", &format!("bytes={}-{}", self.pos, end - 1));
        for (k, v) in &self.source.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let t0 = std::time::Instant::now();
        let result = req.call();
        if crate::debug() {
            let itag = crate::util::url_param(&self.source.url, "itag").unwrap_or("?");
            let what = match &result {
                Ok(r) => r.status().as_u16().to_string(),
                Err(e) => e.to_string(),
            };
            crate::dbg_log(&format!(
                "trozo itag {itag} {}-{}: {what} en {} ms",
                self.pos,
                end - 1,
                t0.elapsed().as_millis()
            ));
        }
        let resp = result.map_err(|e| {
            if let ureq::Error::StatusCode(code) = e {
                if (400..500).contains(&code) && code != 416 {
                    self.refused = true;
                }
            }
            e.to_string()
        })?;
        if self.source.size.is_none() {
            // «Content-Range: bytes 0-999/12345»
            let total = resp
                .headers()
                .get("Content-Range")
                .and_then(|v| v.to_str().ok()?.rsplit('/').next()?.parse().ok());
            self.source.size = total;
        }
        self.end = self.source.size.map_or(end, |s| end.min(s));
        self.body = Some(resp.into_body().into_reader());
        Ok(())
    }

    /// Tras un fallo de red: espera un poco más cada vez. Devuelve si aún
    /// merece la pena insistir (ver `PATIENCE`).
    fn wait_retry(&self, failing: &mut Option<(Instant, u32)>, cancelled: &AtomicBool) -> bool {
        let (since, times) = failing.get_or_insert((Instant::now(), 0));
        *times += 1;
        let pause = Duration::from_millis(300 * (*times).min(7) as u64);
        let patience = if self.started {
            PATIENCE
        } else {
            PATIENCE_OPENING
        };
        if since.elapsed() + pause > patience {
            return false;
        }
        let until = Instant::now() + pause;
        while Instant::now() < until && !cancelled.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }

    /// Lee para mpv: bytes leídos, 0 al final o -1 si no hay manera de
    /// seguir (mpv lo toma por el final del vídeo, así que se avisa aparte).
    fn read(&mut self, buf: &mut [u8], cancelled: &AtomicBool) -> i64 {
        let n = self.read_some(buf, cancelled);
        if n > 0 {
            self.started = true;
        }
        let lost = n < 0 && !self.refused && !cancelled.load(Ordering::Relaxed);
        if lost != self.lost && (lost || n > 0) {
            self.lost = lost;
            crate::on_ui(move |st| st.stream_lost(lost));
        }
        n
    }

    fn read_some(&mut self, buf: &mut [u8], cancelled: &AtomicBool) -> i64 {
        let mut failing = None;
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return -1;
            }
            if self.source.size.is_some_and(|s| self.pos >= s) {
                return 0;
            }
            if let Some(rest) = self
                .mem
                .as_ref()
                .and_then(|m| m.get(self.pos as usize..))
                .filter(|r| !r.is_empty())
            {
                let n = buf.len().min(rest.len());
                buf[..n].copy_from_slice(&rest[..n]);
                self.pos += n as u64;
                return n as i64;
            }
            if self.refused {
                if self.renew() {
                    continue;
                }
                if !cancelled.load(Ordering::Relaxed) {
                    crate::on_ui(|st| st.stream_refused());
                }
                return -1;
            }
            if self.body.is_none() || self.pos >= self.end {
                if let Err(e) = self.open_chunk() {
                    // Rango fuera del archivo (tamaño desconocido): fin.
                    if e.contains("416") {
                        return 0;
                    }
                    if self.refused {
                        continue;
                    }
                    if !self.wait_retry(&mut failing, cancelled) {
                        eprintln!("yt-mpv: flujo de vídeo: {e}");
                        return -1;
                    }
                    continue;
                }
            }
            let want = buf.len().min((self.end - self.pos) as usize);
            match self.body.as_mut().unwrap().read(&mut buf[..want]) {
                Ok(n) if n > 0 => {
                    self.pos += n as u64;
                    return n as i64;
                }
                // El servidor cerró antes de tiempo: se pide el resto.
                _ => {
                    self.body = None;
                    if !self.wait_retry(&mut failing, cancelled) {
                        return -1;
                    }
                }
            }
        }
    }
}

/// Lo que recibe mpv: la cancelación va aparte porque llega desde otro hilo
/// mientras el de lectura usa el flujo.
struct Cookie {
    cancelled: AtomicBool,
    stream: Mutex<Stream>,
}

#[repr(C)]
struct StreamCbInfo {
    cookie: *mut c_void,
    read_fn: Option<unsafe extern "C" fn(*mut c_void, *mut c_char, u64) -> i64>,
    seek_fn: Option<unsafe extern "C" fn(*mut c_void, i64) -> i64>,
    size_fn: Option<unsafe extern "C" fn(*mut c_void) -> i64>,
    close_fn: Option<unsafe extern "C" fn(*mut c_void)>,
    cancel_fn: Option<unsafe extern "C" fn(*mut c_void)>,
}

type OpenFn = unsafe extern "C" fn(*mut c_void, *mut c_char, *mut StreamCbInfo) -> c_int;

#[link(name = "mpv")]
extern "C" {
    fn mpv_stream_cb_add_ro(
        ctx: *mut mpv_handle,
        protocol: *const c_char,
        user_data: *mut c_void,
        open_fn: OpenFn,
    ) -> c_int;
}

unsafe extern "C" fn open_cb(_: *mut c_void, uri: *mut c_char, info: *mut StreamCbInfo) -> c_int {
    let uri = CStr::from_ptr(uri).to_string_lossy();
    let id = uri
        .strip_prefix("ytc://")
        .and_then(|s| s.parse::<u64>().ok());
    let entry = id.and_then(|id| {
        SOURCES
            .lock()
            .unwrap()
            .get_mut(&id)
            .map(|e| (e.source.clone(), e.opened.take()))
    });
    let Some((source, opened)) = entry else {
        return MPV_ERROR_LOADING_FAILED;
    };
    // La conexión pedida al registrarlo (si llega a tiempo y no falló).
    let stream = opened
        .and_then(|rx| rx.recv_timeout(Duration::from_secs(8)).ok())
        .unwrap_or_else(|| Stream::new(source));
    let cookie = Box::new(Cookie {
        cancelled: AtomicBool::new(false),
        stream: Mutex::new(stream),
    });
    let info = &mut *info;
    info.cookie = Box::into_raw(cookie) as *mut c_void;
    info.read_fn = Some(read_cb);
    info.seek_fn = Some(seek_cb);
    info.size_fn = Some(size_cb);
    info.close_fn = Some(close_cb);
    info.cancel_fn = Some(cancel_cb);
    0
}

unsafe extern "C" fn read_cb(cookie: *mut c_void, buf: *mut c_char, n: u64) -> i64 {
    let c = &*(cookie as *const Cookie);
    let buf = std::slice::from_raw_parts_mut(buf as *mut u8, n as usize);
    c.stream.lock().unwrap().read(buf, &c.cancelled)
}

unsafe extern "C" fn seek_cb(cookie: *mut c_void, offset: i64) -> i64 {
    let c = &*(cookie as *const Cookie);
    let mut s = c.stream.lock().unwrap();
    if offset < 0 {
        return MPV_ERROR_GENERIC;
    }
    // Dentro del trozo ya pedido y poco más adelante: se descarta lo que
    // sobra en vez de abrir otra conexión.
    let offset = offset as u64;
    if s.body.is_some() && offset >= s.pos && offset < s.end && offset - s.pos <= 256 << 10 {
        let mut skip = offset - s.pos;
        let mut tmp = [0u8; 16384];
        while skip > 0 {
            let n = skip.min(tmp.len() as u64) as usize;
            match s.body.as_mut().unwrap().read(&mut tmp[..n]) {
                Ok(0) | Err(_) => {
                    s.body = None;
                    break;
                }
                Ok(r) => skip -= r as u64,
            }
        }
        if skip == 0 {
            s.pos = offset;
            return offset as i64;
        }
    }
    if offset != s.pos {
        s.body = None;
        s.pos = offset;
    }
    offset as i64
}

unsafe extern "C" fn size_cb(cookie: *mut c_void) -> i64 {
    let c = &*(cookie as *const Cookie);
    let mut s = c.stream.lock().unwrap();
    if s.source.size.is_none() && s.body.is_none() {
        let _ = s.open_chunk();
    }
    s.source.size.map_or(MPV_ERROR_UNSUPPORTED, |v| v as i64)
}

unsafe extern "C" fn close_cb(cookie: *mut c_void) {
    drop(Box::from_raw(cookie as *mut Cookie));
}

unsafe extern "C" fn cancel_cb(cookie: *mut c_void) {
    (*(cookie as *const Cookie))
        .cancelled
        .store(true, Ordering::Relaxed);
}

/// Da de alta el protocolo `ytc://` en mpv.
pub fn install(ctx: *mut mpv_handle) -> Result<(), String> {
    let rc = unsafe { mpv_stream_cb_add_ro(ctx, c"ytc".as_ptr(), std::ptr::null_mut(), open_cb) };
    if rc < 0 {
        return Err(crate::mpv::error_string(rc));
    }
    INSTALLED.store(true, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Servidor mínimo: `/viejo` rechaza lo que pase de `limit`; `/nuevo`, nada.
    fn serve(data: Arc<Vec<u8>>, limit: usize) -> u16 {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let (mut path, mut from, mut to) = (String::new(), 0, 0);
                for line in BufReader::new(conn.try_clone().unwrap())
                    .lines()
                    .map_while(Result::ok)
                    .take_while(|l| !l.is_empty())
                {
                    if let Some(p) = line.strip_prefix("GET ") {
                        path = p.split(' ').next().unwrap().to_string();
                    } else if let Some(r) = line.to_lowercase().strip_prefix("range: bytes=") {
                        let (a, b) = r.split_once('-').unwrap();
                        (from, to) = (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap());
                    }
                }
                if path == "/viejo" && from >= limit {
                    let _ = conn.write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                }
                let body = &data[from..(to + 1).min(data.len())];
                let head = format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = conn
                    .write_all(head.as_bytes())
                    .and_then(|_| conn.write_all(body));
            }
        });
        port
    }

    #[test]
    fn refused_link_renewed_midway() {
        let data: Arc<Vec<u8>> = Arc::new(
            (0..CHUNK as usize + 300_000)
                .map(|i| (i % 251) as u8)
                .collect(),
        );
        let port = serve(data.clone(), CHUNK as usize);
        let read_all = |renew: Option<Renew>| {
            let url = format!("http://127.0.0.1:{port}/viejo");
            let mut s = Stream::new(Source {
                url,
                headers: Vec::new(),
                size: Some(data.len() as u64),
                renew,
            });
            let (mut out, mut buf, cancelled) =
                (Vec::new(), vec![0; 1 << 16], AtomicBool::new(false));
            loop {
                match s.read(&mut buf, &cancelled) {
                    0 => return Some(out),
                    n if n < 0 => return None,
                    n => out.extend_from_slice(&buf[..n as usize]),
                }
            }
        };
        let good = format!("http://127.0.0.1:{port}/nuevo");
        assert!(
            read_all(Some(Arc::new(move |_| Some(good.clone())))).is_some_and(|out| out == **data)
        );
        // Sin enlace nuevo, o si también lo rechazan, falla en vez de repetir sin fin.
        assert!(read_all(None).is_none());
        assert!(read_all(Some(Arc::new(|old| Some(old.to_string())))).is_none());
    }

    /// Un corte de red de unos segundos a mitad del vídeo no lo termina.
    #[test]
    fn network_drop_midway() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for (i, mut conn) in listener.incoming().flatten().enumerate() {
                let lines = BufReader::new(conn.try_clone().unwrap())
                    .lines()
                    .map_while(Result::ok)
                    .take_while(|l| !l.is_empty());
                let range = lines
                    .filter_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("range: bytes=")
                            .map(str::to_string)
                    })
                    .last()
                    .unwrap();
                let from: usize = range.split('-').next().unwrap().parse().unwrap();
                // La primera respuesta se queda a medias y las cuatro siguientes no llegan.
                let (total, sent) = (1000 - from, if i == 0 { 400 } else { 1000 - from });
                if (1..5).contains(&i) {
                    continue;
                }
                let head = format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n");
                let _ = conn
                    .write_all(head.as_bytes())
                    .and_then(|_| conn.write_all(&vec![7; sent]));
            }
        });
        let mut s = Stream::new(Source {
            url: format!("http://127.0.0.1:{port}/"),
            headers: Vec::new(),
            size: Some(1000),
            renew: None,
        });
        let (mut total, mut buf, cancelled) = (0, vec![0; 256], AtomicBool::new(false));
        loop {
            match s.read(&mut buf, &cancelled) {
                0 => break,
                n => {
                    assert!(n > 0, "se ha dado por perdido a los {total} bytes");
                    total += n;
                }
            }
        }
        assert_eq!(total, 1000);
    }

    /// Los enlaces de un directo caducan mientras se ve: sigue con otros, y
    /// los trozos ya apuntados también pasan a los nuevos.
    #[test]
    fn live_links_renewed() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut old = 0;
            for mut conn in listener.incoming().flatten() {
                let first = BufReader::new(conn.try_clone().unwrap())
                    .lines()
                    .map_while(Result::ok)
                    .take_while(|l| !l.is_empty())
                    .next()
                    .unwrap();
                let reply = if first.contains("/nuevo") {
                    "200 OK\r\nX-Head-Seqnum: 20".to_string()
                } else {
                    old += 1;
                    if old <= 2 {
                        format!("200 OK\r\nX-Head-Seqnum: {}", 9 + old)
                    } else {
                        "403 Forbidden".into()
                    }
                };
                let _ = conn.write_all(
                    format!("HTTP/1.1 {reply}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                );
            }
        });
        let new = format!("http://127.0.0.1:{port}/nuevo?a=1");
        let renewed = new.clone();
        let video = Source {
            url: format!("http://127.0.0.1:{port}/viejo?a=1"),
            headers: Vec::new(),
            size: None,
            renew: Some(Arc::new(move |_| Some(renewed.clone()))),
        };
        let (live, path, audio) = live(video, None, 0.1, Some(0.0)).unwrap();
        assert!(audio.is_none());
        let deadline = Instant::now() + Duration::from_secs(5);
        let text = loop {
            let text = std::fs::read_to_string(&path).unwrap();
            if text.contains("sq=20\n") || Instant::now() > deadline {
                break text;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(!text.contains("/viejo") && !text.contains("ENDLIST") && !live.ended());
        for sq in 0..=20 {
            assert!(
                text.contains(&format!("{new}&sq={sq}\n")),
                "falta el trozo {sq}"
            );
        }
        drop(live);
    }

    /// YTMPV_TEST_URLS=<archivo con enlaces> cargo test stream -- --ignored --nocapture
    #[test]
    #[ignore]
    fn chunked_read() {
        use ureq::config::IpFamily;
        let urls = std::fs::read_to_string(std::env::var("YTMPV_TEST_URLS").unwrap()).unwrap();
        for (label, fam) in [
            ("cualquiera", IpFamily::Any),
            ("IPv4", IpFamily::Ipv4Only),
            ("IPv6", IpFamily::Ipv6Only),
        ] {
            let a: ureq::Agent = ureq::Agent::config_builder().ip_family(fam).build().into();
            let codes: Vec<String> = urls
                .lines()
                .map(
                    |u| match a.get(u).header("Range", "bytes=0-262143").call() {
                        Ok(r) => r.status().as_u16().to_string(),
                        Err(ureq::Error::StatusCode(c)) => c.to_string(),
                        Err(e) => format!("{e}").chars().take(20).collect(),
                    },
                )
                .collect();
            println!("{label}: {}", codes.join(" "));
        }
    }
}
