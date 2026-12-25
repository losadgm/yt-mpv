//! Integración con yt-dlp: detección de herramientas, extracción de formatos,
//! descargas con progreso e instalación/actualización de yt-dlp.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::i18n::{n, tr};
use crate::ids::SourceId;
use crate::util::home;

// ---------------------------------------------------------------------------
// Herramientas externas
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct Tools {
    pub ytdlp: Option<PathBuf>,
    pub ytdlp_version: Option<String>,
    /// Versión de un yt-dlp encontrado pero demasiado antiguo para YouTube
    /// (p. ej. el que instala apt en Ubuntu 24.04 / Mint 22: 2024.04.09).
    pub ytdlp_outdated: Option<String>,
    pub ffmpeg: bool,
    /// Sesión de cuenta por código, inyectada desde el composition root (aquí
    /// no se depende del módulo de la fuente). Se le pasa la fuente: cada una
    /// tiene su sesión.
    pub(crate) code_session: Option<fn(SourceId) -> bool>,
    pub(crate) code_bearer: Option<fn(SourceId) -> Option<String>>,
    /// Fuente a la que se refieren estas herramientas.
    pub source: SourceId,
    /// QuickJS que trae el paquete, para los vídeos que YouTube no da sin
    /// resolver sus retos de JavaScript (ver `JsMode`).
    pub qjs: Option<PathBuf>,
    /// Cookies de la cuenta de YouTube, si se ha iniciado sesión.
    pub cookies: Option<PathBuf>,
    /// Protección contra bloqueos, si está activada: el ejecutable que da los
    /// tokens y la carpeta del complemento de yt-dlp (ver `potoken`).
    pub antibot: Option<(PathBuf, PathBuf)>,
}

/// Cómo se pide un vídeo a YouTube, de más rápido a más completo. Sin
/// JavaScript yt-dlp usa clientes de YouTube que no lo necesitan: tarda la
/// mitad y da casi los mismos formatos. Si un vídeo falla así, se repite con
/// el QuickJS del paquete y, si pide iniciar sesión (edad, miembros…), con la
/// cuenta del usuario.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Default)]
pub enum Mode {
    #[default]
    Fast,
    Js,
    Account,
}

pub fn app_bin_dir() -> PathBuf {
    crate::util::app_data_dir().join("bin")
}

pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .chain([home().join(".local/bin")])
        .map(|d| d.join(name))
        .find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub type VersionCache = Option<(PathBuf, u64, String)>;

fn mtime_of(p: &Path) -> u64 {
    p.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// QuickJS incluido en el paquete (/usr/lib/yt-mpv/qjs) o compilado por
/// packaging/build-deb.sh en el árbol de desarrollo.
fn find_qjs() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    ["../lib/yt-mpv/qjs", "../quickjs/qjs", "../../quickjs/qjs"]
        .iter()
        .filter_map(|p| dir.join(p).canonicalize().ok())
        .find(|p| is_executable(p))
}

/// Las versiones anteriores a la 2025.11 ya no funcionan con YouTube.
fn works_with_youtube(version: &str) -> bool {
    version_at_least(version, (2025, 11))
}

/// La versión «A.B…» es al menos `min`.
fn version_at_least(version: &str, min: (u32, u32)) -> bool {
    let mut it = version.split('.').map(|x| x.parse::<u32>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0)) >= min
}

/// Localiza yt-dlp, ffmpeg y QuickJS. La versión de yt-dlp se toma de
/// la caché si el ejecutable no ha cambiado (arrancar yt-dlp cuesta ~0,5 s).
pub fn detect_tools(cache: &VersionCache, hooks: ToolHooks) -> Tools {
    let found = std::env::var_os("YTMPV_YTDLP")
        .map(PathBuf::from)
        .filter(|p| is_executable(p))
        .or_else(|| Some(app_bin_dir().join("yt-dlp")).filter(|p| is_executable(p)))
        .or_else(|| find_in_path("yt-dlp"));
    let version = found.as_deref().and_then(|p| match cache {
        Some((cp, mt, v)) if cp == p && *mt == mtime_of(p) => Some(v.clone()),
        _ => version_of(p),
    });
    // Una versión que YouTube rechaza no sirve: se trata como ausente.
    let usable = version.as_deref().is_some_and(works_with_youtube);
    let (ytdlp, ytdlp_version, ytdlp_outdated) = match (found, usable) {
        (Some(p), true) => (Some(p), version, None),
        (Some(_), false) => (
            None,
            None,
            Some(version.unwrap_or_else(|| t!("desconocida").into())),
        ),
        (None, _) => (None, None, None),
    };

    Tools {
        ytdlp,
        ytdlp_version,
        ytdlp_outdated,
        ffmpeg: find_in_path("ffmpeg").is_some(),
        qjs: find_qjs(),
        cookies: None,
        antibot: None,
        code_session: Some(hooks.code_session),
        code_bearer: Some(hooks.code_bearer),
        source: SourceId::default(),
    }
}

/// Enlaces al estado de la sesión por código, inyectados desde el composition
/// root para que este módulo no dependa del de la fuente.
#[derive(Clone, Copy)]
pub struct ToolHooks {
    pub code_session: fn(SourceId) -> bool,
    pub code_bearer: fn(SourceId) -> Option<String>,
}

impl Tools {
    pub fn version_cache(&self) -> VersionCache {
        let p = self.ytdlp.clone()?;
        let v = self.ytdlp_version.clone()?;
        Some((p.clone(), mtime_of(&p), v))
    }
}

fn version_of(bin: &Path) -> Option<String> {
    let out = Command::new(bin)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !v.is_empty()).then_some(v)
}

impl Tools {
    /// Opciones de yt-dlp (nombre sin «--» y valor) para ese modo. Desactivar
    /// JavaScript explícitamente evita además un Deno del sistema, más lento.
    pub fn mode_options(&self, mode: Mode) -> Vec<(&'static str, String)> {
        let mut o = match self.qjs.as_ref().filter(|_| mode >= Mode::Js) {
            Some(qjs) => vec![("js-runtimes", format!("quickjs:{}", qjs.display()))],
            None => vec![("no-js-runtimes", String::new())],
        };
        let mut youtube = Vec::new();
        if mode == Mode::Account {
            match &self.cookies {
                Some(c) => o.push(("cookies", c.display().to_string())),
                // La sesión por código sólo vale con el cliente de las teles
                // (el permiso se le pasa aparte, ver `session_bearer`).
                None => youtube.push("player_client=tv_downgraded"),
            }
        }
        // Sólo con JavaScript: los clientes sin él no usan tokens. Así el modo
        // rápido sigue igual de rápido, y éste se usa cuando YouTube bloquea
        // (ver `next_mode` y `first_mode`). Los subtítulos traducidos no los
        // arregla: con estos tokens YouTube los da vacíos.
        if let Some((bin, plugins)) = self.antibot.as_ref().filter(|_| mode >= Mode::Js) {
            youtube.push("fetch_pot=always");
            o.push(("plugin-dirs", plugins.display().to_string()));
            o.push((
                "extractor-args",
                format!("youtubepot-bgutilcli:cli_path={}", bin.display()),
            ));
        }
        if !youtube.is_empty() {
            o.push(("extractor-args", format!("youtube:{}", youtube.join(";"))));
        }
        if crate::net::ipv6() {
            o.push(("force-ipv6", String::new()));
        }
        o
    }

    /// Si hay una cuenta con la que reintentar (cookies o sesión por código).
    fn has_account(&self) -> bool {
        self.cookies.is_some() || self.code_session.is_some_and(|f| f(self.source))
    }

    /// Permiso de la sesión por código si `mode` usa la cuenta y no hay
    /// cookies. yt-dlp no lo admite como opción: se lo añade `worker.py`.
    /// Puede hacer una petición: no llamarla en el hilo de la interfaz.
    pub fn session_bearer(&self, mode: Mode) -> Option<String> {
        (mode == Mode::Account && self.cookies.is_none())
            .then_some(self.code_bearer)
            .flatten()
            .and_then(|f| f(self.source))
    }

    /// Siguiente modo a probar tras fallar con `mode` (None: no hay arreglo).
    ///
    /// La escalera y sus matices son LOS MISMOS que con texto crudo: cada
    /// variante aporta el fragmento equivalente (`raw_hint`), de modo que las
    /// listas (cuenta, no-relacionadas) siguen casando igual. Excepciones
    /// firmadas: los subtítulos degradados (S2) y Offline (sin red) no lanzan
    /// un reintento que va a fallar otra vez por lo mismo.
    pub fn next_mode(&self, url: &str, mode: Mode, fail: &crate::fail::Fail) -> Option<Mode> {
        use crate::fail::Fail;
        youtube_id(url)?;
        // Un fracaso de subtítulos no es del extractor ni de la sesión: cambiar
        // de modo repite la misma petición throttled. La degradación a
        // «sin subtítulos» vive en el conductor de descargas.
        if matches!(fail, Fail::Captions(_)) {
            return None;
        }
        // Bloqueo («no eres un robot», 403): con la protección, el token.
        let blocked = matches!(fail, Fail::Challenge);
        if mode == Mode::Fast && blocked && self.antibot.is_some() && self.qjs.is_some() {
            return Some(Mode::Js);
        }
        // B1 de la revisión: el texto del reto incluía «Sign in» — la cuenta
        // también podía arreglarlo tras el intento con JavaScript.
        if mode < Mode::Account
            && matches!(
                fail,
                Fail::Challenge
                    | Fail::SignIn
                    | Fail::Private
                    | Fail::MembersOnly
                    | Fail::AgeRestricted { .. }
            )
            && self.has_account()
        {
            return Some(Mode::Account);
        }
        // «No relacionados» estructurales: sin reintento por JavaScript.
        // (b)/(f) de la revisión: Unavailable y Spawn conservan SU salto antiguo
        // («Video unavailable» y el fallo de lanzamiento no estaban en la lista
        // textual); B2: la edad tampoco lo da (iba con «Sign in» en UNRELATED).
        let no_js = match fail {
            Fail::Offline
            | Fail::SignIn
            | Fail::Private
            | Fail::MembersOnly
            | Fail::NotSingleItem
            | Fail::Unsupported
            | Fail::HelperExit(_) => true,
            // La edad SOLO bloquea el salto si vino con «Sign in»; la no
            // disponibilidad SOLO si fue eliminado de verdad (máticos del viejo
            // UNRELATED que el test de paridad conserva).
            Fail::AgeRestricted { via_sign_in } => *via_sign_in,
            Fail::Unavailable { removed } => *removed,
            _ => false,
        };
        (mode == Mode::Fast && self.qjs.is_some() && !no_js).then_some(Mode::Js)
    }

    /// Opciones comunes de yt-dlp para ese modo.
    fn args(&self, mode: Mode) -> Vec<String> {
        let mut args: Vec<String> = ["--no-playlist", "--no-colors", "--no-warnings"]
            .map(String::from)
            .into();
        for (name, value) in self.mode_options(mode) {
            args.push(format!("--{name}"));
            if !value.is_empty() {
                args.push(value);
            }
        }
        args
    }

    fn command(&self, mode: Mode, bearer: Option<String>) -> Result<Command, String> {
        let bin = self.ytdlp.as_ref().ok_or(t!("yt-dlp no está instalado"))?;
        let mut cmd = match bearer {
            // yt-dlp normal, pero con la sesión por código (ver worker.py).
            Some(bearer) => {
                let mut c = worker_command(bin);
                c.arg("--run").env("YTMPV_BEARER", bearer);
                c
            }
            None => Command::new(bin),
        };
        cmd.stdin(Stdio::null());
        cmd.args(self.args(mode));
        Ok(cmd)
    }
}

// ---------------------------------------------------------------------------
// Información del vídeo
// ---------------------------------------------------------------------------

#[derive(Deserialize, Clone, Debug)]
pub struct Format {
    pub format_id: String,
    #[serde(default)]
    pub ext: Option<String>,
    #[serde(default)]
    pub vcodec: Option<String>,
    #[serde(default)]
    pub acodec: Option<String>,
    #[serde(default)]
    pub width: Option<f64>,
    #[serde(default)]
    pub height: Option<f64>,
    #[serde(default)]
    pub fps: Option<f64>,
    /// Rejilla de las hojas de un storyboard (ver `Storyboard`).
    #[serde(default)]
    pub rows: Option<u32>,
    #[serde(default)]
    pub columns: Option<u32>,
    #[serde(default)]
    pub tbr: Option<f64>,
    #[serde(default)]
    pub abr: Option<f64>,
    #[serde(default)]
    pub filesize: Option<f64>,
    #[serde(default)]
    pub filesize_approx: Option<f64>,
    #[serde(default)]
    pub format_note: Option<String>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub dynamic_range: Option<String>,
    /// Enlace directo del flujo y las cabeceras con que hay que pedirlo.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub http_headers: std::collections::HashMap<String, String>,
    /// Mayor en la pista de audio original de un vídeo con varios idiomas.
    #[serde(default)]
    pub language_preference: Option<f64>,
    /// Directos recién terminados: YouTube sólo los da en trozos (ver
    /// `Segments`).
    #[serde(default, rename = "fragments", deserialize_with = "segments")]
    pub segments: Option<Segments>,
    /// Duración de cada trozo, en segundos.
    #[serde(default)]
    pub target_duration: Option<f64>,
}

/// Un directo que acaba de terminar no es todavía un vídeo normal: YouTube lo
/// sirve en miles de trozos de ~2 s, cada uno un MP4 completo, numerados
/// («…&sq=N»). Basta con el enlace sin el número y cuántos hay.
#[derive(Clone, Debug)]
pub struct Segments {
    pub base: String,
    pub count: u32,
}

/// Lee la lista de trozos de yt-dlp quedándose sólo con el primero (con
/// miles de enlaces de ~1 KB, guardarlos todos ocuparía decenas de MB).
fn segments<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Segments>, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = Option<Segments>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("una lista de trozos")
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        // Directo en curso: yt-dlp no da la lista sino su generador, como texto.
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            #[derive(Deserialize)]
            struct First {
                #[serde(default)]
                url: Option<String>,
                #[serde(default)]
                fragment_count: Option<u32>,
            }
            let Some(first) = seq.next_element::<First>()? else {
                return Ok(None);
            };
            let mut n = 1;
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                n += 1;
            }
            let count = first.fragment_count.unwrap_or(0).max(n);
            let base = first
                .url
                .as_deref()
                .and_then(|u| u.rsplit_once("&sq="))
                .filter(|(_, sq)| *sq == "0");
            Ok(base.map(|(b, _)| Segments {
                base: b.to_string(),
                count,
            }))
        }
    }
    d.deserialize_any(Visitor)
}

fn real_codec(c: &Option<String>) -> Option<&str> {
    c.as_deref().filter(|c| *c != "none" && !c.is_empty())
}

impl Format {
    /// En trozos: un directo recién terminado (con su lista) o en curso
    /// (sólo el enlace base; ver `stream::live`).
    pub fn segmented(&self) -> bool {
        self.segments.is_some() || self.protocol.as_deref() == Some("http_dash_segments_generator")
    }
    pub fn is_storyboard(&self) -> bool {
        self.ext.as_deref() == Some("mhtml")
            || self
                .format_note
                .as_deref()
                .is_some_and(|n| n.contains("storyboard"))
    }
    pub fn has_video(&self) -> bool {
        match self.vcodec.as_deref() {
            Some("none") => false,
            Some(_) => true,
            None => self.height.is_some(),
        }
    }
    pub fn has_audio(&self) -> bool {
        match self.acodec.as_deref() {
            Some("none") => false,
            Some(_) => true,
            None => !self.has_video(),
        }
    }
    pub fn size(&self) -> Option<u64> {
        self.filesize
            .or(self.filesize_approx)
            .filter(|s| *s > 0.0)
            .map(|s| s as u64)
    }
    fn height_px(&self) -> Option<u32> {
        self.height.map(|h| h as u32).filter(|h| *h > 0)
    }
    /// Resolución como la nombra YouTube («1080p»): el lado menor, que en los
    /// vídeos verticales (Shorts) es el ancho.
    pub fn resolution(&self) -> Option<u32> {
        let h = self.height_px()?;
        Some(
            self.width
                .map(|w| w as u32)
                .filter(|w| *w > 0)
                .map_or(h, |w| w.min(h)),
        )
    }
    fn codec_short(c: &str) -> &str {
        let base = c.split('.').next().unwrap_or(c);
        match base {
            "avc1" | "avc3" => "H.264",
            "hev1" | "hvc1" => "H.265",
            "vp09" | "vp9" => "VP9",
            "av01" => "AV1",
            "mp4a" => "AAC",
            "opus" => t!("Opus"),
            "vorbis" => "Vorbis",
            "ec-3" => "E-AC3",
            "ac-3" => "AC3",
            other => other,
        }
    }

    /// Descripción legible de una fila de la lista de formatos.
    pub fn describe(&self) -> (String, String) {
        let ext = self.ext.clone().unwrap_or_default();
        let mut title = Vec::new();
        if self.has_video() {
            let res = match (self.width, self.height_px()) {
                (Some(w), Some(h)) => format!("{}×{}", w as u32, h),
                (_, Some(h)) => format!("{h}p"),
                _ => t!("vídeo").into(),
            };
            title.push(res);
            if let Some(fps) = self.fps.filter(|f| *f > 0.0) {
                title.push(format!("{} fps", fps.round() as u32));
            }
            if self.dynamic_range.as_deref().is_some_and(|d| d != "SDR") {
                title.push(self.dynamic_range.clone().unwrap());
            }
        } else {
            title.push(t!("Solo audio").into());
            if let Some(abr) = self.abr.or(self.tbr).filter(|b| *b > 0.0) {
                title.push(format!("{} kbps", abr.round() as u32));
            }
        }
        let mut detail = vec![ext.to_uppercase()];
        let codecs: Vec<&str> = [real_codec(&self.vcodec), real_codec(&self.acodec)]
            .into_iter()
            .flatten()
            .map(Self::codec_short)
            .collect();
        if !codecs.is_empty() {
            detail.push(codecs.join(" + "));
        }
        if self.has_video() && !self.has_audio() {
            detail.push(t!("sin audio").into());
        }
        if let Some(lang) = self
            .language
            .as_deref()
            .filter(|l| !l.is_empty() && !self.has_video())
        {
            detail.push(lang.to_string());
        }
        if self
            .format_note
            .as_deref()
            .is_some_and(|n| n.contains("DRC"))
        {
            detail.push("DRC".into());
        }
        if self
            .protocol
            .as_deref()
            .is_some_and(|p| p.starts_with("m3u8"))
        {
            detail.push("HLS".into());
        }
        if let Some(s) = self.size() {
            detail.push(human_size(s as f64))
        }
        detail.push(format!("id {}", self.format_id));
        (title.join(" · "), detail.join(" · "))
    }
}

#[derive(Deserialize, Clone, Debug, Default)]
pub struct VideoInfo {
    pub id: String,
    /// «video», «playlist», «url»…
    #[serde(rename = "_type", default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub uploader: Option<String>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub view_count: Option<f64>,
    #[serde(default)]
    pub upload_date: Option<String>,
    #[serde(default)]
    pub webpage_url: Option<String>,
    #[serde(default)]
    pub is_live: Option<bool>,
    #[serde(default)]
    pub formats: Vec<Format>,
    #[serde(default)]
    pub subtitles: std::collections::HashMap<String, Vec<SubFormat>>,
    #[serde(default)]
    pub automatic_captions: std::collections::HashMap<String, Vec<SubFormat>>,
    /// Idiomas a los que YouTube traduce los generados (código y nombre en
    /// inglés; ver `translation`).
    #[serde(default)]
    pub translation_langs: Vec<(String, String)>,
    /// Idioma original del vídeo, si YouTube lo indica.
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub chapters: Option<Vec<Chapter>>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Chapter {
    pub start_time: f64,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Deserialize, Clone, Debug, Default)]
pub struct SubFormat {
    #[serde(default)]
    pub ext: String,
    #[serde(default)]
    pub url: String,
    /// Nombre del idioma (en inglés).
    #[serde(default)]
    pub name: String,
}

/// Pista de subtítulos ofrecida al usuario.
#[derive(Clone, Debug, PartialEq)]
pub struct SubTrack {
    /// Clave de idioma de yt-dlp («es», «en-orig», «pt-BR»…).
    pub key: String,
    pub label: String,
    /// Texto corto para el botón del reproductor («ES», «EN auto»).
    pub short: String,
    /// Generados automáticamente por YouTube (o traducidos automáticamente).
    pub auto: bool,
    /// Traducción automática (YouTube la limita mucho más: ver `main`).
    pub translated: bool,
    pub url: String,
    pub ext: String,
}

impl SubTrack {
    /// Formato del archivo que se guarda (los generados se pasan a SRT).
    pub fn file_ext(&self) -> &str {
        if self.ext == "json3" {
            "srt"
        } else {
            &self.ext
        }
    }
}

pub fn lang_base(key: &str) -> String {
    key.split(['-', '_'])
        .next()
        .unwrap_or(key)
        .to_ascii_lowercase()
}

/// Tiempo de SRT («01:02:03,456») de `t` milisegundos.
fn srt_time(t: u64) -> String {
    format!(
        "{:02}:{:02}:{:02},{:03}",
        t / 3_600_000,
        t / 60_000 % 60,
        t / 1000 % 60,
        t % 1000
    )
}

/// Subtítulos generados de YouTube en SRT: cada frase sigue en pantalla
/// mientras aparece la siguiente, y mpv las apila. Se recorta el final de cada
/// una al inicio de la siguiente y se quitan las repetidas, para que se vea una
/// sola frase cada vez.
pub fn tidy_rolling_srt(srt: &str, lang: &str) -> String {
    fn ms(t: &str) -> Option<u64> {
        let (hms, milli) = t.trim().split_once(',')?;
        let mut it = hms.split(':').map(|x| x.parse::<u64>().ok());
        let (h, m, s) = (it.next()??, it.next()??, it.next()??);
        Some(((h * 60 + m) * 60 + s) * 1000 + milli.parse::<u64>().ok()?)
    }
    let mut cues: Vec<(u64, u64, String)> = Vec::new();
    for block in srt.replace("\r\n", "\n").split("\n\n") {
        let mut lines = block.lines().skip_while(|l| l.trim().is_empty());
        let _index = lines.next();
        let Some((a, b)) = lines.next().and_then(|t| t.split_once("-->")) else {
            continue;
        };
        let (Some(start), Some(end)) = (ms(a), ms(b)) else {
            continue;
        };
        let text = lines
            .map(|l| {
                glue_punctuation(
                    l.split_whitespace().map(|w| (0, w.to_string())).collect(),
                    lang,
                )
                .into_iter()
                .map(|w| w.1)
                .collect::<Vec<_>>()
                .join(" ")
            })
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() || cues.last().is_some_and(|c| c.2 == text) {
            continue;
        }
        cues.push((start, end, text));
    }
    for i in 0..cues.len().saturating_sub(1) {
        let next = cues[i + 1].0;
        if cues[i].1 > next && next > cues[i].0 {
            cues[i].1 = next;
        }
    }
    cues.iter()
        .enumerate()
        .map(|(i, (a, b, t))| format!("{}\n{} --> {}\n{}\n", i + 1, srt_time(*a), srt_time(*b), t))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Caracteres por línea de subtítulo.
const LINE: usize = 42;

/// El texto en dos líneas parejas si no cabe en una.
fn two_lines(text: &str) -> String {
    let middle = text.len() / 2;
    let cut = text
        .match_indices(' ')
        .map(|(p, _)| p)
        .min_by_key(|p| p.abs_diff(middle));
    match cut.filter(|_| text.chars().count() > LINE) {
        Some(p) => format!("{}\n{}", &text[..p], &text[p + 1..]),
        None => text.to_string(),
    }
}

/// Traduce un SRT con `translate` (recibe los textos y los devuelve
/// traducidos), sin cambiar los tiempos.
pub fn translate_srt(
    srt: &str,
    translate: impl FnOnce(&[String]) -> Result<Vec<String>, String>,
) -> Result<String, String> {
    let (heads, texts): (Vec<String>, Vec<String>) = srt
        .split("\n\n")
        .filter_map(|block| {
            let mut lines = block.trim_start().lines();
            let head = format!(
                "{}\n{}",
                lines.next()?,
                lines.next().filter(|l| l.contains("-->"))?
            );
            Some((head, lines.collect::<Vec<_>>().join(" ")))
        })
        .unzip();
    if texts.is_empty() {
        return Err(t!("subtítulos vacíos o no válidos").into());
    }
    let translated = translate(&texts)?;
    Ok(heads
        .iter()
        .zip(&translated)
        .map(|(h, t)| format!("{h}\n{}\n\n", two_lines(t.trim())))
        .collect())
}

/// Subtítulos generados de YouTube (formato json3, con el momento de cada
/// palabra) en SRT, como los haría una persona: una frase por subtítulo (las
/// muy largas, partidas por una coma o al llegar al máximo; sin puntuación,
/// por las pausas al hablar), en una o dos líneas, y en pantalla lo que se
/// tarda en leerla con margen, sin quedarse cuando la persona deja de hablar.
pub fn auto_captions_srt(json: &str, lang: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Doc {
        #[serde(default)]
        events: Vec<Event>,
    }
    #[derive(Deserialize)]
    struct Event {
        #[serde(rename = "tStartMs", default)]
        start: u64,
        #[serde(rename = "dDurationMs", default)]
        duration: Option<u64>,
        #[serde(default)]
        segs: Vec<Seg>,
    }
    #[derive(Deserialize)]
    struct Seg {
        #[serde(default)]
        utf8: String,
        #[serde(rename = "tOffsetMs")]
        offset: Option<u64>,
    }
    /// Caracteres por subtítulo (dos líneas).
    const MAX: usize = 2 * LINE;
    /// Silencio entre palabras que corta el subtítulo.
    const PAUSE: u64 = 1500;
    const CLAUSE: [&str; 22] = [
        "que", "y", "e", "o", "u", "pero", "porque", "sino", "cuando", "donde", "como", "para",
        "and", "but", "or", "so", "because", "that", "which", "when", "where", "while",
    ];
    let chars = |s: &str| s.chars().count();

    let doc: Doc = serde_json::from_str(json).ok()?;
    let events: Vec<&Event> = doc
        .events
        .iter()
        .filter(|e| e.segs.iter().any(|s| !s.utf8.trim().is_empty()))
        .collect();
    // Cada palabra con su momento. Las traducciones no lo traen por palabra:
    // se reparte el tiempo de la línea según su longitud.
    let mut words: Vec<(u64, String)> = Vec::new();
    for (i, e) in events.iter().enumerate() {
        let end = events
            .get(i + 1)
            .map_or(e.start + e.duration.unwrap_or(2000), |n| n.start)
            .max(e.start + 1);
        let times: Vec<u64> = e
            .segs
            .iter()
            .map(|s| e.start + s.offset.unwrap_or(0))
            .collect();
        for (k, seg) in e.segs.iter().enumerate() {
            let (from, to) = (
                times[k],
                times.get(k + 1).copied().unwrap_or(end).max(times[k]),
            );
            let text = seg.utf8.trim();
            let total = chars(text).max(1) as u64;
            let mut pos = 0;
            for word in text.split_whitespace() {
                let at = text[pos..].find(word).map_or(pos, |p| pos + p);
                let before = chars(&text[..at]) as u64;
                words.push((from + (to - from) * before / total, word.to_string()));
                pos = at + word.len();
            }
        }
    }

    let words = glue_punctuation(words, lang);

    // Frases: hasta un punto (o similar) o una pausa al hablar.
    let mut sentences: Vec<Vec<(u64, String)>> = Vec::new();
    let mut cur: Vec<(u64, String)> = Vec::new();
    for (i, w) in words.iter().enumerate() {
        cur.push(w.clone());
        let sentence = w.1.ends_with(['.', '?', '!', '…', '。', '？', '！']);
        let pause = words
            .get(i + 1)
            .is_none_or(|n| n.0.saturating_sub(w.0) > PAUSE);
        if sentence || pause {
            sentences.push(std::mem::take(&mut cur));
        }
    }
    // Las largas, en trozos parejos que quepan en dos líneas, mejor tras una
    // coma (lo que menos cuesta: huecos al cuadrado y cortes sin coma).
    let mut cues: Vec<Vec<(u64, String)>> = Vec::new();
    for sentence in sentences {
        let m = sentence.len();
        let mut lens = vec![0usize; m + 1];
        for (k, w) in sentence.iter().enumerate() {
            lens[k + 1] = lens[k] + chars(&w.1) + 1;
        }
        let mut best: Vec<(u64, usize)> = vec![(u64::MAX, 0); m + 1];
        best[0] = (0, 0);
        for j in 1..=m {
            for i in (0..j).rev() {
                let part = lens[j] - lens[i] - 1;
                if part > MAX && j > i + 1 {
                    break;
                }
                if best[i].0 == u64::MAX {
                    continue;
                }
                let gap = MAX.saturating_sub(part) as u64;
                let cut = match sentence.get(j) {
                    _ if sentence[j - 1].1.ends_with([',', ';', ':']) => 0,
                    // Antes de una palabra que empieza otra parte de la frase.
                    Some((_, next)) if CLAUSE.contains(&next.to_lowercase().as_str()) => 400,
                    Some(_) => 900,
                    None => 0,
                };
                let cost = best[i].0 + gap * gap + cut;
                if cost < best[j].0 {
                    best[j] = (cost, i);
                }
            }
        }
        let mut cuts = vec![m];
        while let Some(&j) = cuts.last().filter(|&&j| j > 0) {
            cuts.push(best[j].1);
        }
        cuts.reverse();
        for pair in cuts.windows(2) {
            cues.push(sentence[pair[0]..pair[1]].to_vec());
        }
    }

    let mut out = String::new();
    for (i, cue) in cues.iter().enumerate() {
        let (start, last) = (cue[0].0, cue[cue.len() - 1].0);
        let text = cue
            .iter()
            .map(|w| w.1.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let n = chars(&text) as u64;
        // Fin de la voz (la última palabra dura algo) y tiempo para leerlo:
        // unos 17 caracteres por segundo, más un margen.
        let spoken = last + (150 + 60 * chars(&cue[cue.len() - 1].1) as u64).min(900);
        let mut end = (spoken + 800).max(start + 1000 + 60 * n);
        if let Some(next) = cues.get(i + 1) {
            end = end.min(next[0].0);
        }
        let end = end.max(start + 1);
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            srt_time(start),
            srt_time(end),
            two_lines(&text)
        ));
    }
    (!out.is_empty()).then_some(out)
}

/// Los signos que YouTube manda como palabras sueltas («hola , ¿ qué tal ?»),
/// pegados a la palabra anterior o, los de apertura, a la siguiente
/// («hola, ¿qué tal?»). En francés, «; : ! ?» y las comillas llevan delante (o
/// detrás) un espacio fino que no se parte, como manda su ortografía.
fn glue_punctuation(words: Vec<(u64, String)>, lang: &str) -> Vec<(u64, String)> {
    const CLOSE: &[char] = &[
        ',', '.', ';', ':', '!', '?', '…', ')', ']', '}', '»', '”', '’', '%', '。', '，', '、',
        '？', '！', '：', '；', '؟', '،',
    ];
    const OPEN: &[char] = &['¿', '¡', '(', '[', '{', '«', '“', '‘'];
    const THIN: char = '\u{202F}';
    let french = lang_base(lang) == "fr";
    let mut out: Vec<(u64, String)> = Vec::with_capacity(words.len());
    let mut opening = String::new();
    for (t, w) in words {
        match out.last_mut() {
            Some(last) if opening.is_empty() && w.chars().all(|c| CLOSE.contains(&c)) => {
                if french && w.starts_with([';', ':', '!', '?', '»']) && !last.1.ends_with(THIN) {
                    last.1.push(THIN);
                }
                last.1.push_str(&w);
            }
            _ if w.chars().all(|c| OPEN.contains(&c)) => {
                opening.push_str(&w);
                if french && w.ends_with('«') {
                    opening.push(THIN);
                }
            }
            _ => out.push((t, std::mem::take(&mut opening) + &w)),
        }
    }
    if !opening.is_empty() {
        out.push((
            out.last().map_or(0, |w| w.0),
            opening.trim_end_matches(THIN).to_string(),
        ));
    }
    out
}

/// Nombre en español de un código de idioma («pt-BR» → «Portugués (Brasil)»).
pub fn language_name(key: &str) -> String {
    const NAMES: [(&str, &str); 34] = [
        ("es", n("Español")),
        ("en", n("Inglés")),
        ("fr", n("Francés")),
        ("de", n("Alemán")),
        ("it", n("Italiano")),
        ("pt", n("Portugués")),
        ("ca", n("Catalán")),
        ("gl", n("Gallego")),
        ("eu", n("Euskera")),
        ("ja", n("Japonés")),
        ("ko", n("Coreano")),
        ("zh", n("Chino")),
        ("ru", n("Ruso")),
        ("ar", n("Árabe")),
        ("nl", n("Neerlandés")),
        ("pl", n("Polaco")),
        ("tr", n("Turco")),
        ("sv", n("Sueco")),
        ("no", n("Noruego")),
        ("da", n("Danés")),
        ("fi", n("Finés")),
        ("el", n("Griego")),
        ("he", n("Hebreo")),
        ("iw", n("Hebreo")),
        ("hi", n("Hindi")),
        ("id", n("Indonesio")),
        ("uk", n("Ucraniano")),
        ("cs", n("Checo")),
        ("ro", n("Rumano")),
        ("hu", n("Húngaro")),
        ("vi", n("Vietnamita")),
        ("th", n("Tailandés")),
        ("fil", n("Filipino")),
        ("ms", n("Malayo")),
    ];
    const REGIONS: [(&str, &str); 12] = [
        ("419", n("Latinoamérica")),
        ("ES", n("España")),
        ("MX", n("México")),
        ("BR", n("Brasil")),
        ("PT", n("Portugal")),
        ("GB", n("Reino Unido")),
        ("US", n("EE. UU.")),
        ("CA", n("Canadá")),
        ("AR", n("Argentina")),
        ("Hans", n("simplificado")),
        ("Hant", n("tradicional")),
        ("TW", n("Taiwán")),
    ];
    let base = lang_base(key);
    let name = NAMES
        .iter()
        .find(|(c, _)| *c == base)
        .map(|x| tr(x.1).to_string())
        .unwrap_or_else(|| key.to_string());
    let region = key
        .split(['-', '_'])
        .nth(1)
        .filter(|r| *r != "orig" && !r.eq_ignore_ascii_case(&base));
    match region {
        Some(r) => {
            let r = REGIONS
                .iter()
                .find(|(c, _)| *c == r)
                .map(|x| tr(x.1))
                .unwrap_or(r);
            format!("{name} ({r})")
        }
        None => name,
    }
}

/// Nombre de un idioma en ese idioma («de» → «Deutsch»): para la lista de
/// traducciones, que tiene más de 100.
pub fn language_endonym(key: &str) -> String {
    const NAMES: [(&str, &str); 126] = [
        ("af", "Afrikaans"),
        ("ak", "Akan"),
        ("sq", "Shqip"),
        ("am", "አማርኛ"),
        ("ar", "العربية"),
        ("hy", "Հայերեն"),
        ("as", "অসমীয়া"),
        ("ay", "Aymar aru"),
        ("az", "Azərbaycan"),
        ("bn", "বাংলা"),
        ("eu", "Euskara"),
        ("be", "Беларуская"),
        ("bho", "भोजपुरी"),
        ("bs", "Bosanski"),
        ("bg", "Български"),
        ("my", "မြန်မာ"),
        ("ca", "Català"),
        ("ceb", "Cebuano"),
        ("zh-Hans", "中文（简体）"),
        ("zh-Hant", "中文（繁體）"),
        ("co", "Corsu"),
        ("hr", "Hrvatski"),
        ("cs", "Čeština"),
        ("da", "Dansk"),
        ("dv", "ދިވެހި"),
        ("nl", "Nederlands"),
        ("en", "English"),
        ("eo", "Esperanto"),
        ("et", "Eesti"),
        ("ee", "Eʋegbe"),
        ("fil", "Filipino"),
        ("fi", "Suomi"),
        ("fr", "Français"),
        ("gl", "Galego"),
        ("lg", "Luganda"),
        ("ka", "ქართული"),
        ("de", "Deutsch"),
        ("el", "Ελληνικά"),
        ("gn", "Avañeʼẽ"),
        ("gu", "ગુજરાતી"),
        ("ht", "Kreyòl ayisyen"),
        ("ha", "Hausa"),
        ("haw", "ʻŌlelo Hawaiʻi"),
        ("iw", "עברית"),
        ("he", "עברית"),
        ("hi", "हिन्दी"),
        ("hmn", "Hmoob"),
        ("hu", "Magyar"),
        ("is", "Íslenska"),
        ("ig", "Igbo"),
        ("id", "Bahasa Indonesia"),
        ("ga", "Gaeilge"),
        ("it", "Italiano"),
        ("ja", "日本語"),
        ("jv", "Basa Jawa"),
        ("kn", "ಕನ್ನಡ"),
        ("kk", "Қазақ"),
        ("km", "ខ្មែរ"),
        ("rw", "Kinyarwanda"),
        ("ko", "한국어"),
        ("kri", "Krio"),
        ("ku", "Kurdî"),
        ("ky", "Кыргызча"),
        ("lo", "ລາວ"),
        ("la", "Latina"),
        ("lv", "Latviešu"),
        ("ln", "Lingála"),
        ("lt", "Lietuvių"),
        ("lb", "Lëtzebuergesch"),
        ("mk", "Македонски"),
        ("mg", "Malagasy"),
        ("ms", "Bahasa Melayu"),
        ("ml", "മലയാളം"),
        ("mt", "Malti"),
        ("mi", "Māori"),
        ("mr", "मराठी"),
        ("mn", "Монгол"),
        ("ne", "नेपाली"),
        ("nso", "Sesotho sa Leboa"),
        ("no", "Norsk"),
        ("ny", "Chichewa"),
        ("or", "ଓଡ଼ିଆ"),
        ("om", "Oromoo"),
        ("ps", "پښتو"),
        ("fa", "فارسی"),
        ("pl", "Polski"),
        ("pt", "Português"),
        ("pa", "ਪੰਜਾਬੀ"),
        ("qu", "Runasimi"),
        ("ro", "Română"),
        ("ru", "Русский"),
        ("sm", "Gagana Samoa"),
        ("sa", "संस्कृतम्"),
        ("gd", "Gàidhlig"),
        ("sr", "Српски"),
        ("sn", "chiShona"),
        ("sd", "سنڌي"),
        ("si", "සිංහල"),
        ("sk", "Slovenčina"),
        ("sl", "Slovenščina"),
        ("so", "Soomaali"),
        ("st", "Sesotho"),
        ("es", "Español"),
        ("su", "Basa Sunda"),
        ("sw", "Kiswahili"),
        ("sv", "Svenska"),
        ("tg", "Тоҷикӣ"),
        ("ta", "தமிழ்"),
        ("tt", "Татар"),
        ("te", "తెలుగు"),
        ("th", "ไทย"),
        ("ti", "ትግርኛ"),
        ("ts", "Xitsonga"),
        ("tr", "Türkçe"),
        ("tk", "Türkmen"),
        ("uk", "Українська"),
        ("ur", "اردو"),
        ("ug", "ئۇيغۇرچە"),
        ("uz", "Oʻzbek"),
        ("vi", "Tiếng Việt"),
        ("cy", "Cymraeg"),
        ("fy", "Frysk"),
        ("xh", "isiXhosa"),
        ("yi", "ייִדיש"),
        ("yo", "Yorùbá"),
        ("zu", "isiZulu"),
    ];
    NAMES
        .iter()
        .find(|(c, _)| *c == key)
        .or_else(|| NAMES.iter().find(|(c, _)| *c == lang_base(key)))
        .map_or_else(|| key.to_string(), |x| x.1.to_string())
}

/// Altura máxima de la calidad automática.
pub fn auto_height(light: bool) -> u32 {
    if light {
        720
    } else {
        1080
    }
}

/// Vistas previas de la barra de reproducción: YouTube da hojas JPEG con
/// rejillas de fotogramas («storyboards», formatos `sb0`… de yt-dlp).
#[derive(Clone, Debug, PartialEq)]
pub struct Storyboard {
    /// Enlace de cada hoja, con «$M» en lugar de su número.
    url: String,
    pub width: u32,
    pub height: u32,
    columns: u32,
    rows: u32,
    /// Segundos entre fotogramas.
    interval: f64,
    frames: u32,
}

impl Storyboard {
    /// Número de hoja y posición (x, y) en ella del fotograma de ese segundo.
    pub fn locate(&self, secs: f64) -> (u32, u32, u32) {
        let frame = ((secs.max(0.0) / self.interval) as u32).min(self.frames - 1);
        let per_sheet = self.columns * self.rows;
        let i = frame % per_sheet;
        (
            frame / per_sheet,
            i % self.columns * self.width,
            i / self.columns * self.height,
        )
    }

    pub fn sheet_url(&self, sheet: u32) -> String {
        self.url.replace("$M", &sheet.to_string())
    }
}

impl VideoInfo {
    /// Las vistas previas de la barra, en el tamaño más cercano a 160×90 por
    /// encima (nítidas sin pesar). Los directos no las tienen.
    pub fn storyboard(&self) -> Option<Storyboard> {
        let duration = self
            .duration
            .filter(|d| *d > 0.0 && self.is_live != Some(true))?;
        let boards = self
            .formats
            .iter()
            .filter(|f| f.is_storyboard())
            .filter_map(|f| {
                let url = f.url.as_deref().filter(|u| u.contains("$M"))?;
                let (columns, rows) = (f.columns.filter(|c| *c > 0)?, f.rows.filter(|r| *r > 0)?);
                let fps = f.fps.filter(|f| *f > 0.0)?;
                Some(Storyboard {
                    url: url.to_string(),
                    width: f.width? as u32,
                    height: f.height? as u32,
                    columns,
                    rows,
                    interval: 1.0 / fps,
                    frames: (fps * duration).round().max(1.0) as u32,
                })
            });
        boards.min_by_key(|s| {
            if s.width >= 160 {
                s.width
            } else {
                u32::MAX - s.width
            }
        })
    }

    /// Formatos útiles (sin miniaturas tipo storyboard), de mejor a peor.
    pub fn useful_formats(&self) -> Vec<Format> {
        let mut v: Vec<Format> = self
            .formats
            .iter()
            .filter(|f| !f.is_storyboard())
            .cloned()
            .collect();
        v.sort_by(|a, b| {
            let key = |f: &Format| {
                (
                    f.has_video() as u8,
                    f.resolution().unwrap_or(0),
                    f.fps.unwrap_or(0.0) as u32,
                    f.has_audio() as u8,
                    f.tbr.or(f.abr).unwrap_or(0.0) as u64,
                )
            };
            key(b).cmp(&key(a))
        });
        v
    }

    /// Flujos para reproducir: vídeo (o vídeo con audio) y audio. `height`:
    /// 0 automática, -1 sólo audio, otro valor el máximo. `light`: equipo
    /// lento (H.264, que cualquier GPU decodifica y cuesta poco por software,
    /// hasta 30 fps). None si no hay enlaces directos.
    pub fn playback(&self, height: i32, light: bool) -> Option<(Option<&Format>, Option<&Format>)> {
        // En trozos (directos), sólo MP4: cada trozo es un archivo completo y
        // pegados uno tras otro sólo forman un flujo válido en MP4; en WebM
        // (Opus, VP9) el lector se resincroniza en cada trozo y la imagen da
        // saltos.
        let segmented = self.formats.iter().any(Format::segmented);
        let direct = |f: &&Format| {
            !f.is_storyboard()
                && if segmented {
                    f.segmented()
                        && (f.segments.is_some() || f.url.is_some())
                        && matches!(f.ext.as_deref(), Some("mp4" | "m4a"))
                } else {
                    f.url.is_some()
                        && matches!(f.protocol.as_deref(), None | Some("https") | Some("http"))
                }
        };
        let audio = self
            .formats
            .iter()
            .filter(direct)
            .filter(|f| f.has_audio() && !f.has_video())
            .max_by_key(|f| {
                let opus = f.acodec.as_deref().is_some_and(|c| c.starts_with("opus")) as u8;
                (
                    (f.language_preference.unwrap_or(-1.0) as i64),
                    opus,
                    f.abr.or(f.tbr).unwrap_or(0.0) as u64,
                )
            });
        if height < 0 {
            return audio.map(|a| (None, Some(a)));
        }
        let limit = if height > 0 {
            height as u32
        } else {
            auto_height(light)
        };
        // VP9 da más calidad por bit y casi todas las GPU desde 2016 lo
        // decodifican; AV1 sólo si no hay otro (muy pesado por software). El
        // HDR, sólo si no hay SDR: en equipos antiguos no se puede mostrar.
        fn codec_rank(f: &Format, light: bool) -> u8 {
            match f
                .vcodec
                .as_deref()
                .unwrap_or("")
                .split('.')
                .next()
                .unwrap_or("")
            {
                "avc1" | "avc3" => 2 + light as u8,
                "vp09" | "vp9" => 3 - light as u8,
                "av01" => 0,
                _ => 1,
            }
        }
        fn pick(candidates: Vec<&Format>, limit: u32, light: bool) -> Option<&Format> {
            let sdr: Vec<&Format> = candidates
                .iter()
                .copied()
                .filter(|f| f.dynamic_range.as_deref().is_none_or(|d| d == "SDR"))
                .collect();
            let pool = if sdr.is_empty() { candidates } else { sdr };
            let fits: Vec<&Format> = pool
                .iter()
                .copied()
                .filter(|f| f.resolution().is_some_and(|r| r <= limit))
                .collect();
            if fits.is_empty() {
                return pool
                    .into_iter()
                    .min_by_key(|f| f.resolution().unwrap_or(u32::MAX));
            }
            fits.into_iter().max_by_key(|f| {
                let fps = f.fps.unwrap_or(30.0);
                (
                    f.resolution().unwrap_or(0),
                    !(light && fps > 31.0),
                    codec_rank(f, light),
                    fps as u32,
                    f.tbr.unwrap_or(0.0) as u64,
                )
            })
        }
        let video_only: Vec<&Format> = self
            .formats
            .iter()
            .filter(direct)
            .filter(|f| f.has_video() && !f.has_audio())
            .collect();
        match (pick(video_only, limit, light), audio) {
            (Some(v), Some(a)) => Some((Some(v), Some(a))),
            // Vídeos antiguos: sólo hay formatos con vídeo y audio juntos.
            _ => {
                let muxed: Vec<&Format> = self
                    .formats
                    .iter()
                    .filter(direct)
                    .filter(|f| f.has_video() && f.has_audio())
                    .collect();
                pick(muxed, limit, light).map(|m| (Some(m), None))
            }
        }
    }

    /// Alturas de vídeo disponibles (desc.) con su fps máximo.
    pub fn heights(&self) -> Vec<(u32, u32)> {
        let mut map = std::collections::BTreeMap::<u32, u32>::new();
        for f in self
            .formats
            .iter()
            .filter(|f| f.has_video() && !f.is_storyboard())
        {
            if let Some(h) = f.resolution() {
                let fps = f.fps.unwrap_or(0.0).round() as u32;
                let e = map.entry(h).or_insert(0);
                *e = (*e).max(fps);
            }
        }
        map.into_iter().rev().collect()
    }

    /// Subtítulos disponibles: los subidos por el autor, los generados
    /// automáticamente en el idioma original y su traducción automática al
    /// idioma del usuario (YouTube ofrece más de cien traducciones; el resto
    /// no se muestra).
    pub fn subtitle_tracks(&self, ui_lang: &str) -> Vec<SubTrack> {
        let pick = |fmts: &[SubFormat]| -> Option<(String, String)> {
            ["srt", "vtt"]
                .iter()
                .find_map(|e| fmts.iter().find(|f| f.ext == *e && !f.url.is_empty()))
                .or_else(|| fmts.iter().find(|f| !f.url.is_empty() && f.ext != "json3"))
                .map(|f| (f.url.clone(), f.ext.clone()))
        };
        let mut manual: Vec<SubTrack> = self
            .subtitles
            .iter()
            .filter(|(k, _)| k.as_str() != "live_chat")
            .filter_map(|(k, f)| {
                let (url, ext) = pick(f)?;
                Some(SubTrack {
                    key: k.clone(),
                    label: language_name(k),
                    short: lang_base(k).to_uppercase(),
                    auto: false,
                    translated: false,
                    url,
                    ext,
                })
            })
            .collect();
        let rank = |t: &SubTrack| {
            let b = lang_base(&t.key);
            (
                if b == ui_lang {
                    0
                } else if b == "en" {
                    1
                } else {
                    2
                },
                t.label.clone(),
            )
        };
        manual.sort_by_key(rank);

        let mut out = manual;
        let orig_key = self
            .automatic_captions
            .keys()
            .find(|k| k.ends_with("-orig"))
            .cloned()
            .or_else(|| {
                self.language
                    .clone()
                    .filter(|l| self.automatic_captions.contains_key(l))
            });
        let orig_base = orig_key.as_deref().map(lang_base);
        // Los generados, con el momento de cada palabra (ver `auto_captions_srt`).
        let pick_auto = |fmts: &[SubFormat]| -> Option<(String, String)> {
            fmts.iter()
                .find(|f| f.ext == "json3" && !f.url.is_empty())
                .map(|f| (f.url.clone(), f.ext.clone()))
                .or_else(|| pick(fmts))
        };
        if let Some(key) = &orig_key {
            if let Some((url, ext)) = pick_auto(&self.automatic_captions[key]) {
                let b = lang_base(key);
                out.push(SubTrack {
                    key: key.clone(),
                    label: t!("{} (generados automáticamente)", language_name(&b)),
                    short: format!("{} auto", b.to_uppercase()),
                    auto: true,
                    translated: false,
                    url,
                    ext,
                });
            }
        }
        let has_manual_ui = out.iter().any(|t| !t.auto && lang_base(&t.key) == ui_lang);
        if orig_base.is_some() && orig_base.as_deref() != Some(ui_lang) && !has_manual_ui {
            if let Some((url, ext)) = self
                .automatic_captions
                .get(ui_lang)
                .and_then(|f| pick_auto(f))
            {
                out.push(SubTrack {
                    key: ui_lang.to_string(),
                    label: t!("{} (traducción automática)", language_name(ui_lang)),
                    short: format!("{} auto", ui_lang.to_uppercase()),
                    auto: true,
                    translated: true,
                    url,
                    ext,
                });
            }
        }
        out
    }

    /// Los generados traducidos a `lang`: el enlace es el de los originales
    /// con «tlang» (así no hace falta guardar los ~150).
    pub fn translation(&self, lang: &str) -> Option<SubTrack> {
        if !self.translation_langs.iter().any(|l| l.0 == lang) {
            return None;
        }
        let orig = self
            .automatic_captions
            .iter()
            .find(|(k, _)| k.ends_with("-orig"))?;
        let f = orig
            .1
            .iter()
            .find(|f| f.ext == "json3" && !f.url.is_empty())?;
        let url = match crate::util::url_param(&f.url, "tlang") {
            Some(old) => f
                .url
                .replacen(&format!("tlang={old}"), &format!("tlang={lang}"), 1),
            None => format!("{}&tlang={lang}", f.url),
        };
        Some(SubTrack {
            key: lang.to_string(),
            label: t!("{} (traducción automática)", language_name(lang)),
            short: format!("{} auto", lang_base(lang).to_uppercase()),
            auto: true,
            translated: true,
            url,
            ext: f.ext.clone(),
        })
    }

    pub fn author(&self) -> String {
        self.channel
            .clone()
            .or_else(|| self.uploader.clone())
            .unwrap_or_default()
    }
}

pub fn quality_label(height: u32, fps: u32) -> String {
    let name = match height {
        h if h >= 4320 => " (8K)",
        h if h >= 2160 => " (4K)",
        h if h >= 1440 => " (2K)",
        h if h >= 1080 => " (Full HD)",
        h if h >= 720 => " (HD)",
        _ => "",
    };
    if fps > 30 {
        format!("{height}p{fps}{name}")
    } else {
        format!("{height}p{name}")
    }
}

/// Extrae la información del vídeo (bloqueante; llamar desde otro hilo) e
/// indica el modo que ha hecho falta. La reproducción y el panel de descargas
/// comparten el resultado, que además puede estar ya pedido de antemano
/// (`prefetch`).
pub fn fetch_info(tools: &Tools, url: &str) -> Result<(VideoInfo, Mode), crate::fail::Fail> {
    if let Some(hit) = cached_info(url) {
        return Ok(hit);
    }
    *OPENING.0.lock().unwrap() += 1;
    let result = fetch_info_uncached(tools, url);
    *OPENING.0.lock().unwrap() -= 1;
    OPENING.1.notify_all();
    if let Ok((info, mode)) = &result {
        store_info(url, info, *mode);
    }
    result
}

/// Otro enlace del formato `id`, cuando YouTube rechaza el que había. El
/// vídeo y el audio suelen caer a la vez: el segundo aprovecha lo que ha
/// pedido el primero.
pub fn renewed_link(tools: &Tools, url: &str, id: &str, refused: &str) -> Option<String> {
    let _turn = crate::source_rt::primary()
        .turn_fetch
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let find = |info: &VideoInfo| {
        info.formats
            .iter()
            .find(|f| f.format_id == id)?
            .url
            .clone()
            .filter(|u| u != refused)
    };
    let key = cache_key(url);
    let cached = INFO_CACHE
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.key == key && fresh(e))
        .and_then(|e| find(&e.info));
    if cached.is_some() {
        return cached;
    }
    forget_info(url);
    crate::source_rt::primary()
        .new_visit
        .store(true, Ordering::Relaxed);
    find(&fetch_info(tools, url).ok()?.0)
}

/// Vídeos abiertos cuya información se está pidiendo. Los que se preparan de
/// antemano esperan a que no haya ninguno: a la vez, el abierto tarda el doble.
static OPENING: (Mutex<u32>, Condvar) = (Mutex::new(0), Condvar::new());

/// Pide la información de un vídeo que el usuario probablemente va a abrir
/// (p. ej. al dejar el ratón sobre su tarjeta), para que empiece al momento.
pub fn prefetch(tools: &Tools, url: &str) {
    if !has_info(url) {
        prefetch_then(tools, url, |_| {});
    }
}

/// Como `prefetch`, y `then` recibe la información (desde otro hilo, o al
/// momento si ya la había).
pub fn prefetch_then(tools: &Tools, url: &str, then: impl FnOnce(VideoInfo) + Send + 'static) {
    if let Some((info, _)) = cached_info(url) {
        then(info);
        return;
    }
    if tools.ytdlp.is_none() || crate::net::offline() || youtube_id(url).is_none() {
        return;
    }
    // Sin cuenta fallaría, y cada intento hace que YouTube desconfíe más.
    if recent_bot_check() && !tools.has_account() {
        return;
    }
    // Sólo interesan las últimas pedidas (el puntero ya se fue de las
    // otras), y la más reciente va primero.
    type Job = (String, Box<dyn FnOnce(VideoInfo) + Send>);
    static PENDING: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
    {
        let mut pending = PENDING.lock().unwrap();
        pending.retain(|j| j.0 != url);
        pending.push_back((url.to_string(), Box::new(then)));
        while pending.len() > PREFETCH_MAX {
            pending.pop_front();
        }
    }
    let tools = tools.clone();
    std::thread::spawn(move || {
        // De una en una: YouTube desconfía de muchas a la vez.
        let _turn = crate::source_rt::primary()
            .turn_fetch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(
            OPENING
                .1
                .wait_while(OPENING.0.lock().unwrap(), |n| *n > 0)
                .unwrap(),
        );
        let Some((url, then)) = PENDING.lock().unwrap().pop_back() else {
            return;
        };
        if let Some((info, _)) = cached_info(&url) {
            then(info);
            return;
        }
        let mode = first_mode(&tools);
        match worker_extract(&tools, mode, &url) {
            Some(Ok(info)) if !info.heights().is_empty() => {
                store_info(&url, &info, mode);
                then(info);
            }
            Some(Err(e)) => note_error(&e),
            _ => {}
        }
    });
}

/// Vídeos esperando a que yt-dlp los prepare de antemano (los Shorts de
/// delante, el que está bajo el puntero…).
pub const PREFETCH_MAX: usize = 4;

// --- Comprobación de robots --------------------------------------------------

/// Cuando YouTube pide confirmar que no se es un robot, lo suele pedir un
/// rato para casi todo lo que se abra desde esa conexión.
const BOT_CHECK_TTL: Duration = Duration::from_secs(30 * 60);

// Última comprobación de robots y la VPN por la que se salía entonces
// (ver `vpn_name`).
// INSERVIBLE: vive en `source_rt`.

/// ¿Pide YouTube la comprobación de robots? Sólo para clasificar; el texto
/// crudo del ayudante no debe salir de este módulo.
fn is_bot_check(error: &str) -> bool {
    error.contains("not a bot")
}

/// Clasifica el texto crudo de una avería en [`Fail`].
///
/// ÚNICO punto del crate que casa sobre el texto del ayudante. Las variantes
/// sin mensaje concreto (`Other`) guardan el original dentro.
pub fn classify(raw: &str) -> crate::fail::Fail {
    use crate::fail::Fail;
    crate::dbg_log(&format!("clasificando: {raw}"));
    // Los registros vienen con histórico de reintentos: sólo la ÚLTIMA línea
    // ERROR habla de la avería real; una advertencia previa no la tapa.
    let linea = last_error(raw).unwrap_or_else(|| raw.to_string());
    let raw = linea.as_str();
    if crate::net::is_network_error(raw) {
        return Fail::Offline;
    }
    if let Some(kind) = caption_failure(raw) {
        return Fail::Captions(kind);
    }
    if is_bot_check(raw) {
        return Fail::Challenge;
    }
    if raw.contains("403") {
        return Fail::Forbidden(raw.trim().to_string());
    }
    if raw.contains("confirm your age") || raw.contains("inappropriate") {
        return Fail::AgeRestricted {
            via_sign_in: raw.contains("Sign in"),
        };
    }
    if raw.contains("Private video") {
        return Fail::Private;
    }
    if raw.contains("members") && raw.contains("channel") {
        return Fail::MembersOnly;
    }
    if [
        "Video unavailable",
        "This video is not available",
        "has been removed",
    ]
    .iter()
    .any(|t| raw.contains(t))
    {
        let removed = raw.contains("has been removed")
            || raw.contains("terminated")
            || raw.contains("copyright");
        return Fail::Unavailable { removed };
    }
    if raw.contains("Sign in") {
        return Fail::SignIn;
    }
    if raw.contains("Premieres") || raw.contains("live event") {
        return Fail::Unsupported;
    }
    if raw.contains("No space left") || raw.contains("ffmpeg") || raw.contains("Postprocessing") {
        return Fail::HelperExit(raw.trim().to_string());
    }
    Fail::Other(raw.trim().to_string())
}

/// Fracasos al bajar SUBTÍTULOS: nunca merecen perder el vídeo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionFailure {
    /// El servicio de subtítulos limita peticiones (HTTP 429).
    RateLimited,
    /// Otro fallo (404, timeout, formato…).
    Other,
}

/// Marca literal que yt-dlp pone al morir por los subtítulos.
const CAPTION_MARKER: &str = "Unable to download video subtitles";

/// Reconoce un fracaso por subtítulos y su clase. Sólo mira la ÚLTIMA línea:
/// un aviso previo de subtítulos no debe tapar un error fatal del medio.
pub fn caption_failure(error: &str) -> Option<CaptionFailure> {
    let line = error.lines().rev().find(|l| !l.trim().is_empty())?;
    if !line.contains(CAPTION_MARKER) {
        return None;
    }
    Some(if line.contains("HTTP Error 429") {
        CaptionFailure::RateLimited
    } else {
        CaptionFailure::Other
    })
}

/// Toma nota de las comprobaciones de robots. Mira la red: no llamarla en el
/// hilo de la interfaz.
fn note_error(error: &crate::fail::Fail) {
    if matches!(error, crate::fail::Fail::Challenge) {
        let vpn = vpn_name();
        *crate::source_rt::primary().bot_check.lock().unwrap() = Some((Instant::now(), vpn));
    }
}

/// VPN reconocida en la última comprobación de robots (para el contexto del
/// mensaje). La guarda [`note_error`]; la compone quien muestra.
pub fn challenge_vpn() -> Option<&'static str> {
    crate::source_rt::primary()
        .bot_check
        .lock()
        .unwrap()
        .and_then(|(_, vpn)| vpn)
}

fn recent_bot_check() -> bool {
    crate::source_rt::primary()
        .bot_check
        .lock()
        .unwrap()
        .is_some_and(|(t, _)| t.elapsed() < BOT_CHECK_TTL)
}

/// Primer modo a probar: si YouTube ha pedido hace poco la comprobación y
/// hay cuenta, directamente con ella (sin el intento que va a fallar).
fn first_mode(tools: &Tools) -> Mode {
    // YouTube suele seguir pidiéndolo un rato desde la misma conexión.
    if recent_bot_check() && tools.antibot.is_some() && tools.qjs.is_some() {
        Mode::Js
    } else if recent_bot_check() && tools.has_account() {
        Mode::Account
    } else {
        Mode::Fast
    }
}

fn fetch_info_uncached(tools: &Tools, url: &str) -> Result<(VideoInfo, Mode), crate::fail::Fail> {
    let mut mode = first_mode(tools);
    let mut result = fetch_info_with(tools, url, mode).map(|i| (i, mode));
    let mut retried_v4 = false;
    loop {
        // Sin formatos de vídeo: puede que con JavaScript sí los haya (el
        // siguiente modo). Igual de espera que con un error.
        let fail = match &result {
            Ok((info, _)) if !info.heights().is_empty() => return result,
            Ok(_) => crate::fail::Fail::NoFormats,
            Err(f) => f.clone(),
        };
        note_error(&fail);
        // Sin red por IPv6 (p. ej. al cambiar de red): se repite por IPv4.
        if !retried_v4 && matches!(fail, crate::fail::Fail::Offline) && crate::net::ipv6_failed() {
            retried_v4 = true;
            result = fetch_info_with(tools, url, mode).map(|i| (i, mode));
            continue;
        }
        let Some(next) = tools.next_mode(url, mode, &fail) else {
            return result;
        };
        mode = next;
        match fetch_info_with(tools, url, mode) {
            Ok(info) => result = Ok((info, mode)),
            Err(e) if result.is_err() => result = Err(e),
            Err(_) => {}
        }
    }
}

fn fetch_info_with(tools: &Tools, url: &str, mode: Mode) -> Result<VideoInfo, crate::fail::Fail> {
    if let Some(result) = worker_extract(tools, mode, url) {
        return result;
    }
    let mut cmd = tools
        .command(mode, tools.session_bearer(mode))
        .map_err(crate::fail::Fail::Spawn)?;
    cmd.arg("-J").args(EXTRACT_ARGS).args(["--", url]);
    let out = cmd
        .output()
        .map_err(|e| crate::fail::Fail::Spawn(e.to_string()))?;
    if !out.status.success() {
        let raw = last_error(&String::from_utf8_lossy(&out.stderr))
            .unwrap_or_else(|| out.status.to_string());
        return Err(classify(&raw));
    }
    let info = serde_json::from_slice::<VideoInfo>(&out.stdout)
        .map_err(|e| crate::fail::Fail::BadResponse(e.to_string()))?;
    check_kind(info)
}

/// Opciones para pedir la información de un vídeo. `--flat-playlist`: con un
/// enlace de lista o canal no extrae cada vídeo. `--live-from-start`: de los
/// directos, los trozos desde el inicio (ver `stream::live`) en vez de la
/// lista HLS de YouTube, que sólo tiene los últimos minutos.
const EXTRACT_ARGS: [&str; 2] = ["--flat-playlist", "--live-from-start"];

fn check_kind(mut info: VideoInfo) -> Result<VideoInfo, crate::fail::Fail> {
    if info.kind.as_deref().is_some_and(|k| k != "video") {
        return Err(crate::fail::Fail::NotSingleItem);
    }
    // Las traducciones automáticas a ~150 idiomas ocupan ~0,5 MB y sólo se
    // usan la original y la del idioma de la interfaz (ver `subtitle_tracks`).
    let (ui, language) = (crate::i18n::current(), info.language.clone());
    if info.translation_langs.is_empty() {
        info.translation_langs = info
            .automatic_captions
            .iter()
            .filter(|(k, _)| !k.ends_with("-orig"))
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.first()
                        .map(|f| f.name.clone())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| k.clone()),
                )
            })
            .collect();
        info.translation_langs.sort();
    }
    info.automatic_captions
        .retain(|k, _| k.ends_with("-orig") || Some(k) == language.as_ref() || *k == ui);
    Ok(info)
}

// --- Caché de información ----------------------------------------------------

/// Los enlaces de los flujos caducan a las ~6 h; los directos cambian antes.
const INFO_TTL: Duration = Duration::from_secs(20 * 60);
const LIVE_TTL: Duration = Duration::from_secs(60);
const INFO_CACHE_LEN: usize = 12;

struct CachedInfo {
    key: String,
    at: Instant,
    info: VideoInfo,
    mode: Mode,
}

static INFO_CACHE: Mutex<Vec<CachedInfo>> = Mutex::new(Vec::new());

/// Vigente: los enlaces de un directo cambian antes.
fn fresh(e: &CachedInfo) -> bool {
    e.at.elapsed()
        < if e.info.is_live == Some(true) {
            LIVE_TTL
        } else {
            INFO_TTL
        }
}

fn cache_key(url: &str) -> String {
    youtube_id(url).unwrap_or_else(|| url.to_string())
}

pub fn cached_info(url: &str) -> Option<(VideoInfo, Mode)> {
    let key = cache_key(url);
    let cache = INFO_CACHE.lock().unwrap();
    cache
        .iter()
        .find(|e| e.key == key && fresh(e))
        .map(|e| (e.info.clone(), e.mode))
}

/// Ya se tiene la información del vídeo (sin copiarla, como `cached_info`).
fn has_info(url: &str) -> bool {
    let key = cache_key(url);
    INFO_CACHE
        .lock()
        .unwrap()
        .iter()
        .any(|e| e.key == key && fresh(e))
}

/// Olvida la información de un vídeo (p. ej. YouTube ha rechazado sus enlaces).
pub fn forget_info(url: &str) {
    let key = cache_key(url);
    INFO_CACHE.lock().unwrap().retain(|e| e.key != key);
}

fn store_info(url: &str, info: &VideoInfo, mode: Mode) {
    let key = cache_key(url);
    let mut cache = INFO_CACHE.lock().unwrap();
    cache.retain(|e| e.key != key && fresh(e));
    if cache.len() >= INFO_CACHE_LEN {
        cache.remove(0);
    }
    cache.push(CachedInfo {
        key,
        at: Instant::now(),
        info: info.clone(),
        mode,
    });
}

// --- yt-dlp residente --------------------------------------------------------

/// Arrancar Python y cargar yt-dlp tarda más que extraer un vídeo (2,1 s por
/// vídeo frente a 0,9 s con el proceso ya en marcha). El proceso residente
/// ocupa ~60-90 MiB, así que se cierra tras un rato sin uso y se renueva cada
/// cierto número de vídeos. Atiende varias peticiones a la vez (casi todo es
/// esperar a la red): abrir un vídeo no hace cola tras los que se preparan.
const WORKER_IDLE: Duration = Duration::from_secs(180);
const WORKER_MAX_SERVED: u32 = 25;

/// Peticiones en marcha: la línea enviada (sin su número) y quién espera la
/// respuesta. None: el proceso ha terminado.
type Waiting = Arc<Mutex<Option<HashMap<u64, (String, Vec<Sender<Arc<str>>>)>>>>;

pub(crate) struct Worker {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    waiting: Waiting,
    /// Grupo del proceso; `None` cuando ya se cosechó (no se debe señalizar).
    group: Option<crate::proc::GroupId>,
    bin: PathBuf,
    /// Fecha del ejecutable: tras actualizar yt-dlp hay que cargarlo de nuevo.
    mtime: u64,
    served: u32,
    last_use: Instant,
    /// Jar de credenciales con el que se arrancó (relevo si cambia).
    jar: Option<PathBuf>,
}

impl Worker {
    pub(crate) fn jar_of(&self) -> Option<&Path> {
        self.jar.as_deref()
    }

    /// Grupo de proceso, para señalizarlo desde fuera (cosecha sin bloquear).
    pub(crate) fn grupo(&self) -> Option<crate::proc::GroupId> {
        self.group
    }

    /// El grupo ya se cosechó y se dio de baja: nadie debe volver a señalizarlo.
    pub(crate) fn olvidar_grupo(&mut self) {
        self.group = None;
    }

    /// Hijo, para sondear su salida (`try_wait`) sin esperar.
    pub(crate) fn hijo_mut(&mut self) -> &mut std::process::Child {
        &mut self.child
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.waiting
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|w| w.is_empty())
    }

    /// Envía una petición; si ya hay otra igual en marcha, se comparte su
    /// respuesta. None: el proceso ha terminado.
    fn send(&mut self, request: String) -> Option<Receiver<Arc<str>>> {
        use std::io::Write;
        let (tx, rx) = channel();
        self.last_use = Instant::now();
        let id = self.served as u64;
        {
            let mut waiting = self.waiting.lock().unwrap();
            let waiting = waiting.as_mut()?;
            if let Some((_, askers)) = waiting.values_mut().find(|w| w.0 == request) {
                askers.push(tx);
                return Some(rx);
            }
            waiting.insert(id, (request.clone(), vec![tx]));
        }
        self.served += 1;
        writeln!(self.stdin, "{id} {request}")
            .and_then(|_| self.stdin.flush())
            .ok()?;
        Some(rx)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Mata el grupo ANTES de esperar (un ayudante inactivo no moriría
        // solo). Al cerrar los descriptores del grupo, los lectores de stdout
        // reciben EOF y sus hilos terminan solos.
        if let Some(g) = self.group {
            let _ = crate::proc::kill_and_reap(g, &mut self.child);
        }
        let _ = self.child.try_wait();
    }
}

// YouTube ha rechazado enlaces: la siguiente petición estrena sesión (ver
// `visit` en worker.py).
// INSERVIBLES: NEW_VISIT y el hueco del ayudante viven en `source_rt`.

/// yt-dlp desde Python con los ajustes de `worker.py`.
fn worker_command(bin: &Path) -> Command {
    let mut c = Command::new("python3");
    c.arg("-c").arg(include_str!("worker.py")).arg(bin);
    c
}

/// Cierra el yt-dlp residente (al cambiar algo que lo configura, como la
/// protección contra bloqueos): la siguiente petición arranca otro.
pub fn restart_worker() {
    // Relevo de ESTA fuente: no toca el cierre global (de un solo sentido).
    let rt = crate::source_rt::primary();
    std::thread::spawn(move || {
        rt.retire_all();
    });
}

fn spawn_worker(bin: &Path, jar: Option<&Path>) -> Option<Worker> {
    let mut cmd = worker_command(bin);
    cmd.current_dir(crate::util::app_data_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Grupo propio (se inscribe en el registro de procesos para el barrido de
    // salida). Sin PDEATHSIG: depende del hilo lanzador, que puede ser efímero.
    cmd.process_group(0);
    let mut child = cmd.spawn().ok()?;
    let group = crate::proc::register(child.id() as i32);
    let stdin = child.stdin.take()?;
    let stdout = BufReader::new(child.stdout.take()?);
    let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
    let replies = waiting.clone();
    std::thread::spawn(move || {
        // Cada respuesta: el número de la petición y el resultado.
        for line in stdout.lines().map_while(Result::ok) {
            let Some((id, reply)) = line.split_once(' ') else {
                continue;
            };
            let asked = id
                .parse()
                .ok()
                .and_then(|id: u64| replies.lock().unwrap().as_mut()?.remove(&id));
            let reply: Arc<str> = reply.into();
            for tx in asked.into_iter().flat_map(|a| a.1) {
                let _ = tx.send(reply.clone());
            }
        }
        // Sin proceso: los que esperan dejan de hacerlo.
        *replies.lock().unwrap() = None;
    });
    // Un solo barrido para todos los huecos (idempotente).
    crate::source_rt::start_reaper(
        crate::source_rt::primary(),
        Duration::from_secs(20),
        WORKER_IDLE,
    );
    Some(Worker {
        child,
        stdin,
        waiting,
        group: Some(group),
        bin: bin.to_path_buf(),
        mtime: mtime_of(bin),
        served: 0,
        last_use: Instant::now(),
        jar: jar.map(Path::to_path_buf),
    })
}

/// Retira el ayudante residente en la salida normal: nada más lo cosecha y,
/// sin este paso, el barrido usaría toda la gracia de espera. El guarda del
/// WORKER se suelta ANTES de dejar caer al Worker (su Drop mata el grupo).
pub fn close_worker() {
    // Exit: cierre de un solo sentido; ocupado = en uso, lo cubre el registro
    // de procesos del barrido de salida (aquí nunca se bloquea).
    let rt = crate::source_rt::primary();
    // Huecos que el barrido pudo llevarse sin llegar a matarlos: cuentan como
    // pendientes aunque `drain_dying` los vea a cero.
    let pendientes = rt.close_all();
    let mut terco = rt.drain_dying(std::time::Duration::from_secs(3));
    if terco > 0 || pendientes > 0 {
        // Red de seguridad: mata todo grupo aún inscrito y vuelve a esperar.
        if crate::proc::kill_registered() > 0 {
            terco = rt.drain_dying(std::time::Duration::from_secs(2));
        }
    }
    // Tope de salida: un terco no puede retener al usuario.
    if terco > 0 {
        eprintln!("yt-mpv: {terco} ayudante(s) no terminaron; los cosecha el sistema");
    }
}

#[derive(Deserialize)]
struct WorkerReply {
    ok: bool,
    #[serde(default)]
    info: Option<VideoInfo>,
    #[serde(default)]
    error: Option<String>,
}

/// Extrae con el yt-dlp residente. None: no está disponible (p. ej. yt-dlp no
/// es un módulo de Python); entonces se usa la línea de órdenes.
fn worker_extract(
    tools: &Tools,
    mode: Mode,
    url: &str,
) -> Option<Result<VideoInfo, crate::fail::Fail>> {
    worker_extract_in(crate::source_rt::primary(), tools, mode, url)
}

/// Igual que [`worker_extract`] pero sobre el estado de la fuente dada.
fn worker_extract_in(
    rt: &'static crate::source_rt::Runtime<Worker>,
    tools: &Tools,
    mode: Mode,
    url: &str,
) -> Option<Result<VideoInfo, crate::fail::Fail>> {
    let bin = tools.ytdlp.clone()?;
    let mut args = tools.args(mode);
    args.extend(EXTRACT_ARGS.map(String::from));
    let lang = crate::i18n::current();
    let request = serde_json::json!({ "args": args, "url": url, "bearer": tools.session_bearer(mode), "lang": lang, "renew": crate::source_rt::primary().new_visit.swap(false, Ordering::Relaxed) }).to_string();
    let asked = Instant::now();
    let slot_ = rt.slot(crate::source_rt::SourceId::Primary);
    // Relevo por binario/fecha/agotamiento: se saca y se descarta antes.
    if let Some((mut viejo, _)) = slot_.try_take_if(|w, _, _| {
        w.bin != bin || w.mtime != mtime_of(&bin) || (w.served >= WORKER_MAX_SERVED && w.is_idle())
    }) {
        // Matar y encolar, no esperar: el extracto no debe pagar el `wait`.
        use crate::source_rt::Reapable as _;
        viejo.begin_kill();
        slot_.encolar_muerte(viejo);
    }
    let spawn =
        |jar: Option<&Path>| spawn_worker(&bin, jar).ok_or(crate::source_rt::RtError::Unavailable);
    // El jar vigente viaja al arranque: si cambia, el hueco releva solo.
    let jar = crate::creds::path(
        crate::source_rt::SourceId::Primary,
        crate::creds::Kind::CookieJar,
    );
    let jar = jar.exists().then_some(jar.as_path());
    let answer: Option<Receiver<Arc<str>>> = slot_
        .with(rt.closing_ref(), rt.now(), jar, spawn, |w| {
            // Ningún turno envuelve el hueco: el cerrojo se suelta ya.
            match w.send(request) {
                Some(rx) => crate::source_rt::Cycle::Clean(Some(rx)),
                None => crate::source_rt::Cycle::Broken(None),
            }
        })
        .ok()?;
    let answer = answer?;
    // Sin respuesta: ha muerto o no funciona.
    let reply: WorkerReply = serde_json::from_str(&answer.recv().ok()?).ok()?;
    crate::dbg_log(&format!(
        "yt-dlp ({mode:?}) {}: {} ms{}",
        youtube_id(url).unwrap_or_default(),
        asked.elapsed().as_millis(),
        if reply.ok { "" } else { ", con error" }
    ));
    Some(match (reply.ok, reply.info) {
        (true, Some(info)) => check_kind(info),
        (_, _) => {
            let e = reply
                .error
                .unwrap_or_else(|| t!("yt-dlp no devolvió información").into());
            Err(classify(&last_error(&e).unwrap_or(e)))
        }
    })
}

fn last_error(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .rev()
        .find(|l| l.starts_with("ERROR:"))
        .map(clean_error)
        .or_else(|| {
            stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim().to_string())
        })
}

pub fn clean_error(line: &str) -> String {
    let l = line.trim_start_matches("ERROR:").trim();
    // "[youtube] abc123: Video unavailable" -> "Video unavailable"
    let l = if l.starts_with('[') {
        l.split_once("] ").map(|x| x.1).unwrap_or(l)
    } else {
        l
    };
    let l = match l.split_once(": ") {
        Some((id, rest)) if !id.contains(' ') && id.len() <= 16 => rest,
        _ => l,
    };
    l.to_string()
}

/// VPN por la que sale el tráfico hacia YouTube, si se reconoce: YouTube
/// desconfía de sus direcciones, compartidas por muchos usuarios, y pide la
/// comprobación de robots mucho más a menudo. Se mira la ruta real (y no
/// sólo si existe la interfaz) por si se ha excluido YouTube de la VPN.
fn vpn_name() -> Option<&'static str> {
    use std::net::ToSocketAddrs;
    let addr = ("www.youtube.com", 443).to_socket_addrs().ok()?.next()?;
    let out = Command::new("ip")
        .args(["-o", "route", "get", &addr.ip().to_string()])
        .output()
        .ok()?;
    let route = String::from_utf8_lossy(&out.stdout);
    vpn_of_route(&route)
}

fn vpn_of_route(route: &str) -> Option<&'static str> {
    let dev = route
        .split_whitespace()
        .skip_while(|w| *w != "dev")
        .nth(1)?;
    if dev == "CloudflareWARP" {
        Some("Cloudflare WARP")
    } else if ["proton", "nordlynx", "mullvad", "wg", "tun"]
        .iter()
        .any(|p| dev.starts_with(p))
    {
        Some(t!("una VPN"))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Descargas
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Container {
    Mp4,
    Mkv,
    Webm,
}

pub const CONTAINERS: [(&str, Container); 3] = [
    ("MP4", Container::Mp4),
    ("MKV", Container::Mkv),
    ("WebM", Container::Webm),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AudioFormat {
    Original,
    Mp3,
    M4a,
    Opus,
    Flac,
    Wav,
    Vorbis,
}

pub const AUDIO_FORMATS: [(&str, AudioFormat); 7] = [
    ("MP3", AudioFormat::Mp3),
    ("M4A (AAC)", AudioFormat::M4a),
    ("Opus", AudioFormat::Opus),
    (n("FLAC (sin pérdida)"), AudioFormat::Flac),
    (n("WAV (sin comprimir)"), AudioFormat::Wav),
    ("OGG (Vorbis)", AudioFormat::Vorbis),
    (n("Original (sin recodificar)"), AudioFormat::Original),
];

pub const AUDIO_QUALITIES: [(&str, &str); 5] = [
    (n("Máxima (VBR)"), "0"),
    ("320 kbps", "320K"),
    ("256 kbps", "256K"),
    ("192 kbps", "192K"),
    ("128 kbps", "128K"),
];

impl AudioFormat {
    fn arg(self) -> &'static str {
        match self {
            AudioFormat::Original => "best",
            AudioFormat::Mp3 => "mp3",
            AudioFormat::M4a => "m4a",
            AudioFormat::Opus => "opus",
            AudioFormat::Flac => "flac",
            AudioFormat::Wav => "wav",
            AudioFormat::Vorbis => "vorbis",
        }
    }
    pub fn is_lossy(self) -> bool {
        matches!(
            self,
            AudioFormat::Mp3 | AudioFormat::M4a | AudioFormat::Opus | AudioFormat::Vorbis
        )
    }
}

#[derive(Clone, Debug)]
pub enum DownloadRequest {
    /// `subtitles`: pista a incrustar (clave de idioma de yt-dlp y si es automática).
    Video {
        max_height: Option<u32>,
        container: Container,
        prefer_h264: bool,
        subtitles: Option<(String, bool)>,
        metadata: bool,
    },
    Audio {
        format: AudioFormat,
        quality: &'static str,
        metadata: bool,
    },
    Format {
        format_id: String,
        video_only: bool,
        metadata: bool,
    },
}

impl DownloadRequest {
    /// Pide incrustar subtítulos.
    pub fn wants_captions(&self) -> bool {
        matches!(
            self,
            Self::Video {
                subtitles: Some(_),
                ..
            }
        )
    }

    /// Copia sin subtítulos (para degradar tras un fracaso de éstos). La
    /// petición original no se toca: un reintento posterior puede pedirlos.
    pub fn without_captions(&self) -> Self {
        let mut r = self.clone();
        if let Self::Video { subtitles, .. } = &mut r {
            *subtitles = None;
        }
        r
    }

    /// Petición EFECTIVA de un lanzamiento: si la fila degradó a «sin
    /// subtítulos», se les quita aquí — punto ÚNICO por el que pasa cualquier
    /// arranque o reintento, de modo que ninguno pueda repetir la petición
    /// throttled de subtítulos.
    pub fn effective_request(&self, captions_dropped: bool) -> DownloadRequest {
        if captions_dropped {
            self.without_captions()
        } else {
            self.clone()
        }
    }

    pub fn summary(&self) -> String {
        match self {
            DownloadRequest::Video {
                max_height,
                container,
                ..
            } => {
                let c = CONTAINERS
                    .iter()
                    .find(|(_, c)| c == container)
                    .map(|x| x.0)
                    .unwrap_or("");
                match max_height {
                    Some(h) => t!("Vídeo · {} · hasta {}p", c, h),
                    None => t!("Vídeo · {} · mejor calidad", c),
                }
            }
            DownloadRequest::Audio {
                format, quality, ..
            } => {
                let f = AUDIO_FORMATS
                    .iter()
                    .find(|(_, f)| f == format)
                    .map(|x| tr(x.0))
                    .unwrap_or("");
                if format.is_lossy() {
                    let q = AUDIO_QUALITIES
                        .iter()
                        .find(|(_, q)| q == quality)
                        .map(|x| tr(x.0))
                        .unwrap_or("");
                    format!("Audio · {f} · {q}")
                } else {
                    format!("Audio · {f}")
                }
            }
            DownloadRequest::Format { format_id, .. } => format!("Formato {format_id}"),
        }
    }
}

const OUTPUT_TEMPLATE: &str = "%(title).180B [%(id)s].%(ext)s";

pub fn download_args(tools: &Tools, req: &DownloadRequest) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |s: &str| a.push(s.to_string());
    let ff = tools.ffmpeg;
    match req {
        DownloadRequest::Video {
            max_height,
            container,
            prefer_h264,
            subtitles,
            metadata,
        } => {
            push("-f");
            // Sin ffmpeg no se pueden unir pistas: sólo formatos con audio y vídeo.
            push(if ff { "bv*+ba/b" } else { "b" });
            // «res:1080»: la mayor que no pase de 1080 o, si no hay, la más cercana.
            let res = max_height.map_or("res".to_string(), |h| format!("res:{h}"));
            push("-S");
            push(&match (container, prefer_h264) {
                (Container::Mp4, true) => format!("vcodec:h264,{res},fps,acodec:m4a"),
                (Container::Mp4, false) => format!("{res},fps,ext:mp4:m4a"),
                (Container::Webm, _) => format!("{res},fps,ext:webm:webm"),
                (Container::Mkv, _) => format!("{res},fps"),
            });
            if ff {
                push("--merge-output-format");
                push(match container {
                    Container::Mp4 => "mp4/mkv",
                    Container::Mkv => "mkv",
                    Container::Webm => "webm/mkv",
                });
                if let Some((key, auto)) = subtitles {
                    push(if *auto {
                        "--write-auto-subs"
                    } else {
                        "--write-subs"
                    });
                    push("--sub-langs");
                    push(key);
                    // WebM sólo admite WebVTT; YouTube da SRT limpio para el resto.
                    push("--sub-format");
                    push(if *container == Container::Webm {
                        "vtt/best"
                    } else {
                        "srt/vtt/best"
                    });
                    push("--embed-subs");
                }
                if *metadata {
                    push("--embed-metadata");
                    push("--embed-chapters");
                    if *container != Container::Webm {
                        push("--embed-thumbnail");
                    }
                }
            }
        }
        DownloadRequest::Audio {
            format,
            quality,
            metadata,
        } => {
            push("-f");
            if ff {
                push("ba/b");
                push("-x");
                push("--audio-format");
                push(format.arg());
                if format.is_lossy() {
                    push("--audio-quality");
                    push(quality);
                }
                if *metadata {
                    push("--embed-metadata");
                    if matches!(format, AudioFormat::Mp3 | AudioFormat::M4a) {
                        push("--embed-thumbnail");
                    }
                }
            } else {
                push("ba[acodec!=none][vcodec=none]/ba");
            }
        }
        DownloadRequest::Format {
            format_id,
            video_only,
            metadata,
        } => {
            push("-f");
            if *video_only && ff {
                push(&format!("{format_id}+ba"));
            } else {
                push(format_id);
            }
            if ff && *metadata {
                push("--embed-metadata");
            }
        }
    }
    a
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StreamKind {
    Video,
    Audio,
    Both,
}

#[derive(Debug, Clone)]
pub enum DlEvent {
    Progress {
        kind: StreamKind,
        downloaded: u64,
        total: Option<u64>,
        speed: Option<f64>,
        eta: Option<f64>,
    },
    PostProcess(String),
    Finished(Option<PathBuf>),
    Failed(crate::fail::Fail),
    Cancelled,
}

pub struct DownloadProcess {
    /// Grupo del proceso; `None` cuando ya se cosechó (no se debe señalizar).
    group: Option<crate::proc::GroupId>,
    cancelled: Arc<AtomicBool>,
}

impl DownloadProcess {
    pub fn cancel(&self) {
        // Idempotente: evita apilar hilos de escalamiento en cancelaciones
        // repetidas (cada uno viviría 3 s).
        if self.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        // TERM al grupo; si algo lo ignora (ffmpeg aferrado), KILL al cabo de
        // unos segundos. `signal` no hace nada si el grupo ya se cosechó.
        let Some(group) = self.group else { return };
        if crate::proc::signal(group, libc::SIGTERM) {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(3));
                crate::proc::signal(group, libc::SIGKILL);
            });
        }
    }
}

fn parse_num(s: &str) -> Option<f64> {
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Lanza una descarga, con el permiso `bearer` (ver `Tools::session_bearer`).
/// `on_event` se invoca desde hilos secundarios.
pub fn spawn_download(
    tools: &Tools,
    mode: Mode,
    bearer: Option<String>,
    req: &DownloadRequest,
    url: &str,
    out_dir: &Path,
    on_event: impl Fn(DlEvent) + Send + Sync + 'static,
) -> Result<DownloadProcess, String> {
    let mut cmd = tools.command(mode, bearer)?;
    cmd.args(download_args(tools, req));
    cmd.args(["--newline", "--progress", "--no-mtime", "--no-simulate"]);
    cmd.args(["--print", "after_move:[ytmpv-file] %(filepath)s"]);
    cmd.args([
        "--progress-template",
        "download:[ytmpv-dl] %(progress.status)s %(progress.downloaded_bytes)s %(progress.total_bytes)s \
         %(progress.total_bytes_estimate)s %(progress.speed)s %(progress.eta)s %(info.vcodec)s %(info.acodec)s",
    ]);
    cmd.args([
        "--progress-template",
        "postprocess:[ytmpv-pp] %(progress.status)s %(progress.postprocessor)s",
    ]);
    cmd.arg("-P").arg(out_dir);
    cmd.args(["-o", OUTPUT_TEMPLATE, "--", url]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.process_group(0);
    unsafe {
        cmd.pre_exec(|| {
            // Sólo Linux tiene `prctl`; en macOS el hijo vive por su cuenta.
            #[cfg(target_os = "linux")]
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| t!("No se pudo ejecutar yt-dlp: {}", e))?;
    let pgid = child.id() as i32;
    let group = crate::proc::register(pgid);
    let cancelled = Arc::new(AtomicBool::new(false));
    let on_event = Arc::new(on_event);
    let last_error = Arc::new(Mutex::new(None::<String>));
    let final_path = Arc::new(Mutex::new(None::<PathBuf>));

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let handle_line = {
        let on_event = on_event.clone();
        let last_error = last_error.clone();
        let final_path = final_path.clone();
        move |line: String| {
            if let Some(rest) = line.strip_prefix("[ytmpv-dl] ") {
                let p: Vec<&str> = rest.split(' ').collect();
                if p.len() >= 8 {
                    let v = p[6] != "none" && p[6] != "NA";
                    let au = p[7] != "none" && p[7] != "NA";
                    let kind = match (v, au) {
                        (true, false) => StreamKind::Video,
                        (false, true) => StreamKind::Audio,
                        _ => StreamKind::Both,
                    };
                    let total = parse_num(p[2])
                        .or_else(|| parse_num(p[3]))
                        .map(|t| t as u64);
                    on_event(DlEvent::Progress {
                        kind,
                        downloaded: parse_num(p[1]).unwrap_or(0.0) as u64,
                        total,
                        speed: parse_num(p[4]),
                        eta: parse_num(p[5]),
                    });
                }
            } else if let Some(rest) = line.strip_prefix("[ytmpv-pp] ") {
                if let Some(("started", pp)) = rest.split_once(' ') {
                    on_event(DlEvent::PostProcess(pp.to_string()));
                }
            } else if let Some(path) = line.strip_prefix("[ytmpv-file] ") {
                *final_path.lock().unwrap() = Some(PathBuf::from(path));
            } else if line.starts_with("ERROR:") {
                *last_error.lock().unwrap() = Some(clean_error(&line));
            }
        }
    };
    let handle_line = Arc::new(handle_line);

    let h1 = handle_line.clone();
    let t_out = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            h1(line);
        }
    });
    let h2 = handle_line.clone();
    let t_err = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            h2(line);
        }
    });

    let cancelled2 = cancelled.clone();
    std::thread::spawn(move || {
        // El líder ha muerto pero SIN cosechar: el pgid sigue fijado por el
        // zombi. Se mata SIEMPRE al resto del grupo —cancelara o no— para que
        // los lectores de las tuberías lleguen a EOF y los joins no cuelguen
        // con un descendiente rezagado sujetando stdout/stderr. El estado del
        // líder (ya zombi) no cambia; la clasificación usa el estado y
        // `cancelled`, nunca el hecho de matar al grupo.
        let status = crate::proc::reap(group, &mut child, || true);
        let _ = t_out.join();
        let _ = t_err.join();
        if cancelled2.load(Ordering::SeqCst) {
            on_event(DlEvent::Cancelled);
            return;
        }
        match status {
            Ok(s) if s.success() => on_event(DlEvent::Finished(final_path.lock().unwrap().take())),
            Ok(s) => {
                let msg = last_error
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap_or_else(|| t!("yt-dlp terminó con {}", s));
                let fail = classify(&msg);
                note_error(&fail);
                on_event(DlEvent::Failed(fail))
            }
            Err(e) => on_event(DlEvent::Failed(crate::fail::Fail::Spawn(e.to_string()))),
        }
    });

    Ok(DownloadProcess {
        group: Some(group),
        cancelled,
    })
}

// ---------------------------------------------------------------------------
// Instalación y actualización de yt-dlp
// ---------------------------------------------------------------------------

fn python_ok() -> bool {
    let Ok(out) = Command::new("python3").arg("--version").output() else {
        return false;
    };
    version_at_least(
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .trim_start_matches("Python "),
        (3, 10),
    )
}

/// Descarga la última versión oficial de yt-dlp en el directorio de la app.
pub fn install_ytdlp() -> Result<PathBuf, String> {
    let dir = app_bin_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let asset = if python_ok() {
        "yt-dlp"
    } else if cfg!(target_arch = "aarch64") {
        "yt-dlp_linux_aarch64"
    } else {
        "yt-dlp_linux"
    };
    let url = format!("https://github.com/yt-dlp/yt-dlp/releases/latest/download/{asset}");
    let tmp = dir.join("yt-dlp.part");
    let dest = dir.join("yt-dlp");
    crate::net::download_to(&url, &tmp).map_err(|e| t!("No se pudo descargar yt-dlp: {}", e))?;
    install_executable(&tmp, &dest)?;
    version_of(&dest)
        .ok_or_else(|| t!("yt-dlp descargado pero no se puede ejecutar").to_string())?;
    Ok(dest)
}

fn install_executable(src: &Path, dest: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(src, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())?;
    std::fs::rename(src, dest).map_err(|e| e.to_string())
}

/// Ejecuta `yt-dlp -U`. Devuelve el mensaje resumido.
pub fn update_ytdlp(bin: &Path) -> Result<String, String> {
    let out = Command::new(bin)
        .arg("-U")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        let line = text
            .lines()
            .rev()
            .find(|l| {
                l.contains("Updated yt-dlp")
                    || l.contains("up to date")
                    || l.contains("Latest version")
            })
            .unwrap_or("yt-dlp actualizado");
        Ok(line.trim().to_string())
    } else {
        Err(last_error(&text).unwrap_or_else(|| t!("No se pudo actualizar yt-dlp").into()))
    }
}

// ---------------------------------------------------------------------------
// Utilidades
// ---------------------------------------------------------------------------

pub fn human_size(bytes: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{} {}", v as u64, UNITS[i])
    } else if v < 10.0 {
        format!("{v:.1} {}", UNITS[i])
    } else {
        format!("{v:.0} {}", UNITS[i])
    }
}

pub fn format_time(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".into();
    }
    let s = secs as u64;
    let (h, m, s) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Normaliza enlaces de YouTube a `https://www.youtube.com/watch?v=ID`.
/// Devuelve `None` si no es una URL http(s).
pub fn normalize_url(input: &str) -> Option<String> {
    let s = input.trim();
    let s = if !s.contains("://")
        && (s.starts_with("youtu") || s.starts_with("www.") || s.starts_with("m."))
    {
        format!("https://{s}")
    } else {
        s.to_string()
    };
    if !(s.starts_with("http://") || s.starts_with("https://")) || s.contains(char::is_whitespace) {
        return None;
    }
    Some(
        youtube_id(&s)
            .map(|id| crate::nav::watch_url(&id))
            .unwrap_or(s),
    )
}

/// Servidor (sin «www.», «m.» ni «music.») y resto de una URL.
pub fn split_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.split_once("://")?.1;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    Some((
        host.trim_start_matches("www.")
            .trim_start_matches("m.")
            .trim_start_matches("music."),
        path,
    ))
}

pub fn youtube_id(url: &str) -> Option<String> {
    crate::ids::v1::parse(url).map(|c| c.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Los tiempos quedan igual y el texto se reparte en dos líneas.
    #[test]
    fn srt_translated_in_place() {
        let srt = "1\n00:00:01,000 --> 00:00:02,000\nHello\nworld\n\n2\n00:00:03,000 --> 00:00:04,000\nBye\n\n";
        let out = translate_srt(srt, |t| {
            assert_eq!(t, ["Hello world", "Bye"]);
            Ok(vec![
                "Una traducción bastante más larga que el texto original".into(),
                "Adiós".into(),
            ])
        });
        assert_eq!(
            out.unwrap(),
            "1\n00:00:01,000 --> 00:00:02,000\nUna traducción bastante más\nlarga que el texto original\n\n2\n00:00:03,000 --> 00:00:04,000\nAdiós\n\n"
        );
        assert!(translate_srt("", |_| Ok(vec![])).is_err());
    }

    /// Storyboards: se elige el de 160×90 y cada segundo cae en su hoja y celda.
    #[test]
    fn storyboard_cells() {
        let sb = |id: &str, w: u32, h: u32, cols: u32, rows: u32, fps: f64| {
            serde_json::json!({ "format_id": id, "format_note": "storyboard", "ext": "mhtml", "width": w, "height": h,
                "columns": cols, "rows": rows, "fps": fps, "url": format!("https://i.ytimg.com/sb/x/L{id}/M$M.jpg?sigh=s") })
        };
        let info: VideoInfo = serde_json::from_value(serde_json::json!({ "id": "x", "duration": 1000.0, "formats": [
            sb("sb0", 320, 180, 3, 3, 0.1), sb("sb1", 160, 90, 5, 5, 0.1), sb("sb2", 80, 45, 10, 10, 0.05),
            { "format_id": "18", "ext": "mp4", "vcodec": "avc1", "url": "https://v" },
        ]})).unwrap();
        let board = info.storyboard().unwrap();
        assert_eq!((board.width, board.height), (160, 90));
        // Un fotograma cada 10 s, 25 por hoja.
        assert_eq!(board.locate(0.0), (0, 0, 0));
        assert_eq!(board.locate(69.0), (0, 160, 90));
        assert_eq!(board.locate(260.0), (1, 160, 0));
        assert_eq!(board.locate(5000.0).0, 3);
        assert_eq!(
            board.sheet_url(1),
            "https://i.ytimg.com/sb/x/Lsb1/M1.jpg?sigh=s"
        );
        let live: VideoInfo = serde_json::from_value(
            serde_json::json!({ "id": "x", "is_live": true, "duration": 10.0,
            "formats": [sb("sb0", 160, 90, 5, 5, 0.5)] }),
        )
        .unwrap();
        assert!(live.storyboard().is_none());
    }

    /// Directos recién terminados: de la lista de trozos sólo se guarda la
    /// base del enlace y cuántos hay.
    #[test]
    fn segmented_formats() {
        let frag = |sq: u32| serde_json::json!({ "url": format!("https://x.googlevideo.com/videoplayback?id=a&itag=136&sq={sq}"), "fragment_count": 3 });
        let f: Format = serde_json::from_value(serde_json::json!({
            "format_id": "136", "vcodec": "avc1.4D401F", "acodec": "none", "height": 720,
            "protocol": "http_dash_segments", "url": "https://x.googlevideo.com/videoplayback?id=a&itag=136",
            "fragments": [frag(0), frag(1), frag(2)], "target_duration": 2
        }))
        .unwrap();
        let s = f.segments.as_ref().unwrap();
        assert_eq!(
            (s.base.as_str(), s.count),
            ("https://x.googlevideo.com/videoplayback?id=a&itag=136", 3)
        );
        // Compactada por worker.py: sólo el primero, con el total.
        let f: Format = serde_json::from_value(serde_json::json!({ "format_id": "140", "fragments": [{ "url": "https://h/v?a=1&sq=0", "fragment_count": 4109 }] })).unwrap();
        assert_eq!(f.segments.map(|s| s.count), Some(4109));
        // Trozos de otras webs (sin «sq») o lista vacía: nada.
        let f: Format = serde_json::from_value(
            serde_json::json!({ "format_id": "x", "fragments": [{ "path": "seg-1.m4s" }] }),
        )
        .unwrap();
        assert!(f.segments.is_none());
        let f: Format =
            serde_json::from_value(serde_json::json!({ "format_id": "x", "fragments": null }))
                .unwrap();
        assert!(f.segments.is_none());
    }

    #[test]
    fn vpn_route() {
        assert_eq!(
            vpn_of_route("142.251.155.4 dev CloudflareWARP table 65743 src 172.16.0.2 uid 1000"),
            Some("Cloudflare WARP")
        );
        assert_eq!(
            vpn_of_route("142.251.155.4 dev wg0 src 10.2.0.2 uid 1000"),
            Some(t!("una VPN"))
        );
        assert_eq!(
            vpn_of_route("142.251.155.4 via 192.168.1.1 dev wlp0s20f3 src 192.168.1.151 uid 1000"),
            None
        );
        assert_eq!(vpn_of_route(""), None);
    }

    /// Generados de YouTube: una frase por subtítulo y fuera de la pantalla
    /// cuando se deja de hablar.
    #[test]
    fn auto_captions() {
        let words = |start: u64, ws: &[(&str, u64)]| {
            let segs: Vec<_> = ws
                .iter()
                .map(|(w, o)| serde_json::json!({ "utf8": w, "tOffsetMs": o }))
                .collect();
            serde_json::json!({ "tStartMs": start, "dDurationMs": 4000, "segs": segs })
        };
        let json = serde_json::json!({ "events": [
            words(0, &[("Hola", 0), (" a", 300), (" todos.", 500), (" Hoy", 1000), (" vamos", 1200)]),
            { "tStartMs": 1900, "aAppend": 1, "segs": [{ "utf8": "\n" }] },
            words(2000, &[("a", 0), (" ver", 200), (" algo.", 400)]),
            // Tras un silencio largo.
            words(9000, &[("Adiós.", 0)]),
        ]})
        .to_string();
        let srt = auto_captions_srt(&json, "en").unwrap();
        let cues: Vec<&str> = srt.split("\n\n").filter(|c| !c.is_empty()).collect();
        assert_eq!(cues.len(), 3, "{srt}");
        assert!(
            cues[0].ends_with("00:00:00,000 --> 00:00:01,000\nHola a todos."),
            "{srt}"
        );
        assert!(
            cues[1].contains("00:00:01,000 --> 00:00:03,")
                && cues[1].ends_with("Hoy vamos a ver algo."),
            "{srt}"
        );
        // El último, un rato para leerlo y fuera (no hasta el siguiente).
        assert!(cues[2].contains("00:00:09,000 --> 00:00:10,"), "{srt}");

        // Una frase larga: en trozos que caben en dos líneas, tras la coma.
        let long: Vec<(String, u64)> = "Esta es una frase bastante larga, que no cabe en un solo subtítulo de dos líneas y hay que partirla en dos."
            .split(' ')
            .enumerate()
            .map(|(i, w)| (format!(" {w}"), i as u64 * 300))
            .collect();
        let refs: Vec<(&str, u64)> = long.iter().map(|(w, o)| (w.as_str(), *o)).collect();
        let srt = auto_captions_srt(
            &serde_json::json!({ "events": [words(0, &refs)] }).to_string(),
            "en",
        )
        .unwrap();
        let texts: Vec<String> = srt
            .split("\n\n")
            .filter(|c| !c.is_empty())
            .map(|c| c.lines().skip(2).collect::<Vec<_>>().join(" "))
            .collect();
        assert_eq!(
            texts,
            [
                "Esta es una frase bastante larga,",
                "que no cabe en un solo subtítulo de dos líneas y hay que partirla en dos."
            ]
        );
    }

    /// Los signos sueltos, pegados como se escriben en cada idioma.
    #[test]
    fn punctuation() {
        let glue = |text: &str, lang: &str| {
            glue_punctuation(text.split(' ').map(|w| (0, w.to_string())).collect(), lang)
                .into_iter()
                .map(|w| w.1)
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(
            glue("hola , ¿ qué tal ? bien ; ( más o menos ) .", "es-orig"),
            "hola, ¿qué tal? bien; (más o menos)."
        );
        assert_eq!(
            glue("bonjour ! « oui » , d'accord ?", "fr"),
            "bonjour\u{202F}! «\u{202F}oui\u{202F}», d'accord\u{202F}?"
        );
        assert_eq!(glue("ya está.", "es"), "ya está.");
        assert_eq!(glue(", empieza", "es"), ", empieza");
    }

    #[test]
    fn rolling_srt() {
        let srt = "1\r\n00:00:00,320 --> 00:00:14,580\r\n[Music]\r\n\r\n2\n00:00:18,800 --> 00:00:25,960\nWe're no strangers to\n\n3\n00:00:21,800 --> 00:00:29,119\nlove. You know the rules\n\n4\n00:00:29,119 --> 00:00:30,000\nlove. You know the rules\n\n5\n01:02:03,004 --> 01:02:05,000\nend\n";
        let out = tidy_rolling_srt(srt, "en");
        assert_eq!(
            out,
            "1\n00:00:00,320 --> 00:00:14,580\n[Music]\n\n2\n00:00:18,800 --> 00:00:21,800\nWe're no strangers to\n\n3\n00:00:21,800 --> 00:00:29,119\nlove. You know the rules\n\n4\n01:02:03,004 --> 01:02:05,000\nend\n"
        );
    }

    #[test]
    fn subtitle_track_order() {
        let fmt = |ext: &str| serde_json::json!([{"ext": "json3", "url": "j"}, {"ext": ext, "url": format!("u-{ext}")}]);
        let info: VideoInfo = serde_json::from_value(serde_json::json!({
            "id": "x",
            "language": "en",
            "subtitles": {"de-DE": fmt("vtt"), "en": fmt("srt"), "live_chat": fmt("json")},
            "automatic_captions": {"en-orig": fmt("srt"), "en": fmt("srt"), "es": fmt("srt"), "fr": fmt("srt")},
        }))
        .unwrap();
        let tracks = info.subtitle_tracks("es");
        let keys: Vec<(&str, bool)> = tracks.iter().map(|t| (t.key.as_str(), t.auto)).collect();
        // Manuales (inglés antes que el resto), luego los generados en el
        // idioma original y la traducción al idioma del usuario.
        assert_eq!(
            keys,
            [
                ("en", false),
                ("de-DE", false),
                ("en-orig", true),
                ("es", true)
            ]
        );
        assert_eq!(tracks[0].ext, "srt");
        assert_eq!(tracks[1].ext, "vtt");
        assert_eq!(tracks[2].label, "Inglés (generados automáticamente)");
        assert_eq!(tracks[3].label, "Español (traducción automática)");

        // Con subtítulos manuales en el idioma del usuario no se ofrece traducción.
        let tracks = info.subtitle_tracks("de");
        assert_eq!(tracks.first().map(|t| t.key.as_str()), Some("de-DE"));
        assert!(!tracks.iter().any(|t| t.label.contains("traducción")));
    }

    #[test]
    fn ids() {
        assert_eq!(
            youtube_id("https://youtu.be/jNQXAC9IVRw?t=3").as_deref(),
            Some("jNQXAC9IVRw")
        );
        assert_eq!(
            youtube_id("https://www.youtube.com/watch?list=x&v=jNQXAC9IVRw").as_deref(),
            Some("jNQXAC9IVRw")
        );
        assert_eq!(
            youtube_id("https://m.youtube.com/shorts/jNQXAC9IVRw").as_deref(),
            Some("jNQXAC9IVRw")
        );
        assert_eq!(
            youtube_id("https://music.youtube.com/watch?v=jNQXAC9IVRw&feature=x").as_deref(),
            Some("jNQXAC9IVRw")
        );
        assert_eq!(
            youtube_id("https://www.youtube.com/playlist?list=PL123"),
            None
        );
        assert_eq!(
            normalize_url("youtu.be/jNQXAC9IVRw").as_deref(),
            Some("https://www.youtube.com/watch?v=jNQXAC9IVRw")
        );
        assert_eq!(normalize_url("hola mundo"), None);
    }

    /// Primer arranque en un sistema limpio, con descargas reales. Usa el
    /// XDG_DATA_HOME del entorno:
    /// `XDG_DATA_HOME=/tmp/x cargo test -- --ignored first_run_tools`.
    #[test]
    #[ignore = "descarga yt-dlp de internet"]
    fn first_run_tools() {
        install_ytdlp().expect("instalar yt-dlp");
        let tools = detect_tools(
            &None,
            ToolHooks {
                code_session: |_| false,
                code_bearer: |_| None,
            },
        );
        eprintln!("yt-dlp {:?} · QuickJS {:?}", tools.ytdlp_version, tools.qjs);
        let (info, js) =
            fetch_info(&tools, "https://www.youtube.com/watch?v=h0IohoxBVXs").expect("info");
        assert_eq!(js, Mode::Fast);
        assert!(
            info.heights().iter().any(|h| h.0 >= 1080),
            "{:?}",
            info.heights()
        );
    }

    /// Prueba real contra YouTube: `YTMPV_YTDLP=… cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn real_download() {
        let tools = detect_tools(
            &None,
            ToolHooks {
                code_session: |_| false,
                code_bearer: |_| None,
            },
        );
        assert!(tools.ytdlp.is_some(), "yt-dlp no encontrado");
        let url = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
        let (info, _) = fetch_info(&tools, url).expect("info");
        assert_eq!(info.id, "jNQXAC9IVRw");
        assert!(!info.useful_formats().is_empty());

        let dir = std::env::temp_dir().join(format!("ytmpv-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for req in [
            DownloadRequest::Video {
                max_height: Some(360),
                container: Container::Mp4,
                prefer_h264: false,
                subtitles: None,
                metadata: false,
            },
            DownloadRequest::Audio {
                format: AudioFormat::Original,
                quality: "0",
                metadata: false,
            },
        ] {
            let (tx, rx) = std::sync::mpsc::channel();
            let progress = Arc::new(Mutex::new(0u32));
            let p2 = progress.clone();
            spawn_download(&tools, Mode::Fast, None, &req, url, &dir, move |ev| {
                if matches!(ev, DlEvent::Progress { .. }) {
                    *p2.lock().unwrap() += 1;
                }
                if matches!(
                    ev,
                    DlEvent::Finished(_) | DlEvent::Failed(_) | DlEvent::Cancelled
                ) {
                    let _ = tx.send(ev);
                }
            })
            .expect("spawn");
            match rx
                .recv_timeout(std::time::Duration::from_secs(120))
                .expect("timeout")
            {
                DlEvent::Finished(Some(path)) => {
                    assert!(path.is_file(), "{path:?}");
                    eprintln!(
                        "{req:?} -> {path:?} ({} eventos de progreso)",
                        progress.lock().unwrap()
                    );
                }
                other => panic!("{req:?}: {other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Descarga con subtítulos y metadatos (como la configuración por defecto
    /// de la app) e imprime cada evento: `cargo test -- --ignored subs_download --nocapture`.
    #[test]
    #[ignore = "descarga real"]
    fn subs_download() {
        let tools = detect_tools(
            &None,
            ToolHooks {
                code_session: |_| false,
                code_bearer: |_| None,
            },
        );
        let url = std::env::var("YTMPV_TEST_URL")
            .unwrap_or("https://www.youtube.com/watch?v=jNQXAC9IVRw".into());
        let dir = std::env::temp_dir().join(format!("ytmpv-subs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let req = DownloadRequest::Video {
            max_height: Some(1080),
            container: Container::Mp4,
            prefer_h264: false,
            subtitles: Some(("es".into(), true)),
            metadata: true,
        };
        eprintln!("args: {:?}", download_args(&tools, &req));
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_download(&tools, Mode::Fast, None, &req, &url, &dir, move |ev| {
            if !matches!(ev, DlEvent::Progress { .. }) {
                eprintln!("evento: {ev:?}");
            }
            if matches!(
                ev,
                DlEvent::Finished(_) | DlEvent::Failed(_) | DlEvent::Cancelled
            ) {
                let _ = tx.send(ev);
            }
        })
        .expect("spawn");
        let ev = rx
            .recv_timeout(std::time::Duration::from_secs(600))
            .expect("timeout");
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            eprintln!(
                "fichero: {:?} ({} bytes)",
                e.file_name(),
                e.metadata().map(|m| m.len()).unwrap_or(0)
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(matches!(ev, DlEvent::Finished(Some(_))), "{ev:?}");
    }

    #[test]
    fn errors() {
        assert_eq!(
            clean_error("ERROR: [youtube] abcdefghijk: Video unavailable"),
            "Video unavailable"
        );
    }

    /// Clasificación de fracasos de subtítulos (matriz de la revisión).
    #[test]
    fn clases_de_fracaso_de_subtitulos() {
        // Caso 1: cadena exacta del incidente.
        assert_eq!(
            caption_failure(
                "Unable to download video subtitles for 'es': HTTP Error 429: Too Many Requests"
            ),
            Some(CaptionFailure::RateLimited)
        );
        // Caso 2: subtítulo que falla por otra razón.
        assert_eq!(
            caption_failure("Unable to download video subtitles for 'de': HTTP Error 404"),
            Some(CaptionFailure::Other)
        );
        // Caso 4: 429 sin la marca de subtítulos no es un fracaso de subtítulos.
        assert_eq!(caption_failure("HTTP Error 429: Too Many Requests"), None);
        // Caso 5: aviso previo de subtítulos + error fatal del medio: manda el medio.
        assert_eq!(
            caption_failure(
                "WARNING: unable to download video subtitles\nERROR: unable to download video data: HTTP Error 403"
            ),
            None
        );
        // Línea vacía final.
        assert_eq!(caption_failure("algo\n"), None);
        // Cadena vacía.
        assert_eq!(caption_failure(""), None);
    }

    /// Casos 1 y 7-9: un fracaso de subtítulos NO cambia de modo; un bloqueo
    /// real (403/bot) mantiene la escalera intacta.
    #[test]
    fn next_mode_no_salta_por_subtitulos() {
        let tools = Tools {
            antibot: Some((PathBuf::from("a"), PathBuf::from("b"))),
            qjs: Some(PathBuf::from("q")),
            ..Default::default()
        };
        let url = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
        // Subtítulos throttled: ninguna escalera, en ningún modo.
        let subs = "Unable to download video subtitles for 'es': HTTP Error 429: Too Many Requests";
        let subs = &classify(subs);
        assert_eq!(tools.next_mode(url, Mode::Fast, subs), None);
        assert_eq!(tools.next_mode(url, Mode::Js, subs), None);
        assert_eq!(tools.next_mode(url, Mode::Account, subs), None);
        // Subtítulo 404: tampoco salta (caso 2).
        assert_eq!(
            tools.next_mode(
                url,
                Mode::Fast,
                &classify("Unable to download video subtitles for 'de': HTTP Error 404")
            ),
            None
        );
        // Contraste: un 403 del medio SÍ saltaría a Js con antibot disponible.
        assert_eq!(
            tools.next_mode(url, Mode::Fast, &classify("HTTP Error 403")),
            Some(Mode::Js)
        );
        // Y los meses conocidos no cambian: cuenta -> modo cuenta.
        assert_eq!(
            tools.next_mode(url, Mode::Fast, &classify("Sign in to confirm")),
            None
        );
    }

    /// La degradación conserva la petición original (caso 13).
    #[test]
    fn without_captions_conserva_la_original() {
        let req = DownloadRequest::Video {
            max_height: Some(1080),
            container: Container::Mp4,
            prefer_h264: false,
            subtitles: Some(("es".into(), true)),
            metadata: true,
        };
        assert!(req.wants_captions());
        let pelado = req.without_captions();
        assert!(!pelado.wants_captions());
        // La original conserva su petición de subtítulos.
        assert!(req.wants_captions());
        // El audio no pide subtítulos y la copia no cambia nada.
        let audio = DownloadRequest::Audio {
            format: crate::AudioFormat::Opus,
            quality: "",
            metadata: false,
        };
        assert!(!audio.wants_captions());
        assert!(!audio.without_captions().wants_captions());
    }

    /// Con cuenta disponible, «Sign in» SÍ escala a modo cuenta (la escalera
    /// quedó intacta); con subtítulos throttled, tampoco escala habiendo cuenta.
    #[test]
    fn escalera_intacta_con_cuenta() {
        let con_cuenta = Tools {
            cookies: Some(PathBuf::from("cookies.txt")),
            ..Default::default()
        };
        let url = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
        assert_eq!(
            con_cuenta.next_mode(
                url,
                Mode::Fast,
                &classify("Sign in to confirm your browser")
            ),
            Some(Mode::Account)
        );
        let subs = "Unable to download video subtitles for 'es': HTTP Error 429: Too Many Requests";
        assert_eq!(con_cuenta.next_mode(url, Mode::Fast, &classify(subs)), None);
    }

    /// Oráculo de paridad: la next_mode ANTIGUA (sobre texto), copiada tal
    /// cual del pre-S3, para comparar la nueva (&Fail) contra ella.
    fn legacy_next_mode(
        error: &str,
        mode: Mode,
        url_ok: bool,
        antibot: bool,
        qjs: bool,
        cuenta: bool,
    ) -> Option<Mode> {
        const ACCOUNT: [&str; 4] = ["Sign in", "members", "Private video", "inappropriate"];
        const UNRELATED: [&str; 14] = [
            "Private video",
            "members",
            "Sign in",
            "terminated",
            "copyright",
            "has been removed",
            "Premieres",
            "live event",
            "No space left",
            "Permission denied",
            "ffmpeg",
            "Postprocessing",
            "resolve",
            "timed out",
        ];
        if !url_ok {
            return None;
        }
        let blocked = error.contains("not a bot") || error.contains("403");
        if mode == Mode::Fast && blocked && antibot && qjs {
            return Some(Mode::Js);
        }
        if mode < Mode::Account && ACCOUNT.iter().any(|t| error.contains(t)) && cuenta {
            return Some(Mode::Account);
        }
        (mode == Mode::Fast && qjs && !UNRELATED.iter().any(|t| error.contains(t)))
            .then_some(Mode::Js)
    }

    /// Exigencia de la revisión: tabla de paridad de la escalera — muestra
    /// cruda × modo × configuración — contra el oráculo antiguo. Las
    /// DIFERENCIAS INTENCIONALES (firmadas) van aparte, al final.
    #[test]
    fn escalera_paridad_con_la_antigua() {
        use crate::fail::Fail;
        let ant_bot = Some((PathBuf::from("a"), PathBuf::from("b")));
        let con_qjs = Some(PathBuf::from("q"));
        let url = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
        // (muestra cruda, antibot, qjs, cuenta, modo de partida)
        // Sólo cuentan las combinaciones donde el ORÁCULO decide algo de
        // interés: Fast con cada configuración, y continuidades Js/Account.
        let muestras = [
            // reto, con apóstrofe recto y tipográfico
            (
                "Sign in to confirm you're not a bot. This helps protect our community.",
                true,
                true,
                true,
            ),
            ("Sign in to confirm you’re not a bot", false, true, true),
            ("Sign in to confirm you're not a bot", true, false, true),
            // edad con «Sign in» y sin él
            (
                "Sign in to confirm your age. This video may be inappropriate for some users",
                false,
                true,
                true,
            ),
            (
                "Sign in to confirm your age. This video may be inappropriate for some users",
                true,
                true,
                false,
            ),
            (
                "This video may be inappropriate for some users",
                false,
                true,
                false,
            ),
            // privados y miembros
            (
                "Private video. Sign in if you've been granted access",
                false,
                true,
                true,
            ),
            (
                "Join this channel to get access to members-only content",
                false,
                true,
                true,
            ),
            // no disponible / formato pedido
            ("Video unavailable", false, true, false),
            (
                "This video has been removed by the uploader",
                false,
                true,
                false,
            ),
            ("Requested format is not available", false, true, false),
            // 403 desnudo (memo de robots NO debe armarse)
            ("HTTP Error 403: Forbidden", true, true, true),
            // red: esta formulación era paridad (el viejo UNRELATED casaba
            // «resolve»); «Network is unreachable» va aparte, abajo.
            (
                "unable to download video data: Failed to resolve 'www.youtube.com'",
                false,
                true,
                false,
            ),
            // premiados y ayuda
            (
                "This is a Premieres video. Come back later",
                false,
                true,
                false,
            ),
            (
                "ffmpeg exited with code 1; Postprocessing failed",
                false,
                true,
                false,
            ),
        ];
        for (muestra, antibot, qjs, cuenta) in muestras {
            let tools = Tools {
                antibot: antibot.then(|| ant_bot.clone().unwrap()),
                qjs: qjs.then(|| con_qjs.clone().unwrap()),
                cookies: cuenta.then(|| PathBuf::from("ck")),
                ..Default::default()
            };
            for mode in [Mode::Fast, Mode::Js, Mode::Account] {
                let viejo = legacy_next_mode(muestra, mode, true, antibot, qjs, cuenta);
                let nuevo = tools.next_mode(url, mode, &classify(muestra));
                assert_eq!(
                    nuevo, viejo,
                    "PARIDAD: muestra={muestra:?} mode={mode:?} antibot={antibot} qjs={qjs} cuenta={cuenta}"
                );
            }
        }
        // DIFERENCIAS INTENCIONALES (firmadas en la revisión), verificados:
        // 1) Captions: degradación S2 — la antigua S2 ya las cortaba; la nueva
        //    también, con la variante tipada.
        let subs =
            "ERROR: Unable to download video subtitles for 'es': HTTP Error 429: Too Many Requests";
        let tools_sin = Tools::default();
        assert_eq!(tools_sin.next_mode(url, Mode::Fast, &classify(subs)), None);
        // 2) Offline: sin el salto Js inútil («Network is unreachable» no estaba
        //    en UNRELATED y la antigua lo reintentaba).
        let red = "unable to download video data: Network is unreachable";
        let tools_js = Tools {
            qjs: con_qjs.clone(),
            ..Default::default()
        };
        assert_eq!(tools_js.next_mode(url, Mode::Fast, &classify(red)), None);
        // 3) El memo de robots no se arma con un 403 desnudo (C2): con Challenge
        //    sí. (challenge_vpn refleja el memo.)
        let _ = classify("HTTP Error 403: Forbidden");
        assert_eq!(challenge_vpn(), None);
        let _ = classify("Sign in to confirm you're not a bot");
        // challenge_vpn puede ser Some sólo tras examen de red: no se afirma.
        // 4) Multi-línea: la última línea ERROR manda (C3); un aviso de
        //    subtítulos previo no enmascara el fallo real.
        let mixto = "WARNING: Unable to download video subtitles for 'es': HTTP Error 429\nERROR: unable to download video data: HTTP Error 403";
        assert!(matches!(classify(mixto), Fail::Forbidden(_)));
        // 5) Sin línea ERROR: vale el TEXTO COMPLETO (última línea no vacía).
        let sines = "algo raro ha pasado\n  \ny esto es lo último";
        assert!(matches!(classify(sines), Fail::Other(_)));
        // 6) DIVERGENCIA INTENCIONAL: un marcador en línea de continuación
        //    (debajo del último ERROR) NO se ve: la reducción toma la línea
        //    del ERROR, que aquí es otra cosa. Documentado en la revisión.
        let continua =
            "ERROR: FileNotFoundError\n    unable to download: Has been removed by the uploader";
        assert!(matches!(classify(continua), Fail::Other(_)), "{continua}");
    }

    /// Petición efectiva: el lanzamiento degradado va SIN banderas de
    /// subtítulos y sin tocar nada más.
    #[test]
    fn peticion_efectiva_quita_subtitulos() {
        let req = DownloadRequest::Video {
            max_height: Some(1080),
            container: Container::Mp4,
            prefer_h264: false,
            subtitles: Some(("es".into(), true)),
            metadata: true,
        };
        let tools = Tools {
            ytdlp: Some(PathBuf::from("x")),
            ffmpeg: true,
            ..Default::default()
        };
        let con_flags = |a: &[String]| {
            a.windows(2)
                .any(|w| w[0] == "--write-subs" || w[0] == "--write-auto-subs")
                && a.iter().any(|s| s == "--embed-subs")
        };
        // Primer lanzamiento (fila sin degradar): conserva los subtítulos…
        let args = download_args(&tools, &req.effective_request(false));
        assert!(con_flags(&args));
        // …y el reintento tras degradar va SIN ellos.
        let args2 = download_args(&tools, &req.effective_request(true));
        assert!(!con_flags(&args2));
        // Un salto posterior de modo no los reincorpora.
        let args3 = download_args(&tools, &req.without_captions());
        assert_eq!(args2, args3);
    }

    /// Prueba exigida por la revisión: DOS lanzamientos con una CLI
    /// suplantada. El 1.º pide subtítulos y muere con el 429 literal; el 2.º
    /// (degradado, MISMO modo) no los pide y acaba bien.
    #[test]
    fn dos_lanzamientos_degradacion_stub() {
        let tmp = std::env::temp_dir().join(format!("ytmpv-stub-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let stub = tmp.join("ytdlp-falso");
        std::fs::write(
            &stub,
            "#!/bin/sh\n\
             es_subs=no\n\
             for a in \"$@\"; do\n\
               if [ \"$a\" = \"--embed-subs\" ] || [ \"$a\" = \"--write-subs\" ] || [ \"$a\" = \"--write-auto-subs\" ]; then\n\
                 es_subs=si\n\
               fi\n\
             done\n\
             if [ \"$es_subs\" = \"si\" ]; then\n\
               echo \"ERROR: Unable to download video subtitles for 'es': HTTP Error 429: Too Many Requests\"\n\
               exit 1\n\
             fi\n\
             salida=\n\
             anterior=\n\
             for a in \"$@\"; do\n\
               if [ \"$anterior\" = \"-P\" ]; then salida=$a; fi\n\
               anterior=$a\n\
             done\n\
             fichero=\"$salida/capturas.mkv\"\n\
             : > \"$fichero\"\n\
             echo \"[ytmpv-file] $fichero\"\n\
             exit 0\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&stub).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&stub, perm).unwrap();

        let spawn = |req: &DownloadRequest, tx: Sender<DlEvent>| {
            let tools = Tools {
                ytdlp: Some(stub.clone()),
                // ffmpeg ENCIENDDE el bloque de subtítulos en download_args:
                // sin él, el suplantado jamás vería --embed-subs.
                ffmpeg: true,
                ..Default::default()
            };
            spawn_download(
                &tools,
                Mode::Fast,
                None,
                req,
                "https://www.youtube.com/watch?v=jNQXAC9IVRw",
                &tmp,
                move |ev| {
                    let _ = tx.send(ev);
                },
            )
            .unwrap()
        };

        let (tx, rx) = channel();
        let req = DownloadRequest::Video {
            max_height: Some(1080),
            container: Container::Mkv,
            prefer_h264: false,
            subtitles: Some(("es".into(), true)),
            metadata: false,
        };
        // 1.er lanzamiento: pide subtítulos y muere con el 429 literal.
        let _p1 = spawn(&req, tx);
        let mut fracaso = None;
        for _ in 0..200 {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(DlEvent::Failed(msg)) => {
                    fracaso = Some(msg);
                    break;
                }
                Ok(DlEvent::Finished(_)) => {
                    panic!("el 1.er lanzamiento no debía salir bien (pedía subtítulos)")
                }
                // Canal cerrado sin evento terminal: el proceso sigue vivo.
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Ok(_) => {}
            }
        }
        let fracaso = fracaso.expect("el 1.er lanzamiento debía fallar");
        assert_eq!(
            fracaso,
            crate::fail::Fail::Captions(CaptionFailure::RateLimited),
            "{fracaso:?}"
        );

        // 2.º lanzamiento: MISMO modo, petición degradada -> éxito con fichero.
        let (tx2, rx2) = channel();
        let _p2 = spawn(&req.effective_request(true), tx2);
        let mut final_ = None;
        for _ in 0..200 {
            if let Ok(ev) = rx2.recv_timeout(Duration::from_millis(100)) {
                match ev {
                    DlEvent::Finished(p) => {
                        final_ = Some(p);
                        break;
                    }
                    DlEvent::Failed(msg) => panic!("el 2.º lanzamiento falló: {msg:?}"),
                    _ => {}
                }
            }
        }
        let fichero = final_.expect("2.º lanzamiento debía acabar bien");
        assert!(fichero
            .as_deref()
            .unwrap_or(Path::new(""))
            .ends_with("capturas.mkv"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
