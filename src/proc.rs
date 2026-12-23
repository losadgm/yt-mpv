//! Registro de grupos de procesos vivos y barrido ordenado a la salida.
//!
//! Los lanzamientos (descargas, ayudante residente) crean su propio grupo
//! (`process_group(0)`) y se inscriben aquí. Así la salida —limpia o por
//! pánico— puede avisar a TODOS los descendientes, cosa que `PR_SET_PDEATHSIG`
//! no hace: la señal de muerte paternal solo llega al hijo directo, se borra
//! al bifurcar y no cruza a los nietos.
//!
//! También cierra la ventana de pgid reciclado: `signal()` no actúa si la
//! entrada ya se cosechó, y `reap` mantiene el zombi (WNOWAIT) hasta retirar
//! la entrada, fijando el pgid mientras se mata al resto del grupo.

use std::collections::BTreeMap;
use std::io;
use std::process::{Child, ExitStatus};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

struct Reg {
    next: u64,
    closing: bool,
    live: BTreeMap<u64, i32>,
}

static REG: Mutex<Reg> = Mutex::new(Reg {
    next: 0,
    closing: false,
    live: BTreeMap::new(),
});

fn reg() -> MutexGuard<'static, Reg> {
    REG.lock().unwrap_or_else(|e| e.into_inner())
}

fn killpg(pgid: i32, sig: i32) -> bool {
    unsafe { libc::kill(-pgid, sig) == 0 }
}

/// Identificador opaco de un grupo inscrito.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GroupId(u64);

/// Inscribe un grupo recién creado. El hijo DEBE haberse lanzado con
/// `process_group(0)` (el pgid coincide con su pid). Si la app ya está
/// cerrándose, el grupo recibe SIGKILL al momento.
pub fn register(pgid: i32) -> GroupId {
    let mut r = reg();
    let id = r.next;
    r.next += 1;
    r.live.insert(id, pgid);
    let closing = r.closing;
    drop(r);
    if closing {
        killpg(pgid, libc::SIGKILL);
    }
    GroupId(id)
}

/// Señaliza el grupo; no-op si ya se cosechó (cierra la ventana de pgid ajeno).
pub fn signal(id: GroupId, sig: i32) -> bool {
    let pgid = reg().live.get(&id.0).copied();
    match pgid {
        Some(p) => killpg(p, sig),
        None => false,
    }
}

/// Espera al hijo reteniendo el pgid hasta que el resto del grupo esté muerto.
///
/// Sustituye a `child.wait()`: `waitid(WNOWAIT)` deja el zombi —que fija el
/// pgid—, retira la entrada matando a los supervivientes si procede, y solo
/// entonces cosecha. `kill_rest` suele ser «hubo cancelación».
pub fn reap(id: GroupId, child: &mut Child, kill_rest: bool) -> io::Result<ExitStatus> {
    loop {
        let mut si: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                &mut si,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            break;
        }
    }
    {
        let mut r = reg();
        let closing = r.closing;
        if let Some(p) = r.live.remove(&id.0) {
            if kill_rest || closing {
                killpg(p, libc::SIGKILL);
            }
        }
    }
    child.wait()
}

/// Salida normal: TERM a todos los grupos, espera breve, luego KILL.
pub fn sweep(grace: Duration) {
    {
        let mut r = reg();
        r.closing = true;
        for &p in r.live.values() {
            killpg(p, libc::SIGTERM);
        }
    }
    let end = Instant::now() + grace;
    while Instant::now() < end && !reg().live.is_empty() {
        std::thread::sleep(Duration::from_millis(10));
    }
    for &p in reg().live.values() {
        killpg(p, libc::SIGKILL);
    }
}

/// Gancho de pánico: nunca se bloquea, KILL inmediato.
pub fn emergency_sweep() {
    let mut r = match REG.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    r.closing = true;
    for &p in r.live.values() {
        killpg(p, libc::SIGKILL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    fn sleepy(secs: u64) -> (Child, GroupId) {
        let mut cmd = Command::new("sleep");
        cmd.arg(secs.to_string());
        cmd.process_group(0);
        let mut child = cmd.spawn().expect("spawn sleep");
        let group = register(child.id() as i32);
        (child, group)
    }

    #[test]
    fn signal_y_reap_cierran_el_grupo() {
        let (mut child, group) = sleepy(60);
        assert!(signal(group, libc::SIGTERM));
        let status = reap(group, &mut child, true).expect("reap");
        assert!(!status.success()); // murió por señal, no terminó solo
        // Entrada retirada: señalizar de nuevo no toca nada (pgid ya libre).
        assert!(!signal(group, libc::SIGTERM));
        // Pero registrar de nuevo un grupo con otro pgid sigue funcionando.
        let (_c2, g2) = sleepy(60);
        assert!(signal(g2, libc::SIGKILL));
    }

    #[test]
    fn reap_sin_cancelacion_no_mata_nada_mas() {
        // Dos grupos; cosechar uno no debe afectar al otro. (Se mata al
        // primero para que reap no espere a que expire el sueño.)
        let (mut c1, g1) = sleepy(60);
        let (_c2, g2) = sleepy(60);
        assert!(signal(g1, libc::SIGTERM));
        let _ = reap(g1, &mut c1, false);
        std::thread::sleep(Duration::from_millis(100));
        let vivo = {
            let r = reg();
            r.live.contains_key(&g2.0)
        };
        assert!(vivo);
    }
}

