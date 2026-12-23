//! Acceso a los portales XDG (D-Bus): ajustes de apariencia y selector de
//! carpetas nativo (el diálogo GTK del escritorio).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedValue, Value};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";

fn settings_proxy(conn: &Connection) -> zbus::Result<Proxy<'static>> {
    Proxy::new(conn, DEST, PATH, "org.freedesktop.portal.Settings")
}

fn unwrap_variant(v: OwnedValue) -> OwnedValue {
    // `Read` (v1) devuelve el valor envuelto en una variante extra.
    match &*v {
        Value::Value(inner) => inner.try_to_owned().unwrap_or(v),
        _ => v,
    }
}

pub struct Settings {
    conn: Connection,
}

impl Settings {
    pub fn connect() -> Option<Self> {
        Connection::session().ok().map(|conn| Self { conn })
    }

    pub fn read(&self, namespace: &str, key: &str) -> Option<OwnedValue> {
        let proxy = settings_proxy(&self.conn).ok()?;
        if let Ok(v) = proxy.call::<_, _, OwnedValue>("ReadOne", &(namespace, key)) {
            return Some(unwrap_variant(v));
        }
        proxy
            .call::<_, _, OwnedValue>("Read", &(namespace, key))
            .ok()
            .map(unwrap_variant)
    }

    /// 0 = sin preferencia, 1 = oscuro, 2 = claro.
    pub fn color_scheme(&self) -> Option<u32> {
        self.read("org.freedesktop.appearance", "color-scheme")
            .and_then(|v| v.downcast_ref::<u32>().ok())
    }

    pub fn accent_color(&self) -> Option<(f64, f64, f64)> {
        let v = self.read("org.freedesktop.appearance", "accent-color")?;
        let (r, g, b) = v.downcast_ref::<(f64, f64, f64)>().ok()?;
        ((0.0..=1.0).contains(&r) && (0.0..=1.0).contains(&g) && (0.0..=1.0).contains(&b))
            .then_some((r, g, b))
    }
}

/// Llama a `on_change` (desde un hilo propio) cada vez que cambia un ajuste
/// de apariencia o de interfaz del escritorio.
pub fn watch_settings(on_change: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let Ok(conn) = Connection::session() else {
            return;
        };
        let Ok(proxy) = settings_proxy(&conn) else {
            return;
        };
        let Ok(signals) = proxy.receive_signal("SettingChanged") else {
            return;
        };
        for msg in signals {
            let Ok((ns, _key, _v)) = msg.body().deserialize::<(String, String, OwnedValue)>()
            else {
                continue;
            };
            if ns.starts_with("org.freedesktop.appearance") || ns.contains("interface") {
                on_change();
            }
        }
    });
}

/// Abre el selector de carpetas del escritorio (bloqueante).
/// Devuelve `Err(())` si no se pudo mostrar ningún diálogo.
pub fn choose_folder(
    parent_window: Option<String>,
    title: &str,
    current: &Path,
) -> Result<Option<PathBuf>, ()> {
    match portal_choose_folder(parent_window.as_deref().unwrap_or(""), title, current) {
        Ok(r) => return Ok(r),
        Err(e) => {
            eprintln!("yt-mpv: portal de ficheros no disponible ({e}), probando zenity/kdialog")
        }
    }
    let attempt = |cmd: &mut Command| -> Option<Option<PathBuf>> {
        let out = cmd.output().ok()?;
        if out.status.code() == Some(1) && out.stdout.is_empty() {
            return Some(None); // cancelado
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        out.status
            .success()
            .then(|| (!s.is_empty()).then(|| PathBuf::from(s)))
    };
    if let Some(r) = attempt(
        Command::new("zenity")
            .args([
                "--file-selection",
                "--directory",
                "--title",
                title,
                "--filename",
            ])
            .arg(format!("{}/", current.display())),
    ) {
        return Ok(r);
    }
    if let Some(r) = attempt(
        Command::new("kdialog")
            .arg("--getexistingdirectory")
            .arg(current)
            .args(["--title", title]),
    ) {
        return Ok(r);
    }
    Err(())
}

fn portal_choose_folder(
    parent: &str,
    title: &str,
    current: &Path,
) -> zbus::Result<Option<PathBuf>> {
    let conn = Connection::session()?;
    let sender = conn
        .unique_name()
        .map(|n| n.as_str().trim_start_matches(':').replace('.', "_"))
        .ok_or_else(|| zbus::Error::Failure(t!("sin nombre único").into()))?;
    let token = format!(
        "ytmpv{}",
        std::process::id() ^ (std::time::UNIX_EPOCH.elapsed().unwrap().subsec_nanos())
    );
    let request_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");

    // Suscribirse antes de llamar para no perder la respuesta.
    let request = Proxy::new(&conn, DEST, request_path, "org.freedesktop.portal.Request")?;
    let mut responses = request.receive_signal("Response")?;

    let mut folder = current.as_os_str().as_encoded_bytes().to_vec();
    folder.push(0);
    let mut opts: HashMap<&str, Value> = HashMap::new();
    opts.insert("handle_token", Value::from(token.as_str()));
    opts.insert("directory", Value::from(true));
    opts.insert("modal", Value::from(true));
    opts.insert("accept_label", Value::from("Seleccionar"));
    opts.insert("current_folder", Value::from(folder));

    let chooser = Proxy::new(&conn, DEST, PATH, "org.freedesktop.portal.FileChooser")?;
    let _handle: zbus::zvariant::OwnedObjectPath =
        chooser.call("OpenFile", &(parent, title, opts))?;

    let Some(msg) = responses.next() else {
        return Ok(None);
    };
    let (code, results) = msg
        .body()
        .deserialize::<(u32, HashMap<String, OwnedValue>)>()?;
    if code != 0 {
        return Ok(None);
    }
    let uris: Vec<String> = results
        .get("uris")
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| Vec::<String>::try_from(v).ok())
        .unwrap_or_default();
    Ok(uris.first().and_then(|u| file_uri_to_path(u)))
}

/// Convierte una ruta en URI `file://` codificando los bytes no seguros (RFC 3986).
fn path_to_file_uri(path: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path = rest.find('/').map(|i| &rest[i..])?;
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(
        crate::util::percent_decode(path),
    )))
}

/// Abre un fichero o carpeta con la aplicación predeterminada.
pub fn open_path(path: &Path) {
    let _ = Command::new("xdg-open").arg(path).spawn().map(|mut c| {
        std::thread::spawn(move || c.wait());
    });
}

/// Muestra un fichero seleccionado en el gestor de archivos (o abre su carpeta).
pub fn reveal_path(path: &Path) {
    let uri = path_to_file_uri(path);
    let shown = Connection::session().ok().and_then(|conn| {
        conn.call_method(
            Some("org.freedesktop.FileManager1"),
            "/org/freedesktop/FileManager1",
            Some("org.freedesktop.FileManager1"),
            "ShowItems",
            &(vec![uri.as_str()], ""),
        )
        .ok()
    });
    if shown.is_none() {
        open_path(path.parent().unwrap_or(path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_roundtrip() {
        let p = std::path::Path::new("/home/u/Descargas/Vídeo #1 [abc] 50%.mp4");
        let uri = path_to_file_uri(p);
        assert_eq!(
            uri,
            "file:///home/u/Descargas/V%C3%ADdeo%20%231%20%5Babc%5D%2050%25.mp4"
        );
        assert_eq!(file_uri_to_path(&uri).as_deref(), Some(p));
    }
}
