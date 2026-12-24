//! Navegación por YouTube sin cuenta. Usa la API interna (InnerTube) de la
//! web, la misma que usa youtube.com, y los feeds RSS de los canales. Las
//! respuestas son JSON con muchos tipos de «renderers» que YouTube cambia a
//! menudo, así que se recorren de forma genérica buscando los que contienen
//! vídeos, canales y listas, en vez de seguir rutas fijas.

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};

use crate::account::Auth;
use crate::ids::SourceId;
use crate::util::{now_unix, percent_decode, query_param, url_param};

/// Versión del cliente web si no se puede leer la actual de youtube.com.
const FALLBACK_CLIENT_VERSION: &str = "2.20261217.11.00";
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
/// Cliente de las teles, el único que admite el inicio con código (ver `account`).
const TV_CLIENT_VERSION: &str = "7.20260707.07.00";
const TV_USER_AGENT: &str = "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/25.lts.30.1034943-gold (unlike Gecko), Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)";
/// Error de las peticiones cuando Google ya no acepta la sesión.
pub const SESSION_EXPIRED: &str =
    crate::i18n::n("La sesión de YouTube ha caducado: vuelve a iniciarla desde el menú");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Video,
    Short,
    Channel,
    Playlist,
    /// Mix generado por YouTube: no se puede abrir como lista, se reproduce
    /// su primer vídeo.
    Mix,
}

#[derive(Clone, Debug, Default)]
pub struct Item {
    /// Fuente de la que sale (identidad frente a otras fuentes).
    pub source: SourceId,
    pub kind: Kind,
    /// Id del vídeo, canal o lista.
    pub id: String,
    /// Primer vídeo de una lista o mix.
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: String,
    pub thumbnail: String,
    /// Duración, o número de vídeos en las listas.
    pub duration: String,
    /// Visualizaciones, fecha, suscriptores…
    pub meta: String,
    pub live: bool,
    /// Animación de la vista previa (sólo la dan las búsquedas).
    pub preview: String,
}

#[derive(Clone, Debug, Default)]
pub struct Tab {
    pub title: String,
    pub params: String,
}

#[derive(Clone, Debug, Default)]
pub struct Header {
    pub title: String,
    pub avatar: String,
    pub meta: String,
    pub channel_id: String,
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    /// Fuente que sirvió la página.
    pub source: SourceId,
    pub items: Vec<Item>,
    pub continuation: Option<String>,
    pub header: Option<Header>,
    pub tabs: Vec<Tab>,
    pub selected_tab: usize,
    /// Suscripciones de la cuenta: sus canales (ver `subscribed_channels`).
    pub channels: Option<Vec<SubChannel>>,
}

/// Canal al que está suscrita la cuenta.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SubChannel {
    pub id: String,
    pub name: String,
    pub avatar: String,
    /// Tiene vídeos que aún no se han visto (según YouTube).
    #[serde(default)]
    pub fresh: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Watch {
    pub title: String,
    pub channel: String,
    pub channel_id: String,
    pub avatar: String,
    pub subscribers: String,
    pub views: String,
    pub date: String,
    pub description: String,
    pub related: Page,
}

/// Qué abrir para un texto escrito en la barra.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Video(String),
    Channel(String),
    Playlist(String),
    /// Enlace de YouTube que hay que resolver en el servidor (@usuario, /c/…).
    Resolve(String),
    /// Otra web: se intenta reproducir con yt-dlp.
    OtherUrl(String),
    Search(String),
}

/// Tipo de continuación: cada página se amplía con su propio endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Search,
    Browse,
    Next,
    /// Secuencia de Shorts.
    Shorts,
    /// Páginas de la cuenta («Para ti», suscripciones): con el inicio por
    /// código se piden con el cliente de las teles.
    Feed,
}

impl Endpoint {
    fn path(self) -> &'static str {
        match self {
            Endpoint::Search => "search",
            Endpoint::Browse | Endpoint::Feed => "browse",
            Endpoint::Next => "next",
            Endpoint::Shorts => "reel/reel_watch_sequence",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchFilter {
    All,
    Videos,
    Channels,
    Playlists,
}

// --- Cliente HTTP ---------------------------------------------------------------

#[derive(Clone)]
struct Context {
    version: String,
    visitor: String,
}

pub(crate) struct Client {
    agent: ureq::Agent,
    context: Mutex<Option<Context>>,
    session: Mutex<Option<Auth>>,
    gl: String,
}

/// Construye un cliente (sin red: el agente sólo se configura).
pub(crate) fn new_client() -> Client {
    let gl = locale().1;
    Client {
        agent: new_agent(ureq::config::IpFamily::Any),
        context: Mutex::new(None),
        session: Mutex::new(None),
        gl,
    }
}

/// Cliente de la fuente primaria (envoltorio de [`client_in`]).
fn client() -> &'static Client {
    client_in(crate::source_rt::primary())
}

/// Cliente de la fuente dada. Los cuerpos que atiendan a varias fuentes
/// deben usar ésta, no [`client`], para no ocultar la primaria.
fn client_in(rt: &'static crate::source_rt::Runtime<crate::ytdlp::Worker>) -> &'static Client {
    rt.client()
}

fn new_agent(family: ureq::config::IpFamily) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(25)))
        .user_agent(USER_AGENT)
        .ip_family(family)
        .build()
        .into()
}

fn api_url(endpoint: &str) -> String {
    format!("https://www.youtube.com/youtubei/v1/{endpoint}?prettyPrint=false")
}

/// Cuerpo de una respuesta, hasta `limit` bytes.
fn read_body(mut resp: ureq::http::Response<ureq::Body>, limit: u64) -> Result<Vec<u8>, String> {
    resp.body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(describe)
}

fn read_api_json(resp: ureq::http::Response<ureq::Body>) -> Result<Value, String> {
    serde_json::from_slice(&read_body(resp, 32 << 20)?)
        .map_err(|e| t!("Respuesta de YouTube no válida: {}", e))
}

/// Idioma y país de la interfaz de YouTube a partir de LANG (es_ES → es, ES).
fn locale() -> (String, String) {
    let lang = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    let base = lang.split(['.', '@']).next().unwrap_or("");
    let (l, c) = base.split_once('_').unwrap_or((base, ""));
    let valid = |s: &str, upper: bool| {
        s.len() == 2
            && s.chars().all(|ch| {
                if upper {
                    ch.is_ascii_uppercase()
                } else {
                    ch.is_ascii_lowercase()
                }
            })
    };
    match (valid(l, false), valid(c, true)) {
        (true, true) => (l.into(), c.into()),
        (true, false) => (l.into(), "US".into()),
        _ => ("en".into(), "US".into()),
    }
}

/// Sesión de la cuenta con la que se hacen las peticiones a YouTube (None:
/// sin cuenta). Las miniaturas y demás recursos nunca la llevan.
pub fn set_session(session: Option<Auth>) {
    *client().session.lock().unwrap() = session;
}

pub fn signed_in() -> bool {
    client().session.lock().unwrap().is_some()
}

pub fn code_session() -> bool {
    matches!(*client().session.lock().unwrap(), Some(Auth::Code(_)))
}

/// Permiso de la sesión por código (renovado si ha caducado), para yt-dlp.
/// Puede hacer una petición: no llamarla en el hilo de la interfaz.
pub fn code_bearer() -> Option<String> {
    client()
        .bearer(false)
        .ok()
        .map(|b| b.trim_start_matches("Bearer ").to_string())
}

/// Nombre y foto de la cuenta. `Ok(None)`: YouTube no acepta la sesión.
pub fn account_info() -> Result<Option<(String, String)>, String> {
    if code_session() {
        let v = match client().tv_api("account/accounts_list", json!({})) {
            Err(e) if e == crate::i18n::tr(SESSION_EXPIRED) => return Ok(None),
            r => r?,
        };
        let name = ["accountName", "channelHandle"]
            .iter()
            .filter_map(|k| find(&v, k))
            .map(text)
            .find(|n| !n.is_empty());
        let photo = find(&v, "accountPhoto").map(best_image).unwrap_or_default();
        return Ok(Some((
            name.unwrap_or_else(|| t!("Tu cuenta de Google").into()),
            avatar_url(&photo),
        )));
    }
    let v = client().api("account/account_menu", json!({}))?;
    if v["responseContext"]["mainAppWebResponseContext"]["loggedOut"].as_bool() != Some(false) {
        return Ok(None);
    }
    let h = find(&v, "activeAccountHeaderRenderer")
        .cloned()
        .unwrap_or_default();
    let name = [text(&h["accountName"]), text(&h["channelHandle"])]
        .into_iter()
        .find(|n| !n.is_empty());
    Ok(Some((
        name.unwrap_or_else(|| t!("Tu cuenta").into()),
        avatar_url(&best_image(&h["accountPhoto"])),
    )))
}

/// POST con JSON que devuelve también el JSON de las respuestas de error
/// (las de OAuth explican así qué pasa).
pub fn post_json(url: &str, body: &Value) -> Result<Value, String> {
    let mut resp = client()
        .agent
        .post(url)
        .config()
        .http_status_as_error(false)
        .build()
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(describe)?;
    let bytes = resp.body_mut().read_to_vec().map_err(describe)?;
    serde_json::from_slice(&bytes).map_err(|e| t!("Respuesta de Google no válida: {}", e))
}

/// Idioma de la interfaz (dos letras), p. ej. «es»: YouTube responde en él.
pub fn ui_language() -> &'static str {
    crate::i18n::current()
}

fn describe(e: ureq::Error) -> String {
    use std::io::ErrorKind;
    let offline = match &e {
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => true,
        ureq::Error::Io(io) => {
            matches!(
                io.kind(),
                ErrorKind::NetworkUnreachable
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NotConnected
            ) || crate::net::is_network_error(&io.to_string())
        }
        _ => false,
    };
    if offline {
        crate::net::went_offline();
        return crate::net::OFFLINE_MESSAGE.into();
    }
    match e {
        ureq::Error::StatusCode(code) => t!("YouTube respondió con un error {}", code),
        ureq::Error::Timeout(_) => t!("YouTube tarda demasiado en responder").into(),
        ureq::Error::Io(e) => t!("Sin conexión con YouTube ({})", e),
        e => t!("No se pudo conectar con YouTube ({})", e),
    }
}

/// Descarga un recurso (miniaturas, subtítulos, RSS).
pub fn fetch_bytes(url: &str) -> Result<Vec<u8>, String> {
    let c = client();
    read_body(
        c.agent
            .get(url)
            .header("Accept-Language", &c.accept_language())
            .call()
            .map_err(describe)?,
        16 << 20,
    )
}

/// Descarga unos subtítulos. YouTube limita mucho cuántos se piden desde
/// una misma dirección (error 429), sobre todo las traducciones automáticas
/// y por IPv4 compartida (VPN, operadora): se piden por IPv6 si llega y,
/// si aun así los limita, se reintenta `retries` veces con pausas.
pub fn fetch_subtitles(url: &str, retries: u32) -> Result<Vec<u8>, String> {
    static AGENT6: OnceLock<ureq::Agent> = OnceLock::new();
    let c = client();
    let lang = c.accept_language();
    let mut wait = Duration::from_millis(1000);
    for attempt in 0.. {
        let agent = if crate::net::ipv6() {
            AGENT6.get_or_init(|| new_agent(ureq::config::IpFamily::Ipv6Only))
        } else {
            &c.agent
        };
        match agent.get(url).header("Accept-Language", &lang).call() {
            Ok(resp) => return read_body(resp, 16 << 20),
            Err(ureq::Error::StatusCode(429)) if attempt < retries => {
                std::thread::sleep(wait);
                wait *= 2;
            }
            Err(ureq::Error::StatusCode(429)) => {
                return Err(t!("YouTube está limitando las peticiones de subtítulos desde tu conexión (error 429). Prueba otra vez en unos minutos.").into())
            }
            Err(ureq::Error::StatusCode(code)) => return Err(describe(ureq::Error::StatusCode(code))),
            // Se ha cambiado a una red sin IPv6: se repite por IPv4.
            Err(_) if attempt == 0 && crate::net::ipv6_failed() => {}
            Err(e) => return Err(describe(e)),
        }
    }
    unreachable!()
}

/// Traduce unos textos con Google Translate, el mismo que usa YouTube para sus
/// traducciones automáticas, que limita mucho (ver `fetch_subtitles`).
pub fn translate(texts: &[String], from: &str, to: &str) -> Result<Vec<String>, String> {
    /// Bytes de texto por petición, y peticiones a la vez.
    const BATCH: usize = 9000;
    const PARALLEL: usize = 3;
    // Los códigos de idioma en los que no coincide con YouTube.
    let code = |lang: &str| match lang {
        "zh" | "zh-Hans" | "zh-CN" => "zh-CN".to_string(),
        "zh-Hant" | "zh-TW" | "zh-HK" => "zh-TW".to_string(),
        "fil" => "tl".to_string(),
        "pt-PT" => "pt-PT".to_string(),
        other => crate::ytdlp::lang_base(other),
    };
    let url = format!(
        "https://translate.googleapis.com/translate_a/t?client=gtx&format=text&sl={}&tl={}",
        code(from),
        code(to)
    );
    let mut batches: Vec<&[String]> = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (i, t) in texts.iter().enumerate() {
        if size + t.len() > BATCH && i > start {
            batches.push(&texts[start..i]);
            (start, size) = (i, 0);
        }
        size += t.len();
    }
    batches.push(&texts[start..]);
    let send = |batch: &[String]| -> Result<Vec<String>, String> {
        let resp = client()
            .agent
            .post(&url)
            .send_form(batch.iter().map(|t| ("q", t.as_str())))
            .map_err(describe)?;
        let out: Vec<String> =
            serde_json::from_slice(&read_body(resp, 4 << 20)?).map_err(|e| e.to_string())?;
        (out.len() == batch.len())
            .then_some(out)
            .ok_or_else(|| "traducción incompleta".into())
    };
    let mut out = Vec::with_capacity(texts.len());
    for group in batches.chunks(PARALLEL) {
        let results: Vec<_> = std::thread::scope(|s| {
            let jobs: Vec<_> = group.iter().map(|b| s.spawn(|| send(b))).collect();
            jobs.into_iter()
                .map(|j| {
                    j.join()
                        .unwrap_or_else(|_| Err("traducción interrumpida".into()))
                })
                .collect()
        });
        for r in results {
            out.extend(r?);
        }
    }
    Ok(out)
}

/// Descarga un archivo grande (yt-dlp) directamente a disco.
/// Versión actual del cliente web y el identificador de visitante, de
/// `sw.js_data` (3 KB) en lugar de la portada (1 MB).
fn fetch_context() -> Option<Context> {
    let text = String::from_utf8(fetch_bytes("https://www.youtube.com/sw.js_data").ok()?).ok()?;
    let version = quoted_strings(&text).find(|s| {
        let p: Vec<&str> = s.split('.').collect();
        p.len() == 4
            && p[0] == "2"
            && p[1].len() == 8
            && p.iter().all(|x| x.chars().all(|c| c.is_ascii_digit()))
    })?;
    let visitor = quoted_strings(&text)
        .find(|s| s.starts_with("Cg") && s.len() > 20)
        .unwrap_or_default();
    Some(Context {
        version: version.to_string(),
        visitor: visitor.to_string(),
    })
}

fn quoted_strings(text: &str) -> impl Iterator<Item = &str> {
    text.split('"').skip(1).step_by(2)
}

impl Client {
    fn accept_language(&self) -> String {
        format!("{hl}-{},{hl};q=0.9", self.gl, hl = ui_language())
    }

    /// La descarga de sw.js_data se hace sin el cerrojo: si tarda, las demás
    /// peticiones no se quedan esperando.
    fn context(&self, refresh: bool) -> Context {
        if !refresh {
            if let Some(c) = self.context.lock().unwrap().clone() {
                return c;
            }
        }
        let fresh = fetch_context();
        let mut guard = self.context.lock().unwrap();
        if let Some(c) = fresh {
            *guard = Some(c);
        }
        guard
            .get_or_insert_with(|| Context {
                version: FALLBACK_CLIENT_VERSION.into(),
                visitor: String::new(),
            })
            .clone()
    }

    fn api(&self, endpoint: &str, body: Value) -> Result<Value, String> {
        self.api_as(true, endpoint, body)
    }

    /// `account`: con la sesión de la cuenta, si la hay.
    fn api_as(&self, account: bool, endpoint: &str, body: Value) -> Result<Value, String> {
        let mut result = self.api_once(account, endpoint, body.clone(), false);
        // Una versión de cliente caducada da «400 Precondition check failed».
        if matches!(&result, Err(e) if e.contains("400")) {
            result = self.api_once(account, endpoint, body, true);
        }
        result
    }

    fn api_once(
        &self,
        account: bool,
        endpoint: &str,
        mut body: Value,
        refresh: bool,
    ) -> Result<Value, String> {
        let ctx = self.context(refresh);
        body["context"] = json!({
            "client": {
                "clientName": "WEB",
                "clientVersion": ctx.version,
                "hl": ui_language(),
                "gl": self.gl,
                "visitorData": ctx.visitor,
            }
        });
        let url = api_url(endpoint);
        let mut req = self
            .agent
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Origin", "https://www.youtube.com")
            .header("X-YouTube-Client-Name", "1")
            .header("X-YouTube-Client-Version", &ctx.version);
        if !ctx.visitor.is_empty() {
            req = req.header("X-Goog-Visitor-Id", &ctx.visitor);
        }
        if let Some(Auth::Cookies(s)) = self.session.lock().unwrap().as_ref().filter(|_| account) {
            req = req
                .header("Cookie", &s.cookie)
                .header("Authorization", &s.authorization("https://www.youtube.com"))
                .header("X-Origin", "https://www.youtube.com")
                .header("X-Goog-AuthUser", "0");
        }
        read_api_json(req.send(body.to_string()).map_err(describe)?)
    }
}

impl Client {
    /// Cabecera con el permiso de la sesión por código. Si hay que renovarlo,
    /// la petición a Google se hace sin el cerrojo de la sesión, que también
    /// usa la interfaz (`signed_in`).
    fn bearer(&self, force_refresh: bool) -> Result<String, String> {
        let _turn = crate::source_rt::primary()
            .turn_api
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old = match self.session.lock().unwrap().as_ref() {
            Some(Auth::Code(t)) => t.clone(),
            _ => return Err(crate::i18n::tr(SESSION_EXPIRED).into()),
        };
        let mut token = old.clone();
        let bearer = token
            .bearer(force_refresh)?
            .ok_or(crate::i18n::tr(SESSION_EXPIRED))?;
        if token.renewed_from(&old) {
            // Si mientras tanto se ha cerrado o cambiado la sesión, no se guarda.
            if let Some(Auth::Code(t)) = self
                .session
                .lock()
                .unwrap()
                .as_mut()
                .filter(|a| matches!(a, Auth::Code(t) if !t.renewed_from(&old)))
            {
                let _ = token.save();
                *t = token;
            }
        }
        Ok(bearer)
    }

    /// Petición con el cliente de las teles y el permiso del inicio con código.
    fn tv_api(&self, endpoint: &str, mut body: Value) -> Result<Value, String> {
        body["context"] = json!({
            "client": { "clientName": "TVHTML5", "clientVersion": TV_CLIENT_VERSION, "hl": ui_language(), "gl": self.gl }
        });
        let url = api_url(endpoint);
        for retry in [false, true] {
            let bearer = self.bearer(retry)?;
            let result = self
                .agent
                .post(&url)
                .header("Content-Type", "application/json")
                .header("User-Agent", TV_USER_AGENT)
                .header("X-YouTube-Client-Name", "7")
                .header("X-YouTube-Client-Version", TV_CLIENT_VERSION)
                .header("Authorization", &bearer)
                .send(body.to_string());
            match result {
                // Permiso caducado antes de tiempo: se renueva una vez.
                Err(ureq::Error::StatusCode(401)) if !retry => continue,
                Err(e) => return Err(describe(e)),
                Ok(resp) => return read_api_json(resp),
            }
        }
        Err(crate::i18n::tr(SESSION_EXPIRED).into())
    }
}

/// Continuación de las listas del cliente de las teles (la de la sección
/// principal, no la de cada fila horizontal).
fn tv_continuation(v: &Value) -> Option<String> {
    [
        "sectionListRenderer",
        "sectionListContinuation",
        "gridRenderer",
        "gridContinuation",
    ]
    .iter()
    .filter_map(|k| find(v, k))
    .find_map(|s| s["continuations"][0]["nextContinuationData"]["continuation"].as_str())
    .map(str::to_string)
}

// --- API pública ------------------------------------------------------------------

/// Página de la cuenta («FEwhat_to_watch», «FEsubscriptions»).
pub fn feed(browse_id: &str) -> Result<Page, String> {
    if !code_session() {
        return browse(browse_id, None);
    }
    let v = client().tv_api("browse", json!({ "browseId": browse_id }))?;
    let mut page = tv_page(&v["contents"], Vec::new());
    if browse_id == "FEsubscriptions" {
        page.channels = subscribed_channels(&v["contents"]);
    }
    Ok(page)
}

/// Canales de la página de suscripciones de la tele: una pestaña por canal,
/// con su nombre, su avatar y si tiene vídeos nuevos (la primera, «Todo», es
/// la lista de vídeos). El id del canal va en los parámetros de la pestaña.
/// None si la respuesta no trae esas pestañas.
fn subscribed_channels(v: &Value) -> Option<Vec<SubChannel>> {
    let sections = find_all(v, "tvSecondaryNavSectionRenderer");
    if sections.is_empty() {
        return None;
    }
    let tabs = sections
        .into_iter()
        .flat_map(|s| s["tabs"].as_array().into_iter().flatten());
    let channels = tabs.filter_map(|t| {
        let t = &t["tabRenderer"];
        let id = channel_id_in_params(t["endpoint"]["browseEndpoint"]["params"].as_str()?)?;
        Some(SubChannel {
            id,
            name: text(&t["title"]),
            avatar: best_image(&t["thumbnail"]),
            fresh: t["presentationStyle"]["style"] == "NEW_CONTENT",
        })
    });
    Some(channels.collect())
}

/// Los parámetros son un protobuf en base64 (URL) que lleva el id «UC…».
fn channel_id_in_params(params: &str) -> Option<String> {
    let raw = base64_decode(&percent_decode(params))?;
    let at = raw.windows(2).position(|w| w == b"UC")?;
    let id = std::str::from_utf8(raw.get(at..at + 24)?).ok()?;
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        .then(|| id.to_string())
}

/// Base64 normal o de URL, con o sin «=» al final.
fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    };
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(input.len() * 3 / 4), 0u32, 0);
    for &c in input.iter().take_while(|c| **c != b'=') {
        acc = acc << 6 | value(c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Vídeos (sin repetir) y continuación de una respuesta.
fn page_of(v: &Value) -> Page {
    let mut page = Page::default();
    collect(v, &mut page.items, &mut page.continuation);
    dedup(&mut page.items);
    page
}

/// Como `page_of`, en las del cliente de las teles. Su inicio se acaba tras
/// unas 90 tarjetas, pero cada fila («Recomendados», «Novedad para ti»…)
/// sigue por su cuenta: la continuación lleva la de la lista principal y,
/// detrás, la de cada fila, separadas por espacios.
fn tv_page(v: &Value, mut rows: Vec<String>) -> Page {
    for list in find_all(v, "horizontalListRenderer")
        .into_iter()
        .chain(find_all(v, "horizontalListContinuation"))
    {
        if let Some(t) = list["continuations"][0]["nextContinuationData"]["continuation"].as_str() {
            rows.push(t.to_string());
        }
    }
    let main = tv_continuation(v).unwrap_or_default();
    let continuation = Some(
        std::iter::once(main)
            .chain(rows)
            .collect::<Vec<_>>()
            .join(" "),
    )
    .filter(|t| !t.trim().is_empty());
    Page {
        continuation,
        ..page_of(v)
    }
}

/// Más del inicio de la tele: la lista principal mientras dure; luego, dos
/// filas a la vez, por turnos, para que se mezclen.
fn tv_more(token: &str) -> Result<Page, String> {
    let mut tokens = token.split(' ').map(str::to_string);
    let main = tokens.next().unwrap_or_default();
    let mut rows: Vec<String> = tokens.collect();
    if !main.is_empty() {
        let v = client().tv_api("browse", json!({ "continuation": main }))?;
        return Ok(tv_page(&v["continuationContents"], rows));
    }
    let taken: Vec<String> = rows.drain(..rows.len().min(2)).collect();
    let results: Vec<_> = std::thread::scope(|s| {
        let jobs: Vec<_> = taken
            .iter()
            .map(|t| s.spawn(move || client().tv_api("browse", json!({ "continuation": t }))))
            .collect();
        jobs.into_iter()
            .map(|j| j.join().unwrap_or_else(|_| Err("fallo interno".into())))
            .collect()
    });
    let mut page = Page::default();
    let mut error = None;
    for r in results {
        match r {
            Ok(v) => {
                let more = tv_page(&v["continuationContents"], Vec::new());
                page.items.extend(more.items);
                rows.extend(more.continuation.into_iter().flat_map(|c| {
                    c.split(' ')
                        .filter(|t| !t.is_empty())
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                }));
            }
            Err(e) => error = Some(e),
        }
    }
    if page.items.is_empty() {
        if let Some(e) = error {
            return Err(e);
        }
    }
    dedup(&mut page.items);
    page.continuation = Some(format!(" {}", rows.join(" "))).filter(|_| !rows.is_empty());
    Ok(page)
}

/// Animación de la vista previa de un vídeo cuya tarjeta no la traía (el
/// inicio con sesión, los canales…): YouTube la da en las búsquedas, y
/// buscando su identificador sale el propio vídeo. Se guarda (también si no
/// tiene) para no repetir la búsqueda, que va sin la cuenta: si no, quedaría
/// en su historial.
pub fn animated_preview(video_id: &str) -> Option<String> {
    let found = &crate::source_rt::primary().found;
    if let Some((_, url)) = found.lock().unwrap().iter().find(|(id, _)| id == video_id) {
        return Some(url.clone()).filter(|u| !u.is_empty());
    }
    let page = search_as(false, video_id, SearchFilter::Videos).ok()?;
    let url = page
        .items
        .into_iter()
        .find(|i| i.id == video_id)
        .map(|i| i.preview)
        .unwrap_or_default();
    let mut found = found.lock().unwrap();
    if found.len() >= 200 {
        found.remove(0);
    }
    found.push((video_id.to_string(), url.clone()));
    Some(url).filter(|u| !u.is_empty())
}

pub fn search(query: &str, filter: SearchFilter) -> Result<Page, String> {
    search_as(true, query, filter)
}

fn search_as(account: bool, query: &str, filter: SearchFilter) -> Result<Page, String> {
    let mut body = json!({ "query": query });
    let params = match filter {
        SearchFilter::All => None,
        SearchFilter::Videos => Some("EgIQAQ%3D%3D"),
        SearchFilter::Channels => Some("EgIQAg%3D%3D"),
        SearchFilter::Playlists => Some("EgIQAw%3D%3D"),
    };
    if let Some(p) = params {
        body["params"] = json!(p);
    }
    Ok(page_of(
        &client().api_as(account, "search", body)?["contents"],
    ))
}

/// Canal, lista (`VL…`) o página temática de YouTube.
pub fn browse(browse_id: &str, params: Option<&str>) -> Result<Page, String> {
    browse_request(
        browse_id,
        json!({ "browseId": browse_id, "params": params.unwrap_or("") }),
    )
}

/// Busca vídeos dentro de un canal.
pub fn search_channel(channel_id: &str, query: &str) -> Result<Page, String> {
    /// Pestaña «Buscar» de un canal.
    const SEARCH_TAB: &str = "EgZzZWFyY2jyBgQKAloA";
    browse_request(
        channel_id,
        json!({ "browseId": channel_id, "params": SEARCH_TAB, "query": query }),
    )
}

fn browse_request(browse_id: &str, body: Value) -> Result<Page, String> {
    let v = client().api("browse", body)?;
    if let Some(alert) = find(&v["alerts"], "text")
        .map(text)
        .filter(|t| !t.is_empty())
    {
        if v["contents"].is_null() {
            return Err(alert);
        }
    }
    let mut page = Page {
        header: parse_header(&v),
        ..Default::default()
    };

    let tabs = v["contents"]["twoColumnBrowseResultsRenderer"]["tabs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut content = &v["contents"];
    for t in &tabs {
        let t = if t["tabRenderer"].is_object() {
            &t["tabRenderer"]
        } else {
            &t["expandableTabRenderer"]
        };
        if t["selected"].as_bool() == Some(true) {
            content = &t["content"];
        }
    }
    // Pestañas de canal con contenido navegable (no tienda, comunidad…).
    if browse_id.starts_with("UC") {
        for t in &tabs {
            let t = &t["tabRenderer"];
            let url = t["endpoint"]["commandMetadata"]["webCommandMetadata"]["url"]
                .as_str()
                .unwrap_or("");
            let kind = url.rsplit('/').next().unwrap_or("");
            let params = t["endpoint"]["browseEndpoint"]["params"]
                .as_str()
                .unwrap_or("");
            if [
                "videos",
                "shorts",
                "streams",
                "playlists",
                "podcasts",
                "releases",
            ]
            .contains(&kind)
                && !params.is_empty()
            {
                if t["selected"].as_bool() == Some(true) {
                    page.selected_tab = page.tabs.len();
                }
                page.tabs.push(Tab {
                    title: text(&t["title"]),
                    params: params.to_string(),
                });
            }
        }
    }

    collect(content, &mut page.items, &mut page.continuation);
    dedup(&mut page.items);
    // En la página de un canal sus vídeos no repiten el nombre del canal.
    if let Some(h) = page.header.as_ref().filter(|_| browse_id.starts_with("UC")) {
        for it in page
            .items
            .iter_mut()
            .filter(|i| i.channel.is_empty() && i.kind != Kind::Channel)
        {
            it.channel = h.title.clone();
            it.channel_id = h.channel_id.clone();
        }
    }
    Ok(page)
}

/// Shorts sueltos, como los de youtube.com/shorts sin cuenta. Cada petición da
/// ocho (la primera, uno), sin título ni canal, que se piden aparte.
pub fn shorts(token: Option<&str>) -> Result<Page, String> {
    /// Cada petición trae unos 8 (la primera de la secuencia, sólo 1).
    const WANTED: usize = 6;
    /// Dónde se quedó la secuencia la última vez (con su fecha): así el
    /// inicio de la pestaña es una petición, no tres.
    const SEED: &str = "CA8%3D";
    let saved = crate::util::app_cache_dir().join("shorts-token");
    let first = token.is_none();
    let mut page = Page::default();
    let mut token = match token {
        Some(t) => t.to_string(),
        None => std::fs::read_to_string(&saved)
            .ok()
            .filter(|_| crate::util::file_age(&saved).is_some_and(|age| age.as_secs() < 12 * 3600))
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| SEED.into()),
    };
    while page.items.len() < WANTED {
        let v = match client().api(Endpoint::Shorts.path(), json!({ "sequenceParams": token })) {
            Ok(v) => v,
            // La guardada ya no vale: desde el principio.
            Err(_) if first && page.items.is_empty() && token != SEED => {
                token = SEED.into();
                continue;
            }
            // Si ya hay algunos, se muestran esos.
            Err(e) if page.items.is_empty() => return Err(e),
            Err(_) => break,
        };
        let before = page.items.len();
        for e in v["entries"].as_array().into_iter().flatten() {
            if let Some(id) = e["command"]["reelWatchEndpoint"]["videoId"].as_str() {
                page.items.push(Item {
                    kind: Kind::Short,
                    id: id.into(),
                    thumbnail: short_thumb(id),
                    ..Default::default()
                });
            }
        }
        page.continuation = find(&v["continuationEndpoint"], "token")
            .and_then(Value::as_str)
            .map(str::to_string);
        match &page.continuation {
            Some(t) if page.items.len() > before => token = t.clone(),
            _ => break,
        }
    }
    dedup(&mut page.items);
    if let Some(t) = &page.continuation {
        let _ = crate::util::write_atomic(&saved, t.as_bytes());
    }
    std::thread::scope(|s| {
        for it in &mut page.items {
            s.spawn(move || {
                let url = format!("https://www.youtube.com/oembed?format=json&url=https://www.youtube.com/shorts/{}", it.id);
                let v: Value = fetch_bytes(&url).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
                it.title = v["title"].as_str().unwrap_or("Short").into();
                it.channel = v["author_name"].as_str().unwrap_or("").into();
            });
        }
    });
    Ok(page)
}

pub fn continuation(endpoint: Endpoint, token: &str) -> Result<Page, String> {
    if endpoint == Endpoint::Shorts {
        return shorts(Some(token));
    }
    if endpoint == Endpoint::Feed && code_session() {
        return tv_more(token);
    }
    let v = client().api(endpoint.path(), json!({ "continuation": token }))?;
    let mut page = Page::default();
    for key in [
        "onResponseReceivedCommands",
        "onResponseReceivedActions",
        "onResponseReceivedEndpoints",
        "continuationContents",
    ] {
        collect(&v[key], &mut page.items, &mut page.continuation);
    }
    dedup(&mut page.items);
    Ok(page)
}

/// Datos de la página de un vídeo y sus vídeos relacionados.
pub fn watch(video_id: &str) -> Result<Watch, String> {
    let v = client().api("next", json!({ "videoId": video_id }))?;
    let mut w = Watch::default();
    let results = &v["contents"]["twoColumnWatchNextResults"];
    for c in results["results"]["results"]["contents"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let p = &c["videoPrimaryInfoRenderer"];
        if p.is_object() {
            w.title = text(&p["title"]);
            let vc = &p["viewCount"]["videoViewCountRenderer"];
            w.views = first_text(vc, &["viewCount", "shortViewCount"]);
            w.date = text(&p["dateText"]);
        }
        let s = &c["videoSecondaryInfoRenderer"];
        if s.is_object() {
            let o = &s["owner"]["videoOwnerRenderer"];
            w.channel = text(&o["title"]);
            w.channel_id = browse_id_in(&o["title"])
                .or_else(|| browse_id_in(&o["navigationEndpoint"]))
                .unwrap_or_default();
            w.avatar = avatar_url(&best_image(&o["thumbnail"]));
            w.subscribers = text(&o["subscriberCountText"]);
            // Con varios autores, los datos vienen en la lista del diálogo
            // «Colaboradores»: se muestra el primero, el dueño del vídeo.
            if let Some(main) = find(o, "listItemViewModel").filter(|_| w.channel.is_empty()) {
                w.channel = text(&main["title"]);
                w.channel_id = browse_id_in(&main["title"]).unwrap_or_default();
                w.avatar = avatar_url(&best_image(main));
                let hidden = |c: char| {
                    matches!(c, '\u{200e}' | '\u{2068}' | '\u{2069}') || c.is_whitespace()
                };
                w.subscribers = text(&main["subtitle"])
                    .rsplit('•')
                    .next()
                    .unwrap_or("")
                    .trim_matches(hidden)
                    .to_string();
            }
            w.description = first_text(s, &["attributedDescription", "description"]);
        }
    }
    collect(
        &results["secondaryResults"],
        &mut w.related.items,
        &mut w.related.continuation,
    );
    w.related.items.retain(|i| i.id != video_id);
    dedup(&mut w.related.items);
    if w.title.is_empty() {
        let reason = find(&v["playabilityStatus"], "reason")
            .map(text)
            .unwrap_or_default();
        return Err(if reason.is_empty() {
            t!("No se encontró el vídeo").into()
        } else {
            reason
        });
    }
    Ok(w)
}

/// Resuelve enlaces como youtube.com/@usuario a un canal, lista o vídeo.
pub fn resolve(url: &str) -> Result<Target, String> {
    let v = client().api("navigation/resolve_url", json!({ "url": url }))?;
    let e = &v["endpoint"];
    if let Some(id) = e["watchEndpoint"]["videoId"].as_str() {
        return Ok(Target::Video(id.into()));
    }
    match e["browseEndpoint"]["browseId"].as_str() {
        Some(id) if id.starts_with("VL") => Ok(Target::Playlist(id[2..].into())),
        Some(id) if id.starts_with("UC") => Ok(Target::Channel(id.into())),
        _ => Err(t!("No se encontró nada en ese enlace de YouTube").into()),
    }
}

/// Qué hacer con lo escrito en la barra: buscar, o abrir un vídeo, canal o lista.
pub fn classify(input: &str) -> Target {
    let s = input.trim();
    let Some(url) = crate::ytdlp::normalize_url(s) else {
        return Target::Search(s.to_string());
    };
    if let Some(id) = crate::ytdlp::youtube_id(&url) {
        return Target::Video(id);
    }
    let (host, path) = crate::ytdlp::split_url(&url).unwrap_or_default();
    if host != "youtube.com" {
        return Target::OtherUrl(url);
    }
    let (p, query) = path.split_once('?').unwrap_or((path, ""));
    let p = p.split('#').next().unwrap_or("").trim_end_matches('/');
    if let Some(list) = query_param(query, "list") {
        return Target::Playlist(list.to_string());
    }
    if let Some(id) = p
        .strip_prefix("channel/")
        .map(|r| r.split('/').next().unwrap_or(""))
    {
        if id.starts_with("UC") {
            return Target::Channel(id.to_string());
        }
    }
    if p.starts_with("results") {
        if let Some(q) = query_param(query, "search_query") {
            return Target::Search(
                String::from_utf8_lossy(&percent_decode(&q.replace('+', " "))).into_owned(),
            );
        }
    }
    if p.is_empty() {
        return Target::Search(String::new());
    }
    Target::Resolve(format!("https://www.youtube.com/{p}"))
}

/// Segundo en el que empieza un enlace («…&t=90», «t=1m30s», «start=90»).
pub fn link_start(url: &str) -> Option<f64> {
    let value = url_param(url, "t").or_else(|| url_param(url, "start"))?;
    let (mut total, mut number) = (0u32, String::new());
    for c in value.chars() {
        let unit = match c {
            '0'..='9' => {
                number.push(c);
                continue;
            }
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        total = total.checked_add(number.parse::<u32>().ok()?.checked_mul(unit)?)?;
        number.clear();
    }
    total = total.checked_add(if number.is_empty() {
        0
    } else {
        number.parse().ok()?
    })?;
    (total > 0).then_some(total as f64)
}

/// Descripción en Markdown con los tiempos («1:23») como enlaces `t:83`.
/// Todo lo demás va escapado: se ve tal como lo escribió el autor.
pub fn description_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 5 / 4);
    for line in text.trim().lines() {
        // Cada línea es un párrafo; uno vacío necesita algo que mostrar.
        let line = line.trim();
        let mut rest = if line.is_empty() { "\u{a0}" } else { line };
        let mut boundary = true;
        while let Some(c) = rest.chars().next() {
            if let Some((len, seconds)) = c
                .is_ascii_digit()
                .then(|| timestamp(rest))
                .flatten()
                .filter(|_| boundary)
            {
                out.push_str(&format!(
                    "[{}](t:{seconds})",
                    rest[..len].replace(':', "\\:")
                ));
                rest = &rest[len..];
                boundary = false;
                continue;
            }
            if c.is_ascii_punctuation() {
                out.push('\\');
            }
            out.push(c);
            boundary = !c.is_alphanumeric() && !matches!(c, ':' | '.' | '/' | '=' | '-');
            rest = &rest[c.len_utf8()..];
        }
        out.push_str("\n\n");
    }
    out
}

/// Tiempo («1:23» o «1:02:03») al principio del texto: cuánto ocupa y en qué
/// segundo cae.
fn timestamp(text: &str) -> Option<(usize, u32)> {
    let len = text
        .find(|c: char| !c.is_ascii_digit() && c != ':')
        .unwrap_or(text.len());
    // «12:30h», «3:2»…: no lo son.
    if text[len..]
        .chars()
        .next()
        .is_some_and(char::is_alphanumeric)
    {
        return None;
    }
    let len = text[..len].trim_end_matches(':').len();
    let parts: Vec<&str> = text[..len].split(':').collect();
    if !(2..=3).contains(&parts.len())
        || parts[0].is_empty()
        || parts[0].len() > 3
        || parts[1..].iter().any(|p| p.len() != 2)
    {
        return None;
    }
    let n: Vec<u32> = parts
        .iter()
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    (n[1..].iter().all(|&v| v < 60)).then(|| (len, n.iter().fold(0, |t, v| t * 60 + v)))
}

// --- Feeds RSS (suscripciones locales) --------------------------------------------

/// Últimos vídeos de un canal (hasta 15) con su fecha de publicación (Unix).
pub fn channel_feed(channel_id: &str) -> Result<Vec<(Item, i64)>, String> {
    let url = format!("https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}");
    let xml = String::from_utf8_lossy(&fetch_bytes(&url)?).into_owned();
    let now = now_unix();
    let mut out = Vec::new();
    let channel = xml
        .split("<entry>")
        .next()
        .and_then(|h| tag(h, "name"))
        .map(|s| xml_unescape(&s))
        .unwrap_or_default();
    for entry in xml.split("<entry>").skip(1) {
        let Some(id) = tag(entry, "yt:videoId") else {
            continue;
        };
        let published = tag(entry, "published")
            .and_then(|d| parse_iso_date(&d))
            .unwrap_or(0);
        let views = entry
            .split("<media:statistics views=\"")
            .nth(1)
            .and_then(|r| r.split('"').next())
            .and_then(|v| v.parse::<u64>().ok());
        let mut meta = Vec::new();
        if let Some(v) = views {
            meta.push(t!("{} visualizaciones", compact_count(v)));
        }
        if published > 0 {
            meta.push(relative_time(now - published));
        }
        let short = entry.contains("/shorts/");
        out.push((
            Item {
                kind: if short { Kind::Short } else { Kind::Video },
                thumbnail: if short {
                    short_thumb(&id)
                } else {
                    video_thumb(&id)
                },
                title: tag(entry, "title")
                    .map(|s| xml_unescape(&s))
                    .unwrap_or_default(),
                channel: tag(entry, "name")
                    .map(|s| xml_unescape(&s))
                    .unwrap_or_else(|| channel.clone()),
                channel_id: channel_id.to_string(),
                meta: meta.join(" · "),
                id,
                ..Default::default()
            },
            published,
        ));
    }
    if out.is_empty() && !xml.contains("<feed") {
        return Err(t!("El canal no tiene feed").into());
    }
    Ok(out)
}

fn tag(s: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let start = s.find(&open)? + open.len();
    let end = s[start..].find(&format!("</{name}>"))? + start;
    Some(s[start..end].trim().to_string())
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// «2026-12-19T17:02:56+00:00» → segundos Unix.
fn parse_iso_date(s: &str) -> Option<i64> {
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hh, mm, ss) = (
        num(11, 13).unwrap_or(0),
        num(14, 16).unwrap_or(0),
        num(17, 19).unwrap_or(0),
    );
    // Días desde 1970-01-01 (algoritmo de Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let mut t = days * 86400 + hh * 3600 + mm * 60 + ss;
    // Zona horaria «+hh:mm» / «-hh:mm».
    if let Some(tz) = s
        .get(19..)
        .filter(|z| z.len() >= 6 && (z.starts_with('+') || z.starts_with('-')))
    {
        let off =
            tz[1..3].parse::<i64>().unwrap_or(0) * 3600 + tz[4..6].parse::<i64>().unwrap_or(0) * 60;
        t -= if tz.starts_with('+') { off } else { -off };
    }
    Some(t)
}

pub fn relative_time(secs: i64) -> String {
    let secs = secs.max(0);
    let (n, one, many) = match secs {
        s if s < 3600 => ((s / 60).max(1), t!("minuto"), t!("minutos")),
        s if s < 86400 => (s / 3600, t!("hora"), t!("horas")),
        s if s < 7 * 86400 => (s / 86400, t!("día"), t!("días")),
        s if s < 30 * 86400 => (s / (7 * 86400), t!("semana"), t!("semanas")),
        s if s < 365 * 86400 => (s / (30 * 86400), t!("mes"), t!("meses")),
        s => (s / (365 * 86400), t!("año"), t!("años")),
    };
    t!("hace {} {}", n, if n == 1 { one } else { many })
}

/// 869675 → «869 K», 1234567 → «1,2 M» (en inglés, «1.2M»).
pub fn compact_count(n: u64) -> String {
    let spanish = ui_language() == "es";
    let one_decimal = |v: f64, unit: &str| {
        let text = if v < 10.0 {
            let s = format!("{:.1} {unit}", v).replace(".0 ", " ");
            if spanish {
                s.replace('.', ",")
            } else {
                s
            }
        } else {
            format!("{:.0} {unit}", v.floor())
        };
        // En inglés va junto: «1.2M».
        if spanish {
            text
        } else {
            text.replace(' ', "")
        }
    };
    match n {
        n if n < 1_000 => n.to_string(),
        n if n < 1_000_000 => one_decimal(n as f64 / 1e3, "K"),
        n if n < 1_000_000_000 => one_decimal(n as f64 / 1e6, "M"),
        n => one_decimal(n as f64 / 1e9, if spanish { "mil M" } else { "B" }),
    }
}

// --- Análisis de las respuestas --------------------------------------------------

/// Partes de la respuesta que nunca contienen resultados (menús, anuncios…).
const SKIP: &[&str] = &[
    "adSlotRenderer",
    "promotedSparklesWebRenderer",
    "searchPyvRenderer",
    "menu",
    "menuRenderer",
    "menuButton",
    "sheetViewModel",
    "unifiedSharePanelRenderer",
    "frameworkUpdates",
    "responseContext",
    "trackingParams",
    "loggingDirectives",
];

const ITEM_KEYS: &[&str] = &[
    "videoRenderer",
    "compactVideoRenderer",
    "gridVideoRenderer",
    "playlistVideoRenderer",
    "playlistPanelVideoRenderer",
    "lockupViewModel",
    "tileRenderer",
    "shortsLockupViewModel",
    "reelItemRenderer",
    "channelRenderer",
    "gridChannelRenderer",
    "playlistRenderer",
    "gridPlaylistRenderer",
    "compactPlaylistRenderer",
    "radioRenderer",
    "compactRadioRenderer",
];

fn collect(v: &Value, out: &mut Vec<Item>, cont: &mut Option<String>) {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                if SKIP.contains(&k.as_str()) {
                    continue;
                }
                if k == "continuationItemRenderer" {
                    if let Some(t) =
                        find(val, "continuationCommand").and_then(|c| c["token"].as_str())
                    {
                        *cont = Some(t.to_string());
                    }
                    continue;
                }
                if ITEM_KEYS.contains(&k.as_str()) {
                    if let Some(item) =
                        parse_item(k, val).filter(|i| !i.id.is_empty() && !i.title.is_empty())
                    {
                        out.push(item);
                    }
                    continue;
                }
                collect(val, out, cont);
            }
        }
        Value::Array(a) => {
            for x in a {
                collect(x, out, cont);
            }
        }
        _ => {}
    }
}

fn dedup(items: &mut Vec<Item>) {
    let mut seen = std::collections::HashSet::new();
    items.retain(|i| seen.insert((i.kind as u8, i.id.clone())));
}

fn parse_item(key: &str, v: &Value) -> Option<Item> {
    match key {
        "lockupViewModel" => parse_lockup(v),
        "tileRenderer" => parse_tile(v),
        "shortsLockupViewModel" => {
            let id = find(v, "reelWatchEndpoint")
                .and_then(|e| e["videoId"].as_str())
                .map(str::to_string)
                .or_else(|| {
                    v["entityId"]
                        .as_str()
                        .map(|e| e.trim_start_matches("shorts-shelf-item-").to_string())
                })?;
            Some(Item {
                kind: Kind::Short,
                thumbnail: short_thumb(&id),
                title: text(&v["overlayMetadata"]["primaryText"]),
                meta: text(&v["overlayMetadata"]["secondaryText"]),
                id,
                ..Default::default()
            })
        }
        "reelItemRenderer" => {
            let id = v["videoId"].as_str()?.to_string();
            Some(Item {
                kind: Kind::Short,
                thumbnail: short_thumb(&id),
                title: text(&v["headline"]),
                meta: text(&v["viewCountText"]),
                id,
                ..Default::default()
            })
        }
        "channelRenderer" | "gridChannelRenderer" => {
            let id = v["channelId"].as_str()?.to_string();
            // YouTube pone el @usuario en subscriberCountText y los
            // suscriptores en videoCountText; se muestran los que haya.
            let meta: Vec<String> = ["subscriberCountText", "videoCountText"]
                .iter()
                .map(|k| text(&v[*k]))
                .filter(|s| !s.is_empty())
                .collect();
            Some(Item {
                kind: Kind::Channel,
                title: text(&v["title"]),
                thumbnail: avatar_url(&best_image(&v["thumbnail"])),
                meta: meta.join(" · "),
                channel_id: id.clone(),
                id,
                ..Default::default()
            })
        }
        "playlistRenderer"
        | "gridPlaylistRenderer"
        | "compactPlaylistRenderer"
        | "radioRenderer"
        | "compactRadioRenderer" => {
            let id = v["playlistId"].as_str()?.to_string();
            let mix = key.contains("adio") || is_mix(&id);
            let owner = ["longBylineText", "shortBylineText", "ownerText"]
                .iter()
                .map(|k| &v[*k])
                .find(|x| x.is_object());
            let mut count = first_text(v, &["videoCountText", "videoCountShortText"]);
            if count.is_empty() {
                if let Some(n) = v["videoCount"].as_str() {
                    count = t!("{} vídeos", n);
                }
            }
            let thumb = ["thumbnails", "thumbnail", "thumbnailRenderer"]
                .iter()
                .map(|k| best_image(&v[*k]))
                .find(|u| !u.is_empty())
                .unwrap_or_default();
            Some(Item {
                kind: if mix { Kind::Mix } else { Kind::Playlist },
                video_id: find(v, "watchEndpoint")
                    .and_then(|w| w["videoId"].as_str())
                    .unwrap_or("")
                    .to_string(),
                title: text(&v["title"]),
                channel: owner.map(text).unwrap_or_default(),
                channel_id: owner.and_then(browse_id_in).unwrap_or_default(),
                thumbnail: thumb,
                duration: count,
                id,
                ..Default::default()
            })
        }
        // videoRenderer y variantes.
        _ => {
            let id = v["videoId"].as_str()?.to_string();
            let title = first_text(v, &["title", "headline"]);
            let owner = ["longBylineText", "ownerText", "shortBylineText"]
                .iter()
                .map(|k| &v[*k])
                .find(|x| x.is_object());
            let overlay = find(
                &v["thumbnailOverlays"],
                "thumbnailOverlayTimeStatusRenderer",
            );
            let mut duration = text(&v["lengthText"]);
            if duration.is_empty() {
                duration = overlay.map(|o| text(&o["text"])).unwrap_or_default();
            }
            let live = overlay.is_some_and(|o| o["style"].as_str() == Some("LIVE"))
                || v["badges"].to_string().contains("LIVE_NOW");
            let mut meta = Vec::new();
            for k in ["shortViewCountText", "publishedTimeText"] {
                let t = text(&v[k]);
                if !t.is_empty() {
                    meta.push(t);
                }
            }
            if meta.is_empty() {
                let t = text(&v["viewCountText"]);
                if !t.is_empty() {
                    meta.push(t);
                }
            }
            if meta.is_empty() {
                meta.push(text(&v["videoInfo"]));
            }
            let short = v["navigationEndpoint"]["reelWatchEndpoint"].is_object();
            Some(Item {
                kind: if short { Kind::Short } else { Kind::Video },
                thumbnail: if short {
                    short_thumb(&id)
                } else {
                    video_thumb(&id)
                },
                title,
                channel: owner.map(text).unwrap_or_default(),
                channel_id: owner.and_then(browse_id_in).unwrap_or_default(),
                duration: if live { String::new() } else { duration },
                meta: meta
                    .into_iter()
                    .filter(|m| !m.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · "),
                live,
                preview: find(&v["richThumbnail"], "movingThumbnailDetails")
                    .and_then(|m| m["thumbnails"][0]["url"].as_str())
                    .unwrap_or("")
                    .to_string(),
                id,
                ..Default::default()
            })
        }
    }
}

fn parse_lockup(v: &Value) -> Option<Item> {
    let id = v["contentId"].as_str()?.to_string();
    let kind_str = v["contentType"].as_str().unwrap_or("");
    let md = &v["metadata"]["lockupMetadataViewModel"];
    let title = text(&md["title"]);

    // Filas de metadatos: [[canal], [visualizaciones, fecha]] en vídeos.
    let mut rows: Vec<Vec<(String, bool)>> = Vec::new();
    for row in md["metadata"]["contentMetadataViewModel"]["metadataRows"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let parts: Vec<(String, bool)> = row["metadataParts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let t = &p["text"];
                // El texto accesible es la versión completa del abreviado:
                // «hace 4 años» en vez de «hace 4 a», «42 mil visualizaciones»
                // en vez de «42 K» junto a un icono.
                let s = p["accessibilityLabel"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| text(t));
                (!s.trim().is_empty()).then(|| (s, t["commandRuns"].is_array()))
            })
            .collect();
        if !parts.is_empty() {
            rows.push(parts);
        }
    }
    // Las teles ponen todo en una fila sin enlaces: [canal, visualizaciones, fecha].
    let video = matches!(
        kind_str,
        "LOCKUP_CONTENT_TYPE_VIDEO" | "LOCKUP_CONTENT_TYPE_MUSIC"
    );
    if video && rows.len() == 1 && rows[0].len() >= 3 && !rows[0][0].1 {
        rows[0][0].1 = true;
    }
    let (channel, meta_rows): (String, &[Vec<(String, bool)>]) = if rows.len() >= 2 {
        (
            rows[0]
                .iter()
                .map(|p| p.0.as_str())
                .collect::<Vec<_>>()
                .join(" · "),
            &rows[1..],
        )
    } else if rows.len() == 1 && rows[0].len() > 1 && rows[0][0].1 {
        (rows[0][0].0.clone(), &[])
    } else {
        (String::new(), &rows[..])
    };
    let mut meta: Vec<String> = meta_rows.iter().flatten().map(|p| p.0.clone()).collect();
    if rows.len() == 1 && rows[0].len() > 1 && rows[0][0].1 {
        meta = rows[0][1..].iter().map(|p| p.0.clone()).collect();
    }
    let channel_id = browse_id_in(&md["metadata"])
        .or_else(|| browse_id_in(&md["image"]))
        .unwrap_or_default();

    let badges: Vec<&Value> = find_all(&v["contentImage"], "thumbnailBadgeViewModel");
    let live = badges
        .iter()
        .any(|b| b["badgeStyle"].as_str().is_some_and(|s| s.contains("LIVE")));
    let badge = badges
        .iter()
        .map(|b| text(&b["text"]))
        .find(|t| !t.is_empty())
        .unwrap_or_default();

    // Animación al dejar el puntero encima (ver `preview.rs`).
    let preview = find(&v["contentImage"], "animatedThumbnailOverlayViewModel")
        .and_then(|a| a["thumbnail"]["sources"][0]["url"].as_str())
        .unwrap_or("")
        .to_string();
    let mut item = Item {
        id: id.clone(),
        title,
        channel,
        channel_id,
        meta: meta.join(" · "),
        live,
        preview,
        ..Default::default()
    };
    match kind_str {
        // Las teles marcan además la música y los Shorts.
        "LOCKUP_CONTENT_TYPE_VIDEO" | "LOCKUP_CONTENT_TYPE_MUSIC" | "LOCKUP_CONTENT_TYPE_SHORT" => {
            let short = find(v, "reelWatchEndpoint").is_some();
            item.kind = if short { Kind::Short } else { Kind::Video };
            item.thumbnail = if short {
                short_thumb(&id)
            } else {
                video_thumb(&id)
            };
            item.duration = if live { String::new() } else { badge };
        }
        "LOCKUP_CONTENT_TYPE_CHANNEL" => {
            item.kind = Kind::Channel;
            item.channel_id = id;
            item.thumbnail = avatar_url(&best_image(&v["contentImage"]));
        }
        _ => {
            // Listas, mixes, pódcasts y álbumes: sólo la primera fila de datos
            // («Actualizada hoy»), sin enlaces («Ver lista completa») ni la
            // lista de canciones de los mixes.
            item.meta = meta_rows
                .first()
                .map(|r| {
                    r.iter()
                        .filter(|p| !p.1)
                        .map(|p| p.0.clone())
                        .collect::<Vec<_>>()
                        .join(" · ")
                })
                .unwrap_or_default();
            item.kind = if is_mix(&id) {
                Kind::Mix
            } else {
                Kind::Playlist
            };
            item.video_id = find(v, "watchEndpoint")
                .and_then(|w| w["videoId"].as_str())
                .unwrap_or("")
                .to_string();
            item.thumbnail = best_image(&v["contentImage"]);
            item.duration = badge;
        }
    }
    Some(item)
}

/// Tarjeta del cliente de las teles cuando hay sesión iniciada («Para ti»,
/// suscripciones). Los datos van en una línea: [canal, «•», visualizaciones,
/// «•», fecha]; el texto accesible es la versión completa del abreviado.
fn parse_tile(v: &Value) -> Option<Item> {
    let id = v["contentId"].as_str()?.to_string();
    let md = &v["metadata"]["tileMetadataRenderer"];
    let parts: Vec<String> = md["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|l| l["lineRenderer"]["items"].as_array().into_iter().flatten())
        .map(|i| {
            let t = &i["lineItemRenderer"]["text"];
            t["accessibility"]["accessibilityData"]["label"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| text(t))
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "•")
        .collect();
    let header = &v["header"]["tileHeaderRenderer"];
    let overlay = find(
        &header["thumbnailOverlays"],
        "thumbnailOverlayTimeStatusRenderer",
    );
    let live = overlay.is_some_and(|o| o["style"].as_str() == Some("LIVE"));
    let mut item = Item {
        id: id.clone(),
        title: text(&md["title"]),
        live,
        ..Default::default()
    };
    match v["contentType"].as_str().unwrap_or("") {
        "TILE_CONTENT_TYPE_VIDEO" => {
            item.kind = Kind::Video;
            item.thumbnail = video_thumb(&id);
            item.duration = if live {
                String::new()
            } else {
                overlay.map(|o| text(&o["text"])).unwrap_or_default()
            };
            if parts.len() >= 2 {
                item.channel = parts[0].clone();
                item.meta = parts[1..].join(" · ");
            } else {
                item.meta = parts.join(" · ");
            }
            item.channel_id = browse_id_in(v).unwrap_or_default();
        }
        "TILE_CONTENT_TYPE_SHORTS" | "TILE_CONTENT_TYPE_SHORT" => {
            item.kind = Kind::Short;
            item.thumbnail = short_thumb(&id);
            item.meta = parts.join(" · ");
        }
        "TILE_CONTENT_TYPE_CHANNEL" => {
            item.kind = Kind::Channel;
            item.channel_id = id;
            item.thumbnail = avatar_url(&best_image(&header["thumbnail"]));
            item.meta = parts.join(" · ");
        }
        "TILE_CONTENT_TYPE_PLAYLIST" => {
            item.kind = if is_mix(&id) {
                Kind::Mix
            } else {
                Kind::Playlist
            };
            item.video_id = find(v, "watchEndpoint")
                .and_then(|w| w["videoId"].as_str())
                .unwrap_or("")
                .to_string();
            item.thumbnail = best_image(&header["thumbnail"]);
            item.duration = overlay.map(|o| text(&o["text"])).unwrap_or_default();
            item.meta = parts.join(" · ");
        }
        _ => return None,
    }
    Some(item)
}

/// Los mixes («RD…» + vídeo, «RDEM…», «RDMM…») son listas infinitas que sólo
/// se abren desde un vídeo; las listas de YouTube Music («RDCLAK…») son
/// listas normales.
fn is_mix(id: &str) -> bool {
    id.starts_with("RD") && !id.starts_with("RDCLAK")
}

fn parse_header(v: &Value) -> Option<Header> {
    let cm = &v["metadata"]["channelMetadataRenderer"];
    let pm = &v["metadata"]["playlistMetadataRenderer"];
    let hdr = &v["header"];
    let mut h = Header::default();
    if cm.is_object() {
        h.title = text(&cm["title"]);
        h.channel_id = cm["externalId"].as_str().unwrap_or("").to_string();
        h.avatar = avatar_url(&best_image(&cm["avatar"]));
    } else if pm.is_object() {
        h.title = text(&pm["title"]);
    }
    if h.title.is_empty() {
        h.title = find(hdr, "pageTitle").map(text).unwrap_or_default();
    }
    if h.title.is_empty() {
        h.title = find(hdr, "title").map(text).unwrap_or_default();
    }
    if h.avatar.is_empty() {
        if let Some(a) = find(hdr, "avatarViewModel") {
            h.avatar = avatar_url(&best_image(a));
        }
    }
    let rows = find(hdr, "contentMetadataViewModel").map(|m| &m["metadataRows"]);
    let mut meta = Vec::new();
    for row in rows.and_then(Value::as_array).into_iter().flatten() {
        for p in row["metadataParts"].as_array().into_iter().flatten() {
            let t = text(&p["text"]);
            if !t.trim().is_empty() {
                meta.push(t);
            }
        }
    }
    h.meta = meta.join(" · ");
    if h.channel_id.is_empty() && pm.is_object() {
        h.channel_id = browse_id_in(hdr).unwrap_or_default();
    }
    (!h.title.is_empty()).then_some(h)
}

// --- Utilidades JSON --------------------------------------------------------------

/// Texto de los formatos de YouTube: {simpleText}, {runs:[{text}]}, {content}.
fn text(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    if let Some(s) = v["simpleText"].as_str() {
        return s.to_string();
    }
    if let Some(runs) = v["runs"].as_array() {
        return runs.iter().filter_map(|r| r["text"].as_str()).collect();
    }
    if let Some(s) = v["content"].as_str() {
        return s.to_string();
    }
    v.get("text").map(text).unwrap_or_default()
}

/// Primera aparición de `key` (búsqueda en profundidad).
fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(map) => {
            if let Some(x) = map.get(key) {
                return Some(x);
            }
            map.values().find_map(|x| find(x, key))
        }
        Value::Array(a) => a.iter().find_map(|x| find(x, key)),
        _ => None,
    }
}

fn find_all<'a>(v: &'a Value, key: &str) -> Vec<&'a Value> {
    let mut out = Vec::new();
    fn go<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
        match v {
            Value::Object(map) => {
                for (k, x) in map {
                    if k == key {
                        out.push(x);
                    } else {
                        go(x, key, out);
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|x| go(x, key, out)),
            _ => {}
        }
    }
    go(v, key, &mut out);
    out
}

/// El primero de los textos `keys` de `v` que no esté vacío.
fn first_text(v: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|k| text(&v[*k]))
        .find(|t| !t.is_empty())
        .unwrap_or_default()
}

/// Id de canal (UC…) de un enlace dentro de `v`.
fn browse_id_in(v: &Value) -> Option<String> {
    find_all(v, "browseEndpoint")
        .into_iter()
        .filter_map(|e| e["browseId"].as_str())
        .find(|id| id.starts_with("UC"))
        .map(str::to_string)
}

/// URL de la imagen más adecuada (≈ 320 px de ancho) dentro de `v`.
fn best_image(v: &Value) -> String {
    let mut list: Vec<(u64, String)> = Vec::new();
    for key in ["thumbnails", "sources"] {
        for arr in find_all(v, key) {
            for t in arr.as_array().into_iter().flatten() {
                if let Some(u) = t["url"].as_str() {
                    list.push((t["width"].as_u64().unwrap_or(0), u.to_string()));
                }
            }
        }
        if !list.is_empty() {
            break;
        }
    }
    let pick = list
        .iter()
        .filter(|(w, _)| *w >= 300)
        .min_by_key(|(w, _)| *w)
        .or_else(|| list.iter().max_by_key(|(w, _)| *w))
        .map(|x| x.1.clone())
        .unwrap_or_default();
    if pick.starts_with("//") {
        format!("https:{pick}")
    } else {
        pick
    }
}

/// Avatares de canal a 176 px (las URL de yt3 aceptan el tamaño como `=sN`).
fn avatar_url(url: &str) -> String {
    avatar_sized(url, 176)
}

/// El avatar de yt3 a `size` px (si la URL no lleva tamaño, tal cual).
pub fn avatar_sized(url: &str, size: u32) -> String {
    if let Some(pos) = url.rfind("=s") {
        let digits = url[pos + 2..]
            .chars()
            .take_while(char::is_ascii_digit)
            .count();
        if digits > 0 {
            return format!("{}=s{size}{}", &url[..pos], &url[pos + 2 + digits..]);
        }
    }
    url.to_string()
}

use crate::ids::ContentId;

/// URL viva de la miniatura según la fuente (match exhaustivo: una fuente
/// nueva exige decidir aquí cómo se llama su CDN de miniaturas).
pub fn video_thumb_url(id: &ContentId) -> String {
    match id.source {
        crate::ids::SourceId::V1 => video_thumb(&id.id),
        #[cfg(debug_assertions)]
        crate::ids::SourceId::Fixture => format!("fijo-miniatura-{}", id.id),
    }
}

pub fn video_thumb(id: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")
}

/// Miniatura vertical (268×480).
fn short_thumb(id: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/frame0.jpg")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert_eq!(
            description_markdown("0:00 Intro [1]\n\n(1:02:03) fin*"),
            "[0\\:00](t:0) Intro \\[1\\]\n\n\u{a0}\n\n\\([1\\:02\\:03](t:3723)\\) fin\\*\n\n"
        );
        // Horas del día, proporciones, versiones y enlaces no lo son.
        for text in [
            "a las 12:30h",
            "formato 16:9",
            "v1:23",
            "https://x.y/1:23",
            "1:75",
            "2024:01:02:03",
        ] {
            assert!(!description_markdown(text).contains("](t:"), "{text}");
        }
        let link = |l: &str| link_start(&format!("https://youtu.be/jNQXAC9IVRw?{l}"));
        assert_eq!(link("si=x&t=90"), Some(90.0));
        assert_eq!(link("t=1h2m3s"), Some(3723.0));
        assert_eq!((link("t=0"), link("t=x"), link("si=t")), (None, None, None));
    }

    #[test]
    fn classify_input() {
        assert_eq!(
            classify("lofi hip hop"),
            Target::Search("lofi hip hop".into())
        );
        assert_eq!(
            classify("https://youtu.be/jNQXAC9IVRw"),
            Target::Video("jNQXAC9IVRw".into())
        );
        assert_eq!(
            classify("https://www.youtube.com/playlist?list=PL123"),
            Target::Playlist("PL123".into())
        );
        assert_eq!(
            classify("https://www.youtube.com/channel/UCXuqSBlHAE6Xw-yeJA0Tunw/videos"),
            Target::Channel("UCXuqSBlHAE6Xw-yeJA0Tunw".into())
        );
        assert_eq!(
            classify("youtube.com/@LinusTechTips"),
            Target::Resolve("https://www.youtube.com/@LinusTechTips".into())
        );
        assert_eq!(
            classify("https://www.youtube.com/results?search_query=hola+mundo%21"),
            Target::Search("hola mundo!".into())
        );
        assert_eq!(
            classify("https://vimeo.com/123"),
            Target::OtherUrl("https://vimeo.com/123".into())
        );
    }

    /// Tarjetas del cliente de las teles (inicio con código): todo en una fila.
    #[test]
    fn tv_lockups() {
        let row = |parts: &[(&str, Option<&str>)]| json!({ "metadataParts": parts.iter().map(|(t, a)| json!({ "text": { "content": t }, "accessibilityLabel": a })).collect::<Vec<_>>() });
        let lockup = |kind: &str, short: bool| {
            let mut v = json!({
                "contentId": "0S_SnT1ah7M",
                "contentType": kind,
                "metadata": { "lockupMetadataViewModel": {
                    "title": { "content": "Lofi Zen" },
                    "metadata": { "contentMetadataViewModel": { "metadataRows": [row(&[("Lofi Girl", None), ("198 K", Some("198 mil visualizaciones")), ("hace 5 m", Some("hace 5 meses"))])] } }
                } },
                "contentImage": { "thumbnailViewModel": { "overlays": [{ "thumbnailBadgeViewModel": { "text": "3:21:07" } }] } }
            });
            if short {
                v["rendererContext"] = json!({ "commandContext": { "onTap": { "innertubeCommand": { "reelWatchEndpoint": { "videoId": "0S_SnT1ah7M" } } } } });
            }
            v
        };
        let it = parse_lockup(&lockup("LOCKUP_CONTENT_TYPE_MUSIC", false)).unwrap();
        assert_eq!(
            (
                it.kind,
                it.channel.as_str(),
                it.meta.as_str(),
                it.duration.as_str()
            ),
            (
                Kind::Video,
                "Lofi Girl",
                "198 mil visualizaciones · hace 5 meses",
                "3:21:07"
            )
        );
        assert_eq!(
            parse_lockup(&lockup("LOCKUP_CONTENT_TYPE_SHORT", true))
                .unwrap()
                .kind,
            Kind::Short
        );
        let feed = json!({ "contents": { "tvBrowseRenderer": { "content": { "tvSurfaceContentRenderer": { "content": { "sectionListRenderer": {
            "contents": [{ "shelfRenderer": { "content": { "horizontalListRenderer": {
                "items": [{ "lockupViewModel": lockup("LOCKUP_CONTENT_TYPE_VIDEO", false) }],
                "continuations": [{ "nextContinuationData": { "continuation": "fila" } }]
            } } } }],
            "continuations": [{ "nextContinuationData": { "continuation": "más" } }]
        } } } } } } });
        assert_eq!(tv_continuation(&feed["contents"]).as_deref(), Some("más"));
    }

    /// Tarjetas de las teles con sesión iniciada.
    #[test]
    fn tv_tiles() {
        let item = |t: &str, a: Option<&str>| json!({ "lineItemRenderer": { "text": { "simpleText": t, "accessibility": a.map(|l| json!({ "accessibilityData": { "label": l } })) } } });
        let tile = |kind: &str| {
            json!({ "tileRenderer": {
            "contentId": "0S_SnT1ah7M",
            "contentType": kind,
            "header": { "tileHeaderRenderer": { "thumbnailOverlays": [{ "thumbnailOverlayTimeStatusRenderer": { "style": "DEFAULT", "text": { "simpleText": "12:34" } } }] } },
            "metadata": { "tileMetadataRenderer": {
                "title": { "simpleText": "Lofi Zen" },
                "lines": [{ "lineRenderer": { "items": [item("Lofi Girl", None), item(" • ", None), item("", None), item("198 K", Some("198 mil visualizaciones")), item(" • ", None), item("hace 5 m", Some("hace 5 meses"))] } }]
            } },
            "onLongPressCommand": { "showMenuCommand": { "menu": { "menuRenderer": { "items": [{ "menuNavigationItemRenderer": { "navigationEndpoint": { "browseEndpoint": { "browseId": "UCSJ4gkVC6NrvII8umztf0Ow" } } } }] } } } }
        } })
        };
        let page = json!({ "contents": [tile("TILE_CONTENT_TYPE_VIDEO"), tile("TILE_CONTENT_TYPE_SHORTS"), { "adSlotRenderer": tile("TILE_CONTENT_TYPE_VIDEO") }] });
        let mut items = Vec::new();
        collect(&page, &mut items, &mut None);
        assert_eq!(items.len(), 2);
        let v = &items[0];
        assert_eq!(
            (
                v.kind,
                v.title.as_str(),
                v.channel.as_str(),
                v.channel_id.as_str(),
                v.meta.as_str(),
                v.duration.as_str()
            ),
            (
                Kind::Video,
                "Lofi Zen",
                "Lofi Girl",
                "UCSJ4gkVC6NrvII8umztf0Ow",
                "198 mil visualizaciones · hace 5 meses",
                "12:34"
            )
        );
        assert_eq!(items[1].kind, Kind::Short);
    }

    #[test]
    fn dates_and_counts() {
        assert_eq!(parse_iso_date("1970-01-02T00:00:00+00:00"), Some(86400));
        assert_eq!(
            parse_iso_date("2000-01-01T00:00:00+00:00"),
            Some(946_684_800)
        );
        assert_eq!(
            parse_iso_date("2000-01-01T01:00:00+01:00"),
            Some(946_684_800)
        );
        assert_eq!(compact_count(869_675), "869 K");
        assert_eq!(compact_count(1_234_567), "1,2 M");
        assert_eq!(compact_count(2_000), "2 K");
        assert_eq!(relative_time(3 * 86400), "hace 3 días");
        assert_eq!(relative_time(40), "hace 1 minuto");
        assert_eq!(
            avatar_url("https://yt3.ggpht.com/abc=s68-c-k-c0x00ffffff-no-rj"),
            "https://yt3.ggpht.com/abc=s176-c-k-c0x00ffffff-no-rj"
        );
    }

    /// Suscripciones de la tele: un canal por pestaña, con el id en los
    /// parámetros (protobuf en base64); la primera («Todo») no es un canal.
    #[test]
    fn subscribed_channels_from_tabs() {
        let v = json!({ "tvSecondaryNavRenderer": { "sections": [{ "tvSecondaryNavSectionRenderer": { "tabs": [
            { "tabRenderer": { "title": "Todo", "endpoint": { "browseEndpoint": { "browseId": "FEsubscriptions" } } } },
            { "tabRenderer": { "title": "Canal", "presentationStyle": { "style": "NEW_CONTENT" },
                "thumbnail": { "thumbnails": [{ "url": "//yt3.ggpht.com/a=s48", "width": 48 }] },
                "endpoint": { "browseEndpoint": { "browseId": "FEsubscriptions", "params": "igMaChhVQ2FiY2RlZmdoaWprbG1ub3BxcnN0Xy0%3D" } } } },
        ] } }] } });
        let channels = subscribed_channels(&v).unwrap();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].id, "UCabcdefghijklmnopqrst_-");
        assert_eq!(
            (
                channels[0].name.as_str(),
                channels[0].avatar.as_str(),
                channels[0].fresh
            ),
            ("Canal", "https://yt3.ggpht.com/a=s48", true)
        );
    }

    /// Consultas reales a YouTube: `cargo test -- --ignored live_api --nocapture`.
    #[test]
    #[ignore = "consulta YouTube por internet"]
    fn live_api() {
        let s = search("lofi hip hop", SearchFilter::All).unwrap();
        println!(
            "búsqueda: {} resultados, continuación: {}",
            s.items.len(),
            s.continuation.is_some()
        );
        for i in s.items.iter().take(6) {
            println!(
                "  {:?} {} | {} | {} | {} | {}",
                i.kind, i.id, i.title, i.channel, i.duration, i.meta
            );
        }
        assert!(s.items.iter().filter(|i| i.kind == Kind::Video).count() >= 5);
        let more = continuation(Endpoint::Search, s.continuation.as_deref().unwrap()).unwrap();
        println!("más resultados: {}", more.items.len());
        assert!(!more.items.is_empty());

        let ch = browse("UCXuqSBlHAE6Xw-yeJA0Tunw", None).unwrap();
        let h = ch.header.clone().unwrap();
        println!(
            "canal: {} | {} | {} | pestañas {:?}",
            h.title,
            h.meta,
            h.avatar,
            ch.tabs.iter().map(|t| &t.title).collect::<Vec<_>>()
        );
        let vids = browse("UCXuqSBlHAE6Xw-yeJA0Tunw", Some(&ch.tabs[0].params)).unwrap();
        println!(
            "vídeos del canal: {} (cont {})",
            vids.items.len(),
            vids.continuation.is_some()
        );
        for i in vids.items.iter().take(3) {
            println!(
                "  {} | {} | {} | {}",
                i.title, i.channel, i.duration, i.meta
            );
        }
        assert!(vids.items.len() >= 20);

        let found = search_channel("UCuAXFkgsw1L7xaCfnd5JJOw", "together").unwrap();
        println!(
            "en el canal: {} | {:?}",
            found.items.len(),
            found.items.first().map(|i| (&i.title, &i.channel))
        );
        assert!(found.items.iter().any(|i| i.title.contains("Together")));

        let sh = shorts(None).unwrap();
        println!(
            "shorts: {} (cont {}) {:?}",
            sh.items.len(),
            sh.continuation.is_some(),
            sh.items.first().map(|i| (&i.title, &i.channel))
        );
        assert!(sh.items.len() >= 8 && sh.items.iter().filter(|i| i.title != "Short").count() >= 8);

        let w = watch("jNQXAC9IVRw").unwrap();
        println!(
            "vídeo: {} | {} ({}) {} | {} | {}",
            w.title, w.channel, w.channel_id, w.subscribers, w.views, w.date
        );
        println!(
            "relacionados: {} (cont {})",
            w.related.items.len(),
            w.related.continuation.is_some()
        );
        for i in w.related.items.iter().take(3) {
            println!(
                "  {:?} {} | {} | {} | {}",
                i.kind, i.title, i.channel, i.duration, i.meta
            );
        }
        assert!(w.related.items.len() >= 5);

        for (id, name) in [
            ("UC-9-kyTW8ZkZNDHQJ6FgpwQ", "música"),
            ("UCYfdidRxbB8Qhf0Nx7ioOYw", "noticias"),
            ("UCEgdi0XIXXZ-qJOFPf4JSKw", "deportes"),
            ("UC4R8DWoMoI7CAwX8_LjQHig", "directos"),
        ] {
            let p = browse(id, None).unwrap();
            println!("{name}: {} elementos", p.items.len());
        }
        let pl = browse("VLPLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI", None).unwrap();
        println!(
            "lista: {:?} {} vídeos",
            pl.header.map(|h| h.title),
            pl.items.len()
        );
        assert_eq!(
            resolve("https://www.youtube.com/@LinusTechTips").unwrap(),
            Target::Channel("UCXuqSBlHAE6Xw-yeJA0Tunw".into())
        );
        let feed = channel_feed("UCXuqSBlHAE6Xw-yeJA0Tunw").unwrap();
        println!(
            "rss: {} | {}",
            feed.len(),
            feed.first()
                .map(|f| format!("{} {}", f.0.title, f.0.meta))
                .unwrap_or_default()
        );
    }
}
