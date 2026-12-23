//! Utilidades comunes: carpetas XDG, archivos JSON y texto de direcciones.

use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Serialize};

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn xdg(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(default))
}

pub fn config_home() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

pub fn data_home() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share")
}

pub fn cache_home() -> PathBuf {
    xdg("XDG_CACHE_HOME", ".cache")
}

/// Segundos desde 1970.
/// Carpetas de la app dentro de las del usuario.
pub fn app_config_dir() -> PathBuf {
    config_home().join(APP)
}

pub fn app_data_dir() -> PathBuf {
    data_home().join(APP)
}

pub fn app_cache_dir() -> PathBuf {
    cache_home().join(APP)
}

const APP: &str = "yt-mpv";

pub fn now_unix() -> i64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |d| d.as_secs() as i64)
}

/// Tiempo desde que se escribió el archivo (None si no existe).
pub fn file_age(path: &Path) -> Option<std::time::Duration> {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()?
        .elapsed()
        .ok()
}

/// Lee un archivo JSON; si falta o no es válido, el valor por defecto.
pub fn load_json<T: DeserializeOwned + Default>(path: &Path) -> T {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Guarda un archivo JSON sin dejarlo a medias si algo falla.
pub fn save_json<T: Serialize>(path: &Path, value: &T) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_vec_pretty(value) {
        let _ = write_atomic(path, &json);
    }
}

/// Escribe el archivo de una vez (en otro y luego renombrándolo): quien lo
/// lea a la vez nunca lo ve a medias.
pub fn write_durable(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    {
        let mut f = std::fs::File::create(&part)?;
        f.write_all(data)?;
        // Volcado a disco ANTES del rename: sin él un corte de luz deja un
        // fichero a medias (y aquí guardan el estado de la sesión).
        f.sync_all()?;
    }
    std::fs::rename(&part, path)
}

pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    std::fs::write(&part, data)?;
    std::fs::rename(&part, path)
}

pub fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let Some(v) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// Valor (sin decodificar) del parámetro `name` de una URL completa («…?a=1&t=90»).
pub fn url_param<'a>(url: &'a str, name: &str) -> Option<&'a str> {
    query_param(url.split_once(['?', '#'])?.1, name)
}

pub fn query_param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query
        .split('#')
        .next()?
        .split('&')
        .find_map(|kv| kv.strip_prefix(name)?.strip_prefix('='))
}
