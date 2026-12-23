//! Protección contra bloqueos (opcional): YouTube pide a los navegadores un
//! «PO token», que sale de ejecutar su código antirrobots (BotGuard). Sin él,
//! a veces pide confirmar que no se es un robot o corta los vídeos (403).
//!
//! Lo genera bgutil-pot (jim60105/bgutil-ytdlp-pot-provider-rs, GPL-3.0): un
//! ejecutable de ~50 MB que no va en el paquete; se descarga sólo si se activa,
//! con la suma SHA-256 fijada. yt-dlp lo llama con su complemento cuando
//! YouTube bloquea (menos de un segundo y ~80 MB de RAM mientras tanto; ver
//! `ytdlp::Tools::mode_options`).

use std::path::{Path, PathBuf};

const RELEASE: &str =
    "https://github.com/jim60105/bgutil-ytdlp-pot-provider-rs/releases/download/v0.8.1";
const BIN: (&str, &str) = (
    "bgutil-pot-linux-x86_64",
    "e7c264a574fa2705b6e5dc62283a8a4e80130f27b9d7e9df44e6b09aa6151a87",
);
const PLUGIN: (&str, &str) = (
    "bgutil-ytdlp-pot-provider-rs.zip",
    "99fd83b98fa93b193d6a3b69dc74410d76e7a2b889868c54d16121cac9060344",
);

fn dir() -> PathBuf {
    crate::util::app_data_dir().join("antibot")
}

/// El ejecutable y la carpeta de complementos de yt-dlp (con el .zip), si
/// están descargados.
pub fn files() -> Option<(PathBuf, PathBuf)> {
    let (bin, plugins) = (dir().join("bgutil-pot"), dir().join("plugins"));
    (bin.is_file() && plugins.join("bgutil-pot.zip").is_file()).then_some((bin, plugins))
}

/// Sólo en x86-64: es para lo único que hay ejecutable.
pub fn supported() -> bool {
    cfg!(all(target_os = "linux", target_arch = "x86_64"))
}

/// Descarga y comprueba los dos archivos (puede tardar: no en el hilo de la
/// interfaz).
pub fn install() -> Result<(), String> {
    if !supported() {
        return Err(t!("sólo está disponible para equipos de 64 bits (x86-64)").into());
    }
    let dir = dir();
    std::fs::create_dir_all(dir.join("plugins")).map_err(|e| e.to_string())?;
    let bin = dir.join("bgutil-pot");
    fetch(BIN, &bin)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())?;
    fetch(PLUGIN, &dir.join("plugins").join("bgutil-pot.zip"))
}

/// Borra lo descargado (al desactivarla).
pub fn remove() {
    let _ = std::fs::remove_dir_all(dir());
}

fn fetch((name, sum): (&str, &str), dest: &Path) -> Result<(), String> {
    let part = dest.with_extension("part");
    crate::youtube::download_to(&format!("{RELEASE}/{name}"), &part)?;
    if sha256(&part).as_deref() != Some(sum) {
        let _ = std::fs::remove_file(&part);
        return Err(
            t!("el archivo descargado no es el esperado (la suma SHA-256 no coincide)").into(),
        );
    }
    std::fs::rename(&part, dest).map_err(|e| e.to_string())
}

fn sha256(path: &Path) -> Option<String> {
    let out = std::process::Command::new("sha256sum")
        .arg(path)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    out.status
        .success()
        .then(|| text.split_whitespace().next().unwrap_or("").to_string())
}
