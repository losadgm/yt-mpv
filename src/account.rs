//! Cuenta de Google, sin navegador embebido (pesaría decenas de MB). Hay dos
//! formas:
//!
//! - Con un código, como la app de YouTube de las teles: el usuario lo
//!   confirma en google.com/device desde el móvil o cualquier navegador y la
//!   app recibe un permiso (token OAuth). No depende de qué navegador haya en
//!   el equipo.
//! - Con la sesión de un navegador de este equipo: yt-dlp lee sus cookies
//!   (descifra las de Chrome y derivados) y la app se queda sólo con las de
//!   youtube.com. Es la que sirve a yt-dlp para vídeos con restricción de edad.
//!
//! Lo guardado sólo lo puede leer el usuario.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

use crate::util::{home, now_unix};

/// Sesión con la que se piden las páginas de YouTube.
#[derive(Clone, Debug)]
pub enum Auth {
    /// Cookies de un navegador.
    Cookies(Session),
    /// Permiso del inicio con código.
    Code(Token),
}

impl Auth {
    /// La guardada (primero la del código).
    pub fn load() -> Option<Auth> {
        Token::load()
            .map(Auth::Code)
            .or_else(|| Session::load().map(Auth::Cookies))
    }
}

// --- Inicio con código --------------------------------------------------------

/// Cliente de la app de YouTube de las teles (públicos: van en la propia app).
const TV_CLIENT_ID: &str =
    "861556708454-d6dlm3lh05idd8npek18k6be8ba3oc68.apps.googleusercontent.com";
const TV_CLIENT_SECRET: &str = "SboVhoG9s0rNafixCSGGKXAT";
const TV_SCOPE: &str = "http://gdata.youtube.com https://www.googleapis.com/auth/youtube";
const OAUTH: &str = "https://www.youtube.com/o/oauth2";

/// Código que el usuario confirma en `url`.
#[derive(Clone, Debug)]
pub struct DeviceCode {
    pub user_code: String,
    pub url: String,
    device_code: String,
    pub interval: u64,
    pub expires_in: u64,
}

pub fn request_code() -> Result<DeviceCode, String> {
    let device_id = std::fs::read_to_string("/proc/sys/kernel/random/uuid").unwrap_or_default();
    let v = crate::youtube::post_json(
        &format!("{OAUTH}/device/code"),
        &json!({ "client_id": TV_CLIENT_ID, "scope": TV_SCOPE, "device_id": device_id.trim(), "device_model": "ytlr::" }),
    )?;
    let field = |k: &str| v[k].as_str().map(str::to_string);
    match (field("user_code"), field("device_code")) {
        (Some(user_code), Some(device_code)) => Ok(DeviceCode {
            user_code,
            device_code,
            url: field("verification_url")
                .unwrap_or_else(|| "https://www.google.com/device".into()),
            interval: v["interval"].as_u64().unwrap_or(5).clamp(2, 30),
            expires_in: v["expires_in"].as_u64().unwrap_or(1800),
        }),
        _ => Err(oauth_error(&v, t!("Google no ha dado ningún código"))),
    }
}

pub enum Poll {
    /// Aún no se ha confirmado; `true`: hay que preguntar más despacio.
    Waiting(bool),
    Done(Token),
    Failed(String),
}

/// Pregunta si el usuario ya ha confirmado el código.
pub fn poll(code: &DeviceCode) -> Poll {
    let body = json!({
        "client_id": TV_CLIENT_ID,
        "client_secret": TV_CLIENT_SECRET,
        "code": code.device_code,
        "grant_type": "http://oauth.net/grant_type/device/1.0",
    });
    let v = match crate::youtube::post_json(&format!("{OAUTH}/token"), &body) {
        Ok(v) => v,
        // Sin conexión un momento: se vuelve a preguntar.
        Err(_) => return Poll::Waiting(false),
    };
    match v["error"].as_str() {
        None => match Token::from_response(&v, None) {
            Some(t) => Poll::Done(t),
            None => Poll::Failed(oauth_error(&v, t!("Respuesta de Google no válida"))),
        },
        Some("authorization_pending") => Poll::Waiting(false),
        Some("slow_down") => Poll::Waiting(true),
        Some("access_denied") => Poll::Failed(t!("Has rechazado el permiso en Google.").into()),
        Some("expired_token") => Poll::Failed(t!("El código ha caducado: pide otro.").into()),
        Some(_) => Poll::Failed(oauth_error(&v, "")),
    }
}

fn oauth_error(v: &Value, fallback: &str) -> String {
    let detail = [&v["error_description"], &v["error"]]
        .iter()
        .find_map(|x| x.as_str())
        .unwrap_or(fallback);
    t!("No se pudo iniciar sesión: {}", detail)
}

/// Permiso de la cuenta. El de acceso dura una hora; el de renovación, hasta
/// que el usuario cierre la sesión o lo quite en su cuenta de Google.
#[derive(Clone, Debug)]
pub struct Token {
    access: String,
    refresh: String,
    /// Caducidad del de acceso (Unix, s).
    expires: i64,
}

impl Token {
    fn from_response(v: &Value, refresh: Option<&str>) -> Option<Token> {
        Some(Token {
            access: v["access_token"].as_str()?.to_string(),
            refresh: v["refresh_token"].as_str().or(refresh)?.to_string(),
            expires: now_unix() + v["expires_in"].as_i64().unwrap_or(3600),
        })
    }

    fn load() -> Option<Token> {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(token_path()).ok()?).ok()?;
        Some(Token {
            access: v["access_token"].as_str().unwrap_or("").to_string(),
            refresh: v["refresh_token"].as_str()?.to_string(),
            expires: v["expires"].as_i64().unwrap_or(0),
        })
    }

    pub fn save(&self) -> Result<(), String> {
        let v = json!({ "access_token": self.access, "refresh_token": self.refresh, "expires": self.expires });
        write_private(&token_path(), v.to_string().as_bytes())
    }

    /// Cabecera «Authorization», renovando el permiso si ha caducado.
    /// `Ok(None)`: Google ya no lo acepta (sesión cerrada o permiso quitado).
    /// Quien lo llama guarda el nuevo (ver `renewed_from`).
    pub fn bearer(&mut self, force_refresh: bool) -> Result<Option<String>, String> {
        if force_refresh || self.access.is_empty() || now_unix() > self.expires - 60 {
            let body = json!({
                "client_id": TV_CLIENT_ID,
                "client_secret": TV_CLIENT_SECRET,
                "refresh_token": self.refresh,
                "grant_type": "refresh_token",
            });
            let v = crate::youtube::post_json(&format!("{OAUTH}/token"), &body)?;
            if matches!(
                v["error"].as_str(),
                Some("invalid_grant" | "unauthorized_client")
            ) {
                return Ok(None);
            }
            *self = Token::from_response(&v, Some(&self.refresh))
                .ok_or_else(|| oauth_error(&v, t!("no se pudo renovar")))?;
        }
        Ok(Some(format!("Bearer {}", self.access)))
    }

    pub fn renewed_from(&self, old: &Token) -> bool {
        self.access != old.access
    }
}

fn token_path() -> PathBuf {
    crate::util::app_config_dir().join("youtube-token.json")
}

/// Escribe un archivo que sólo puede leer el usuario (vía un temporal, para
/// no dejarlo a medias).
fn write_private(dest: &Path, data: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(dir) = dest.parent() {
        let _ = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir);
    }
    let part = dest.with_extension("tmp");
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&part)
        .and_then(|mut f| std::io::Write::write_all(&mut f, data))
        .and_then(|_| std::fs::rename(&part, dest))
        .map_err(|e| t!("No se pudo guardar la sesión: {}", e))
}

// --- Sesión de un navegador ---------------------------------------------------

/// Navegadores que sabe leer yt-dlp y dónde guardan sus perfiles (normal,
/// snap y flatpak).
const BROWSERS: [(&str, &str, &[&str]); 7] = [
    (
        "firefox",
        "Firefox",
        &[
            ".mozilla/firefox",
            "snap/firefox/common/.mozilla/firefox",
            ".var/app/org.mozilla.firefox/.mozilla/firefox",
        ],
    ),
    (
        "chrome",
        "Google Chrome",
        &[
            ".config/google-chrome",
            ".var/app/com.google.Chrome/config/google-chrome",
        ],
    ),
    (
        "chromium",
        "Chromium",
        &[
            ".config/chromium",
            "snap/chromium/common/chromium",
            ".var/app/org.chromium.Chromium/config/chromium",
        ],
    ),
    (
        "brave",
        "Brave",
        &[
            ".config/BraveSoftware/Brave-Browser",
            ".var/app/com.brave.Browser/config/BraveSoftware/Brave-Browser",
        ],
    ),
    ("edge", "Microsoft Edge", &[".config/microsoft-edge"]),
    ("vivaldi", "Vivaldi", &[".config/vivaldi"]),
    ("opera", "Opera", &[".config/opera"]),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Browser {
    /// Nombre para yt-dlp («chrome»).
    pub id: String,
    pub label: String,
    /// Carpeta de perfiles; yt-dlp usa el perfil usado más recientemente.
    pub dir: PathBuf,
}

impl Browser {
    /// El elegido la última vez (`id` y `dir` guardados en la configuración).
    pub fn saved(id: &str, dir: &Path) -> Browser {
        let label = BROWSERS.iter().find(|b| b.0 == id).map_or(id, |b| b.1);
        Browser {
            id: id.into(),
            label: label.into(),
            dir: dir.into(),
        }
    }
}

/// Navegadores instalados (con perfil) en este equipo.
pub fn browsers() -> Vec<Browser> {
    let home = home();
    BROWSERS
        .iter()
        .filter_map(|(id, label, dirs)| {
            let dir = dirs.iter().map(|d| home.join(d)).find(|d| d.is_dir())?;
            Some(Browser {
                id: id.to_string(),
                label: label.to_string(),
                dir,
            })
        })
        .collect()
}

pub fn cookies_path() -> PathBuf {
    crate::creds::path(
        crate::source_rt::SourceId::Primary,
        crate::creds::Kind::CookieJar,
    )
}

/// Cookies de YouTube con las que se firman las peticiones.
#[derive(Clone, Debug)]
pub struct Session {
    /// Valor de la cabecera «Cookie».
    pub cookie: String,
    /// Valores para la firma: SAPISID, __Secure-1PAPISID y __Secure-3PAPISID.
    sids: [Option<String>; 3],
}

impl Session {
    /// Lee el archivo guardado (formato de Netscape, el de yt-dlp).
    pub fn load() -> Option<Session> {
        let text = crate::creds::read(
            crate::source_rt::SourceId::Primary,
            crate::creds::Kind::CookieJar,
        )?;
        parse(&text)
    }

    /// Cabecera «Authorization» de la web de YouTube para una sesión iniciada
    /// (la misma firma que usa yt-dlp).
    pub fn authorization(&self, origin: &str) -> String {
        let ts = crate::util::now_unix();
        let schemes = ["SAPISIDHASH", "SAPISID1PHASH", "SAPISID3PHASH"];
        let parts = schemes.iter().zip(&self.sids).filter_map(|(scheme, sid)| {
            let digest = sha1(format!("{ts} {} {origin}", sid.as_ref()?).as_bytes());
            let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
            Some(format!("{scheme} {ts}_{hex}"))
        });
        parts.collect::<Vec<_>>().join(" ")
    }
}

/// Campos de las líneas de youtube.com: (línea, nombre, valor).
fn youtube_lines(text: &str) -> impl Iterator<Item = (&str, &str, &str)> {
    text.lines().filter_map(|line| {
        let f: Vec<&str> = line.split('\t').collect();
        let domain = f.first()?.trim_start_matches("#HttpOnly_");
        if f.len() < 7 || (line.starts_with('#') && !line.starts_with("#HttpOnly_")) {
            return None;
        }
        (domain == "youtube.com" || domain.ends_with(".youtube.com"))
            .then(|| (line, f[5], f[6].trim_end()))
    })
}

fn parse(text: &str) -> Option<Session> {
    let cookies: Vec<(&str, &str)> = youtube_lines(text)
        .map(|(_, n, v)| (n, v))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    let find = |name: &str| {
        cookies
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.to_string())
    };
    // Sin LOGIN_INFO no hay sesión (YouTube la borra al cerrarla, pero no
    // siempre la 3PAPISID). Si falta SAPISID, YouTube usa la 3PAPISID.
    find("LOGIN_INFO")?;
    let (p1, p3) = (find("__Secure-1PAPISID"), find("__Secure-3PAPISID"));
    let sids = [find("SAPISID").or_else(|| p3.clone()), p1, p3];
    sids.iter().any(Option::is_some).then_some(())?;
    let cookie = cookies
        .iter()
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    Some(Session { cookie, sids })
}

/// Copia la sesión de YouTube del navegador. Bloqueante (1–3 s).
pub fn import(ytdlp: &Path, browser: &Browser) -> Result<Session, String> {
    use std::os::unix::fs::DirBuilderExt;

    let dest = cookies_path();
    let dir = dest.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // yt-dlp escribe todas las cookies del navegador: en una carpeta privada
    // y se borran en cuanto se han separado las de YouTube.
    let tmp = dir.join(format!(".import-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&tmp)
        .map_err(|e| e.to_string())?;
    let all = tmp.join("cookies.txt");
    let out = Command::new(ytdlp)
        .args(["--ignore-config", "--simulate", "--cookies-from-browser"])
        .arg(format!("{}:{}", browser.id, browser.dir.display()))
        .arg("--cookies")
        .arg(&all)
        // No hace falta descargar nada: basta con que yt-dlp guarde las cookies al salir.
        .arg("ytsearch0:")
        .stdin(Stdio::null())
        .output();
    let text = std::fs::read_to_string(&all).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&tmp);
    let stderr = out
        .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
        .map_err(|e| t!("No se pudo ejecutar yt-dlp: {}", e))?;

    let mut kept =
        String::from("# Netscape HTTP Cookie File\n# Sesión de YouTube copiada por YT-MPV.\n");
    for (line, _, _) in youtube_lines(&text) {
        kept.push_str(line);
        kept.push('\n');
    }
    let Some(session) = parse(&kept) else {
        let keyring = ["keyring", "decrypt", "secretstorage"]
            .iter()
            .any(|k| stderr.to_lowercase().contains(k));
        return Err(if keyring && browser.id != "firefox" {
            t!("No se pudieron descifrar las cookies de {}. Instala «python3-secretstorage» y vuelve a intentarlo.", browser.label)
        } else if text.is_empty() {
            let err = stderr
                .lines()
                .rev()
                .find(|l| l.starts_with("ERROR:") && !l.contains("ytsearch"))
                .map(crate::ytdlp::clean_error);
            t!(
                "No se pudo leer el navegador {}{}",
                browser.label,
                err.map(|e| format!(": {e}")).unwrap_or_default()
            )
        } else {
            t!("No has iniciado sesión en YouTube en {}. Entra en youtube.com con tu cuenta y vuelve a intentarlo.", browser.label)
        });
    };
    crate::creds::write(
        crate::source_rt::SourceId::Primary,
        crate::creds::Kind::CookieJar,
        &kept,
    )
    .map_err(|e| e.to_string())?;
    Ok(session)
}

/// Deja guardada sólo la sesión `auth`: al iniciar una, la otra sobra.
pub fn keep_only(auth: &Auth) {
    let other = match auth {
        Auth::Code(_) => cookies_path(),
        Auth::Cookies(_) => token_path(),
    };
    let _ = std::fs::remove_file(other);
}

pub fn sign_out() {
    let _ = crate::creds::sign_out(crate::source_rt::SourceId::Primary);
    let _ = std::fs::remove_file(token_path());
}

/// SHA-1 (sólo para la firma que pide YouTube; no protege nada por sí mismo).
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_vectors() {
        let hex = |d: [u8; 20]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(
            hex(sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        let long = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(hex(sha1(long)), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
    }

    #[test]
    fn keeps_only_youtube() {
        let jar = "# Netscape HTTP Cookie File\n\
                   .youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tabc/def\n\
                   #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tLOGIN_INFO\tli\n\
                   .google.com\tTRUE\t/\tTRUE\t0\tSID\tgoogle\n\
                   .notyoutube.com\tTRUE\t/\tTRUE\t0\tX\ty\n";
        let s = parse(jar).unwrap();
        assert_eq!(s.cookie, "SAPISID=abc/def; LOGIN_INFO=li");
        let auth = s.authorization("https://www.youtube.com");
        assert!(
            auth.starts_with("SAPISIDHASH ") && !auth.contains("1PHASH"),
            "{auth}"
        );
        assert!(parse(".google.com\tTRUE\t/\tTRUE\t0\tSAPISID\tx\n").is_none());
        // Sesión cerrada: queda la 3PAPISID pero no LOGIN_INFO.
        assert!(parse(".youtube.com\tTRUE\t/\tTRUE\t0\t__Secure-3PAPISID\tx\n").is_none());
    }
}
