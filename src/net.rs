//! Estado de la conexión a Internet. Cuando algo falla por falta de red se
//! marca «sin conexión» y un hilo comprueba cada pocos segundos si ha vuelto;
//! mientras tanto la app no intenta lo que necesita Internet (miniaturas,
//! vistas previas, yt-dlp…) y ofrece lo descargado.

use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static OFFLINE: AtomicBool = AtomicBool::new(false);

pub const OFFLINE_MESSAGE: &str = "Sin conexión a Internet";

pub fn offline() -> bool {
    OFFLINE.load(Ordering::Relaxed)
}

/// ¿El error es por falta de red (y no de YouTube)? Vale para los de la app
/// y para los de yt-dlp.
pub fn is_network_error(e: &str) -> bool {
    const PATTERNS: [&str; 11] = [
        OFFLINE_MESSAGE,
        "name resolution",
        "Name or service not known",
        "No address associated",
        "Failed to resolve",
        "failed to lookup address",
        "getaddrinfo",
        "Network is unreachable",
        "No route to host",
        "Errno 101",
        "Errno 113",
    ];
    PATTERNS.iter().any(|p| e.contains(p))
}

/// Marca que no hay conexión y vigila cuándo vuelve.
pub fn went_offline() {
    if OFFLINE.swap(true, Ordering::Relaxed) {
        return;
    }
    crate::on_ui(|st| st.connection_changed());
    std::thread::spawn(|| {
        while !reachable() {
            std::thread::sleep(Duration::from_secs(3));
        }
        OFFLINE.store(false, Ordering::Relaxed);
        // Puede ser otra red: con o sin IPv6.
        *IPV6_CHECKED.lock().unwrap() = None;
        crate::on_ui(|st| st.connection_changed());
    });
}

fn reachable() -> bool {
    let Some(addr) = ("www.youtube.com", 443)
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.next())
    else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_secs(4)).is_ok()
}

// --- IPv6 --------------------------------------------------------------------

/// YouTube pide confirmar que no se es un robot según la dirección de
/// salida. Por IPv4 se suele compartir con mucha gente (una VPN como
/// Cloudflare WARP, la operadora…) y por IPv6 cada conexión suele tener la
/// suya: así que yt-dlp va por IPv6 si llega a YouTube. (Sin forzarlo, el
/// sistema prefiere IPv4 para las direcciones IPv6 de YouTube, 2001:…)
static IPV6: AtomicBool = AtomicBool::new(false);
static IPV6_CHECKED: Mutex<Option<Instant>> = Mutex::new(None);
const IPV6_RECHECK: Duration = Duration::from_secs(5 * 60);

/// Si yt-dlp debe ir por IPv6. No espera: la comprobación va en otro hilo
/// (al arrancar, cada pocos minutos y al volver la conexión).
pub fn ipv6() -> bool {
    let mut checked = IPV6_CHECKED.lock().unwrap();
    if checked.is_none_or(|t| t.elapsed() > IPV6_RECHECK) {
        *checked = Some(Instant::now());
        std::thread::spawn(|| IPV6.store(reachable_v6(), Ordering::Relaxed));
    }
    IPV6.load(Ordering::Relaxed)
}

/// Fallo de red yendo por IPv6: deja de usarlo hasta volver a comprobarlo.
/// Devuelve si se estaba usando (para repetir por IPv4).
pub fn ipv6_failed() -> bool {
    *IPV6_CHECKED.lock().unwrap() = None;
    IPV6.swap(false, Ordering::Relaxed)
}

fn reachable_v6() -> bool {
    let Ok(addrs) = ("www.youtube.com", 443).to_socket_addrs() else {
        return false;
    };
    addrs
        .filter(|a| a.is_ipv6())
        .take(1)
        .any(|a| TcpStream::connect_timeout(&a, Duration::from_secs(3)).is_ok())
}

/// Descarga un recurso directo (GitHub, CDNs de herramientas) a un fichero.
///
/// Genérico a propósito: los binarios que la app se baja no son contenido de
/// ninguna fuente, así que no pasa por el cliente de éstas. Escribe en
/// `dest.part.dl` y renombra al acabar: si algo falla, `dest` queda intacto y
/// sin sobrantes. Serializada: dos descargas del mismo destino no se pisan.
pub fn download_to(url: &str, dest: &std::path::Path) -> Result<(), String> {
    use std::io::{Read, Write};
    static FILA: Mutex<()> = Mutex::new(());
    let _turno = FILA.lock().unwrap_or_else(|e| e.into_inner());
    let part = dest.with_extension("part.dl");
    let resultado = (|| -> Result<(), String> {
        // Agente POR LLAMADA: un OnceLock helaría el proxy que hubiera en el
        // entorno; son descargas raras (arranque e instalación manual).
        let agente: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(30)))
            // Servidor que acepta y calla: sin esto la espera de cabeceras es
            // infinita y, con el mutex de serialización, bloquea el resto.
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_recv_body(Some(Duration::from_secs(600)))
            .user_agent(concat!("yt-mpv/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        let mut resp: ureq::http::Response<ureq::Body> =
            agente.get(url).call().map_err(|e| match e {
                ureq::Error::StatusCode(code) => t!("el servidor respondió con un error {}", code),
                e => t!("sin conexión ({})", e),
            })?;
        let esperado = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let mut fichero = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        let mut lector = resp.body_mut().as_reader();
        let mut buf = [0u8; 64 * 1024];
        let mut escritos = 0u64;
        loop {
            match lector.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    fichero.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                    escritos += n as u64;
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        if let Some(l) = esperado {
            if escritos != l {
                return Err(t!("descarga incompleta: {}/{} bytes", escritos, l));
            }
        }
        // Cerrar (y volcar) ANTES de renombrar: sin esto el rename puede
        // fallar o dejar datos sin volcar.
        fichero.sync_all().map_err(|e| e.to_string())?;
        drop(fichero);
        std::fs::rename(&part, dest).map_err(|e| e.to_string())
    })();
    if resultado.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    resultado
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    #[test]
    fn servidor_mudo_da_error_y_limpia() {
        // Exigido en la revisión: aceptar la conexión y no responder debe
        // producir error (~30 s), dejar dest intacto, sin .part.dl, y la
        // siguiente llamada debe poder proceder.
        use std::net::TcpListener;
        let oyente = TcpListener::bind("127.0.0.1:0").expect("bind");
        let puerto = oyente.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (socket, _) = oyente.accept().expect("accept");
            // Acepta y calla: cayará por el timeout_recv_response.
            std::thread::sleep(Duration::from_secs(45));
            drop(socket);
        });
        let dir = std::env::temp_dir().join(format!("ytmpv-mudo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("descarga.bin");
        let t0 = Instant::now();
        let r = download_to(&format!("http://127.0.0.1:{puerto}/x"), &dest);
        let tarda = t0.elapsed();
        assert!(r.is_err(), "debía caducar");
        assert!(
            tarda < Duration::from_secs(45),
            "sin timeout de cabeceras: {tarda:?}"
        );
        assert!(!dest.exists());
        assert!(!dir.join("descarga.part.dl").exists(), "sobró el .part.dl");
        // La siguiente llamada procede (el mutex de serialización no quedó preso).
        let (tx, rx) = std::sync::mpsc::channel();
        let dir2 = dir.clone();
        std::thread::spawn(move || {
            let r2 = download_to("http://127.0.0.1:1/x", &dir2.join("otro.bin"));
            let _ = tx.send(r2.is_err());
        });
        assert!(rx.recv_timeout(Duration::from_secs(10)).unwrap());
        srv.join().ok();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
