//! Vídeos descargados. yt-dlp pone el id del vídeo en el nombre del archivo
//! («Título [id].mp4», también con su plantilla por defecto), así que basta
//! con mirar las carpetas de descargas para saber qué vídeos se pueden ver
//! sin conexión. Cada carpeta se relee sólo si ha cambiado.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use crate::ids::ContentId;

const VIDEO_EXT: [&str; 6] = ["mp4", "mkv", "webm", "mov", "m4v", "avi"];
const AUDIO_EXT: [&str; 9] = [
    "m4a", "mp3", "opus", "ogg", "oga", "flac", "wav", "mka", "aac",
];

#[derive(Clone, Debug)]
pub struct LocalFile {
    pub id: String,
    pub path: PathBuf,
    pub title: String,
    pub audio_only: bool,
    pub size: u64,
    pub modified: SystemTime,
}

/// «Título [id].ext» → (título, id, sólo audio).
fn parse_name(name: &str) -> Option<(String, String, bool)> {
    let (stem, ext) = name.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    let audio = AUDIO_EXT.contains(&ext.as_str());
    if !audio && !VIDEO_EXT.contains(&ext.as_str()) {
        return None;
    }
    let (title, id) = stem.strip_suffix(']')?.rsplit_once('[')?;
    let valid = id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    valid.then(|| (title.trim_end().to_string(), id.to_string(), audio))
}

/// Id del vídeo de un archivo descargado.
pub fn id_of(path: &Path) -> Option<String> {
    path.file_name()?.to_str().and_then(parse_name).map(|n| n.1)
}

struct Scanned {
    mtime: SystemTime,
    files: Vec<LocalFile>,
}

fn scan(dir: &Path) -> Vec<LocalFile> {
    static CACHE: Mutex<Option<HashMap<PathBuf, Scanned>>> = Mutex::new(None);
    let Some(mtime) = dir.metadata().and_then(|m| m.modified()).ok() else {
        return Vec::new();
    };
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some(s) = cache.get(dir).filter(|s| s.mtime == mtime) {
        return s.files.clone();
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some((title, id, audio_only)) = name.to_str().and_then(parse_name) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        files.push(LocalFile {
            id,
            path: entry.path(),
            title,
            audio_only,
            size: meta.len(),
            modified,
        });
    }
    cache.insert(
        dir.to_path_buf(),
        Scanned {
            mtime,
            files: files.clone(),
        },
    );
    files
}

/// Lo descargado en esas carpetas, lo más reciente primero y un archivo por
/// vídeo (el de vídeo antes que el de sólo audio).
pub fn all(dirs: &[PathBuf]) -> Vec<LocalFile> {
    let mut files: Vec<LocalFile> = dirs.iter().flat_map(|d| scan(d)).collect();
    files.sort_by(|a, b| {
        a.audio_only
            .cmp(&b.audio_only)
            .then(b.modified.cmp(&a.modified))
    });
    let mut seen = std::collections::HashSet::new();
    files.retain(|f| seen.insert(f.id.clone()));
    files.sort_by_key(|f| std::cmp::Reverse(f.modified));
    files
}

/// Copia descargada de un vídeo (la de vídeo si hay; la de sólo audio, si
/// `audio` lo permite).
pub fn find(dirs: &[PathBuf], id: &str, audio: bool) -> Option<LocalFile> {
    dirs.iter()
        .flat_map(|d| scan(d))
        .filter(|f| f.id == id && (audio || !f.audio_only) && f.path.is_file())
        .min_by_key(|f| f.audio_only)
}

fn thumb_path(id: &ContentId) -> PathBuf {
    crate::util::app_data_dir()
        .join("thumbs")
        .join(format!("{}.jpg", id.cache_key()))
}

/// Miniatura de un vídeo descargado: la guardada (sirve sin conexión) o la
/// de la fuente.
pub fn thumbnail(id: &ContentId) -> String {
    let p = thumb_path(id);
    if p.is_file() {
        format!("file://{}", p.display())
    } else {
        crate::source::reg::get(id.source).thumb_url(id)
    }
}

/// Guarda las miniaturas que falten de esos vídeos (~15 KB cada una).
pub fn save_thumbs(ids: Vec<ContentId>) {
    let missing: Vec<ContentId> = ids
        .into_iter()
        .filter(|id| !thumb_path(id).is_file())
        .collect();
    if missing.is_empty() || crate::net::offline() {
        return;
    }
    std::thread::spawn(move || {
        let _ = std::fs::create_dir_all(thumb_path(&missing[0]).parent().unwrap());
        for id in missing {
            let Ok(bytes) =
                crate::youtube::fetch_bytes(&crate::source::reg::get(id.source).thumb_url(&id))
            else {
                return;
            };
            let _ = crate::util::write_atomic(&thumb_path(&id), &bytes);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbs_nombres_hostiles() {
        // Exigido por la revisión: ningún id puede salirse de thumbs/.
        // histÃ³rico: nombre DESNUDO (no se huerfanan las miniaturas viejas).
        let legacy = ContentId::from("jNQXAC9IVRw".to_string());
        assert_eq!(
            thumb_path(&legacy),
            crate::util::app_data_dir()
                .join("thumbs")
                .join("jNQXAC9IVRw.jpg")
        );
        // Hostiles: si escaparan, estarÃ­an fuera de thumbs/.
        for crudo in [
            "../x",
            "..%2F..%2Fx",
            "/etc/x",
            "sp ace/slash",
            "..",
            "a\\b",
            "",
            "foo:bar",
            "x/../y",
        ] {
            let cid = ContentId::from(crudo.to_string());
            let p = thumb_path(&cid);
            let dentro = p.starts_with(crate::util::app_data_dir().join("thumbs"));
            let padre = p.parent().unwrap();
            assert!(
                dentro && padre == crate::util::app_data_dir().join("thumbs"),
                "{crudo:?} -> {p:?} (padre {padre:?})"
            );
            let nombre = p.file_name().unwrap().to_string_lossy().into_owned();
            assert!(!nombre.contains('/'), "{crudo:?} -> {nombre:?}");
            assert!(nombre.ends_with(".jpg"), "{crudo:?} -> {nombre:?}");
        }
    }

    #[test]
    fn names() {
        assert_eq!(
            parse_name("Me at the zoo [jNQXAC9IVRw].mp4"),
            Some(("Me at the zoo".into(), "jNQXAC9IVRw".into(), false))
        );
        assert_eq!(
            parse_name("Canción [a-b_c123456].OPUS").map(|n| n.2),
            Some(true)
        );
        // Partes y temporales de yt-dlp, y nombres sin id.
        assert_eq!(parse_name("Vídeo [jNQXAC9IVRw].f137.mp4"), None);
        assert_eq!(parse_name("Vídeo [jNQXAC9IVRw].mp4.part"), None);
        assert_eq!(parse_name("Vídeo [jNQXAC9IVRw].temp.mp4"), None);
        assert_eq!(parse_name("Vacaciones [2024].mp4"), None);
    }
}
