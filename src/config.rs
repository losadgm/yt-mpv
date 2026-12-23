//! Preferencias persistentes (~/.config/yt-mpv/config.json).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::util;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub download_dir: Option<PathBuf>,
    /// Otras carpetas en las que se ha descargado algo (ver `library_dirs`).
    pub library_dirs: Vec<PathBuf>,
    pub volume: f64,
    /// Calidad de reproducción: 0 automática, -1 sólo audio, N altura máxima.
    pub playback_height: i32,
    pub video_max_height: u32,
    pub video_container: i32,
    pub prefer_h264: bool,
    pub embed_subs: bool,
    pub embed_meta: bool,
    pub audio_format: i32,
    pub audio_quality: i32,
    pub sidebar_visible: bool,
    /// 0 relacionados · 1 descargas.
    pub sidebar_mode: i32,
    /// Subtítulos preferidos en el reproductor: idioma («es»), «orig»
    /// (automáticos del idioma original) o vacío (desactivados).
    pub subtitle_pref: String,
    pub subtitle_style: SubStyle,
    /// Canales seguidos (sin cuenta: sólo en este equipo).
    pub subscriptions: Vec<Subscription>,
    pub window_width: f32,
    pub window_height: f32,
    /// Ampliación de toda la interfaz (1 = la del escritorio).
    pub zoom: f32,
    /// Ancho mínimo de las tarjetas de vídeo.
    pub thumb_size: f32,
    pub panel_width: f32,
    pub hide_shorts: bool,
    /// Rendimiento del vídeo: 0 automático, 1 máxima calidad, 2 ligero.
    pub performance: i32,
    /// El modo automático ha visto que el equipo no da abasto (ver
    /// `check_frame_drops`).
    pub slow_since: u64,
    /// Protección contra bloqueos (ver `potoken`).
    pub antibot: bool,
    /// Idioma de la interfaz (ver `i18n::LANGUAGES`).
    pub language: String,
    /// Barra lateral abierta (si no, plegada: sólo iconos).
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    /// Navegador del que se toma la sesión de YouTube (nombre y carpeta).
    pub account_browser: Option<(String, PathBuf)>,
    pub ytdlp_cache: Option<(PathBuf, u64, String)>,
    /// Última comprobación automática de actualizaciones de yt-dlp (Unix, s).
    pub ytdlp_checked: i64,
}

/// Aspecto de los subtítulos en el reproductor.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct SubStyle {
    /// Tamaño relativo (1 = el normal).
    pub scale: f32,
    /// Color del texto («#RRGGBB»).
    pub color: String,
    /// Contorno oscuro alrededor de las letras.
    pub outline: bool,
    /// Caja oscura detrás del texto y su opacidad (0–1).
    pub background: bool,
    pub background_opacity: f32,
    /// Altura: 100 abajo del todo; menos, más arriba.
    pub position: i32,
}

impl Default for SubStyle {
    fn default() -> Self {
        Self {
            scale: 1.0,
            color: "#FFFFFF".into(),
            outline: true,
            background: false,
            background_opacity: 0.6,
            position: 100,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Subscription {
    pub id: String,
    pub name: String,
    pub avatar: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            download_dir: None,
            library_dirs: Vec::new(),
            volume: 80.0,
            playback_height: 0,
            video_max_height: 1080,
            video_container: 0,
            prefer_h264: false,
            embed_subs: false,
            embed_meta: true,
            audio_format: 0,
            audio_quality: 0,
            sidebar_visible: true,
            sidebar_mode: 0,
            subtitle_pref: String::new(),
            subtitle_style: SubStyle::default(),
            subscriptions: Vec::new(),
            window_width: 1180.0,
            window_height: 720.0,
            zoom: 1.0,
            thumb_size: 232.0,
            panel_width: 390.0,
            hide_shorts: false,
            performance: 0,
            slow_since: 0,
            antibot: false,
            language: "es".into(),
            sidebar_open: true,
            sidebar_width: 236.0,
            account_browser: None,
            ytdlp_cache: None,
            ytdlp_checked: 0,
        }
    }
}

fn path() -> PathBuf {
    util::app_config_dir().join("config.json")
}

impl Config {
    pub fn load() -> Self {
        util::load_json(&path())
    }

    pub fn save(&self) {
        util::save_json(&path(), self);
    }

    pub fn download_dir(&self) -> PathBuf {
        self.download_dir
            .clone()
            .filter(|d| d.is_dir())
            .unwrap_or_else(default_download_dir)
    }

    /// Carpetas en las que buscar lo descargado: la actual, la de por defecto
    /// y las que se usaron antes.
    pub fn library_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.download_dir()];
        for d in [default_download_dir()]
            .into_iter()
            .chain(self.library_dirs.iter().cloned())
        {
            if !dirs.contains(&d) && d.is_dir() {
                dirs.push(d);
            }
        }
        dirs
    }
}

/// Carpeta de descargas XDG (p. ej. ~/Descargas).
pub fn default_download_dir() -> PathBuf {
    let home = util::home();
    if let Ok(text) = std::fs::read_to_string(util::config_home().join("user-dirs.dirs")) {
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("XDG_DOWNLOAD_DIR=") {
                let v = v
                    .trim()
                    .trim_matches('"')
                    .replace("$HOME", &home.to_string_lossy());
                let p = PathBuf::from(v);
                if p.is_dir() {
                    return p;
                }
            }
        }
    }
    for d in ["Descargas", "Downloads"] {
        if home.join(d).is_dir() {
            return home.join(d);
        }
    }
    home
}

/// Abrevia rutas bajo $HOME como "~/…".
pub fn pretty_path(p: &std::path::Path) -> String {
    let home = util::home();
    match p.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}
