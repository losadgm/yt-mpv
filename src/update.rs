//! Versiones nuevas de la propia aplicación, desde las publicadas en GitHub.
//!
//! El repositorio es público: no hace falta cuenta ni ningún otro programa. Donde se
//! puede, la versión nueva se instala sola y se usa al volver a abrir.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Al abrir se deja primero que se dibuje todo.
const FIRST: Duration = Duration::from_secs(8);
const EVERY: Duration = Duration::from_secs(3600);
const ANSWER: Duration = Duration::from_secs(20);
const DOWNLOAD: Duration = Duration::from_secs(900);
/// Ocupa unos 30 MB: algo mayor no puede ser la aplicación.
const LARGEST: u64 = 200 << 20;

/// Una versión publicada, con el archivo que le va a este equipo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub file: String,
    pub url: String,
    /// Suma SHA-256 del archivo, en hexadecimal.
    pub sum: String,
}

/// De dónde salen las versiones, y cómo se avisa de ellas.
pub trait Hub: Send + Sync + std::fmt::Debug {
    /// La última publicada, si hay alguna para este equipo.
    fn latest(&self) -> Result<Option<Release>, String>;
    /// Puede instalarla sin pedir permiso.
    fn alone(&self) -> bool;
    /// La descarga, la comprueba y la pone en lugar de la actual.
    fn install(&self, r: &Release) -> Result<(), String>;
    /// Aviso del escritorio. Llama a `chosen` si se pulsa.
    fn announce(&self, version: &str, chosen: Box<dyn FnOnce() + Send>);
}

pub enum Ask {
    /// Lo pide la persona: quiere saber el resultado, sea cual sea.
    Check,
    Install,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Told {
    Checking,
    /// Hay una nueva. `asked`: se había pedido mirarlo.
    New {
        version: String,
        asked: bool,
    },
    /// Se tiene la última. Solo se dice si se había pedido.
    Current,
    Installing(String),
    /// Se usará al volver a abrir.
    Ready(String),
    Failed(String),
}

pub fn start(hub: Arc<dyn Hub>, tell: impl Fn(Told) + Send + 'static) -> Sender<Ask> {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("actualizar".into())
        .spawn(move || run(&*hub, &rx, &tell, FIRST))
        .expect("no se pudo crear el hilo de las actualizaciones");
    tx
}

fn run(hub: &dyn Hub, rx: &Receiver<Ask>, tell: &dyn Fn(Told), first: Duration) {
    let mut wait = first;
    let mut found: Option<Release> = None;
    loop {
        let ask = match rx.recv_timeout(wait) {
            Ok(a) => Some(a),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        wait = EVERY;
        if matches!(ask, Some(Ask::Install)) {
            let Some(r) = &found else { continue };
            tell(Told::Installing(r.version.clone()));
            match hub.install(r) {
                Ok(()) => {
                    tell(Told::Ready(r.version.clone()));
                    // Ya está puesta: no hay nada más que mirar hasta reabrir.
                    return;
                }
                Err(e) => tell(Told::Failed(e)),
            }
            continue;
        }
        let asked = ask.is_some();
        if asked {
            tell(Told::Checking);
        }
        match hub.latest() {
            Ok(Some(r)) if newer(&r.version, env!("CARGO_PKG_VERSION")) => {
                let version = r.version.clone();
                if !asked && hub.alone() && found.as_ref() != Some(&r) {
                    match hub.install(&r) {
                        Ok(()) => return tell(Told::Ready(version)),
                        // Queda la opción de instalarla a mano, que dirá qué pasa.
                        Err(e) => eprintln!("yt-mpv: no se pudo actualizar: {e}"),
                    }
                }
                // De cada versión se avisa una vez.
                if asked || found.as_ref() != Some(&r) {
                    tell(Told::New { version, asked });
                }
                found = Some(r);
            }
            Ok(_) if asked => tell(Told::Current),
            Err(e) if asked => tell(Told::Failed(e)),
            Ok(_) => {}
            Err(e) => eprintln!("yt-mpv: no se pudo buscar una versión nueva: {e}"),
        }
    }
}

fn newer(a: &str, b: &str) -> bool {
    let read = |v: &str| -> Option<[u32; 3]> {
        let parts: Result<Vec<u32>, _> = v.split('.').map(str::parse).collect();
        parts.ok()?.try_into().ok()
    };
    matches!((read(a), read(b)), (Some(a), Some(b)) if a > b)
}

/// Las publicadas en el repositorio de la aplicación.
#[derive(Debug)]
pub struct GitHub {
    /// Al sustituirlo, el sistema ya no sabría decir cuál era.
    exe: PathBuf,
}

impl GitHub {
    pub fn new(exe: PathBuf) -> Self {
        // Windows no deja borrar un programa abierto: queda para la siguiente vez.
        let _ = std::fs::remove_file(old(&exe));
        Self { exe }
    }

    /// Instalada con el gestor de paquetes: se actualiza también con él.
    fn packaged(&self) -> bool {
        cfg!(target_os = "linux") && self.exe.starts_with("/usr/bin")
    }

    fn file(&self, version: &str) -> String {
        if self.packaged() {
            return format!("yt-mpv_{version}_amd64.deb");
        }
        let suffix = std::env::consts::EXE_SUFFIX;
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        format!("yt-mpv-{os}-{arch}{suffix}")
    }
}

fn old(exe: &Path) -> PathBuf {
    exe.with_extension("anterior")
}

fn repo() -> &'static str {
    env!("CARGO_PKG_REPOSITORY").trim_start_matches("https://github.com/")
}

fn agent(patience: Duration) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(patience))
        .https_only(true)
        .http_status_as_error(false)
        .user_agent("desktop-updater/1");
    config.build().into()
}

fn get(url: &str, patience: Duration) -> Result<ureq::http::Response<ureq::Body>, String> {
    let sent = agent(patience).get(url).call();
    let reply = sent.map_err(|e| match e {
        ureq::Error::Timeout(_) => t!("GitHub tarda demasiado. Prueba más tarde.").to_owned(),
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Io(_) => {
            t!("No se puede conectar con GitHub.").into()
        }
        e => t!("No se puede preguntar a GitHub: {}", e),
    })?;
    match reply.status().as_u16() {
        200 | 404 => Ok(reply),
        403 | 429 => {
            Err(t!("GitHub no admite más consultas por ahora. Prueba en una hora.").into())
        }
        n => Err(t!("GitHub no responde bien (error {}).", n)),
    }
}

/// Sin que en Windows se abra una consola.
fn quiet(program: &Path) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

fn read_release(v: &Value, file: impl Fn(&str) -> String) -> Option<Release> {
    let version = v["tag_name"].as_str()?.trim_start_matches('v').to_owned();
    let file = file(&version);
    let assets = v["assets"].as_array()?;
    let asset = assets.iter().find(|a| a["name"] == file.as_str())?;
    let sum = asset["digest"]
        .as_str()?
        .strip_prefix("sha256:")?
        .to_owned();
    let url = asset["browser_download_url"].as_str()?.to_owned();
    Some(Release {
        version,
        file,
        url,
        sum,
    })
}

fn download(url: &str, to: &Path) -> Result<(), String> {
    let mut reply = get(url, DOWNLOAD)?;
    if reply.status().as_u16() != 200 {
        return Err(t!("GitHub ya no tiene esa versión. Prueba más tarde.").into());
    }
    let mut from = reply.body_mut().with_config().limit(LARGEST).reader();
    std::fs::File::create(to)
        .and_then(|mut to| std::io::copy(&mut from, &mut to))
        .map_err(|e| t!("No se pudo descargar la versión nueva: {}", e))?;
    Ok(())
}

fn check_sum(path: &Path, sum: &str) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| t!("No se pudo leer la descarga: {}", e))?;
    let found: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if found.eq_ignore_ascii_case(sum) {
        Ok(())
    } else {
        Err(t!("La descarga ha llegado dañada. Prueba otra vez.").into())
    }
}

/// Pone un programa en lugar de otro que puede estar abierto.
fn swap(new: &Path, exe: &Path) -> std::io::Result<()> {
    if cfg!(windows) {
        let old = old(exe);
        let _ = std::fs::remove_file(&old);
        std::fs::rename(exe, &old)?;
        // Si falla, se deja como estaba.
        return std::fs::rename(new, exe).inspect_err(|_| {
            let _ = std::fs::rename(&old, exe);
        });
    }
    std::fs::rename(new, exe)
}

/// Que el programa nuevo se abre aquí y es el que dice ser.
fn try_out(new: &Path, version: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(new, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| t!("No se pudo preparar la versión nueva: {}", e))?;
    }
    let said = quiet(new).arg("--version").output();
    let said = said.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    match said {
        Ok(s) if s == format!("YT-MPV {version}") => Ok(()),
        _ => Err(t!("La versión nueva no funciona en este equipo. Se queda la actual.").into()),
    }
}

impl Hub for GitHub {
    fn latest(&self) -> Result<Option<Release>, String> {
        let url = format!("https://api.github.com/repos/{}/releases/latest", repo());
        let mut reply = get(&url, ANSWER)?;
        if reply.status().as_u16() == 404 {
            return Ok(None);
        }
        let v = reply.body_mut().read_json();
        let v = v.map_err(|_| t!("GitHub ha contestado algo que no se entiende.").to_owned())?;
        Ok(read_release(&v, |version| self.file(version)))
    }

    fn alone(&self) -> bool {
        !self.packaged()
    }

    fn install(&self, r: &Release) -> Result<(), String> {
        let folder = if self.packaged() {
            std::env::temp_dir()
        } else {
            // En el mismo disco, para cambiarlo de golpe.
            self.exe.parent().unwrap_or(Path::new(".")).to_owned()
        };
        let folder = tempfile::Builder::new()
            .prefix(".yt-mpv-")
            .tempdir_in(folder)
            .map_err(|e| t!("No se puede escribir donde está la aplicación: {}", e))?;
        let new = folder.path().join(&r.file);
        download(&r.url, &new)?;
        check_sum(&new, &r.sum)?;
        if self.packaged() {
            // El sistema pide la contraseña en su propia ventana.
            let o = Command::new("pkexec")
                .args(["/usr/bin/apt-get", "install", "-y"])
                .arg(&new)
                .output()
                .map_err(|e| t!("No se pudo pedir permiso para instalar: {}", e))?;
            return match o.status.code() {
                Some(0) => Ok(()),
                Some(126) => Err(t!("Se ha cancelado la instalación.").into()),
                _ => {
                    let text = String::from_utf8_lossy(&o.stderr);
                    let last = text.lines().rfind(|l| !l.trim().is_empty());
                    Err(t!(
                        "No se pudo instalar: {}",
                        last.unwrap_or(t!("sin permiso"))
                    ))
                }
            };
        }
        try_out(&new, &r.version)?;
        swap(&new, &self.exe).map_err(|e| t!("No se pudo cambiar la aplicación: {}", e))
    }

    fn announce(&self, version: &str, chosen: Box<dyn FnOnce() + Send>) {
        let text = t!("YT-MPV {} está disponible", version);
        // Se queda esperando a que se pulse.
        std::thread::spawn(move || {
            let mut n = notify_rust::Notification::new();
            n.appname("YT-MPV")
                .summary(&text)
                .body(t!("Pulsa para actualizar. También está en el menú."))
                .icon("yt-mpv");
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                n.hint(notify_rust::Hint::DesktopEntry("yt-mpv".into()))
                    .action("default", t!("Actualizar"))
                    .action("actualizar", t!("Actualizar"));
                match n.show() {
                    Ok(shown) => {
                        let mut chosen = Some(chosen);
                        shown.wait_for_action(|a| {
                            if a == "__closed" {
                                return;
                            }
                            if let Some(f) = chosen.take() {
                                f();
                            }
                        });
                    }
                    Err(e) => eprintln!("yt-mpv: no se pudo avisar en el escritorio: {e}"),
                }
            }
            #[cfg(not(all(unix, not(target_os = "macos"))))]
            {
                drop(chosen);
                if let Err(e) = n.show() {
                    eprintln!("yt-mpv: no se pudo avisar en el escritorio: {e}");
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compara_versiones() {
        assert!(newer("0.10.0", "0.9.9"));
        assert!(!newer("0.2.0", "0.2.0") && !newer("0.1.9", "0.2.0"));
        assert!(!newer("0.3.0-beta", "0.2.0") && !newer("", "0.2.0"));
    }

    #[test]
    fn elige_el_archivo_de_este_equipo() {
        let v = json!({"tag_name": "v0.3.0", "assets": [
            {"name": "yt-mpv_0.3.0_amd64.deb", "digest": "sha256:aa", "browser_download_url": "https://x/a"},
            {"name": "yt-mpv-linux-x86_64", "digest": "sha256:bb", "browser_download_url": "https://x/b"},
            {"name": "sin-suma", "digest": null, "browser_download_url": "https://x/c"}]});
        let packaged = GitHub {
            exe: "/usr/bin/yt-mpv".into(),
        };
        if cfg!(target_os = "linux") {
            let r = read_release(&v, |v| packaged.file(v)).unwrap();
            assert_eq!((r.version.as_str(), r.sum.as_str()), ("0.3.0", "aa"));
        }
        let r = read_release(&v, |_| "yt-mpv-linux-x86_64".into()).unwrap();
        assert_eq!((r.sum.as_str(), r.url.as_str()), ("bb", "https://x/b"));
        assert_eq!(read_release(&v, |_| "sin-suma".into()), None);
        assert_eq!(read_release(&v, |_| "otro".into()), None);
    }

    /// Una estantería con una versión nueva, que falla al instalarla si está rota.
    #[derive(Debug)]
    struct Shelf {
        alone: bool,
        broken: bool,
    }

    impl Hub for Shelf {
        fn latest(&self) -> Result<Option<Release>, String> {
            let x = || "x".to_owned();
            Ok(Some(Release {
                version: "99.0.0".into(),
                file: x(),
                url: x(),
                sum: x(),
            }))
        }
        fn alone(&self) -> bool {
            self.alone
        }
        fn install(&self, _: &Release) -> Result<(), String> {
            if self.broken {
                Err("rota".into())
            } else {
                Ok(())
            }
        }
        fn announce(&self, _: &str, _: Box<dyn FnOnce() + Send>) {}
    }

    #[test]
    fn se_instala_sola_donde_puede() {
        let told = |alone, broken| {
            let (tx, rx) = channel();
            let (ask, asks) = channel();
            let hub = Shelf { alone, broken };
            std::thread::spawn(move || {
                run(&hub, &asks, &|t| drop(tx.send(t)), Duration::ZERO);
            });
            let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let more = rx.recv_timeout(Duration::from_millis(50)).is_ok();
            drop(ask);
            (first, more)
        };
        let new = Told::New {
            version: "99.0.0".into(),
            asked: false,
        };
        assert_eq!(told(true, false), (Told::Ready("99.0.0".into()), false));
        assert_eq!(told(true, true), (new.clone(), false));
        assert_eq!(told(false, false), (new, false));
    }

    #[test]
    fn una_descarga_danada_no_vale() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x");
        std::fs::write(&file, "abc").unwrap();
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(check_sum(&file, sum).is_ok());
        assert!(check_sum(&file, &sum.replace('b', "c")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn solo_se_cambia_por_una_que_funcione() {
        let dir = tempfile::tempdir().unwrap();
        let (new, exe) = (dir.path().join("nueva"), dir.path().join("actual"));
        std::fs::write(&exe, "vieja").unwrap();
        std::fs::write(&new, "#!/bin/sh\necho YT-MPV 9.0.0\n").unwrap();
        assert!(try_out(&new, "9.0.1").is_err());
        try_out(&new, "9.0.0").unwrap();
        swap(&new, &exe).unwrap();
        assert!(std::fs::read_to_string(&exe).unwrap().contains("9.0.0"));
    }

    /// Con el repositorio de verdad: `cargo test publicada -- --ignored`.
    #[test]
    #[ignore = "necesita red"]
    fn la_publicada_se_instala() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("yt-mpv");
        std::fs::write(&exe, "vieja").unwrap();
        let hub = GitHub::new(exe.clone());
        let r = hub.latest().unwrap().expect("no hay ninguna publicada");
        hub.install(&r).unwrap();
        try_out(&exe, &r.version).unwrap();
    }
}
