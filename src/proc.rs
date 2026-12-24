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
//!
//! Invariante de bloqueo: todo `killpg` corre CON el cerrojo tomado, de modo
//! que ninguna retirada de entrada pueda colarse entre la consulta y la señal.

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
/// cerrándose, el grupo recibe SIGKILL al momento (el líder sin cosechar fija
/// el pgid, así que un KILL concurrente duplicado es inocuo).
pub fn register(pgid: i32) -> GroupId {
    let mut r = reg();
    let id = r.next;
    r.next += 1;
    r.live.insert(id, pgid);
    let closing = r.closing;
    if closing {
        killpg(pgid, libc::SIGKILL);
    }
    drop(r);
    GroupId(id)
}

/// Señaliza el grupo CON el cerrojo tomado; no-op si ya se cosechó.
pub fn signal(id: GroupId, sig: i32) -> bool {
    let r = reg();
    match r.live.get(&id.0).copied() {
        Some(p) => killpg(p, sig),
        None => false,
    }
}

/// ¿Terminó? Si sí, se cosecha y se da de baja el grupo BAJO EL MISMO cerrojo:
/// el pid se libera al cosechar, así que entre cosechar y olvidar nadie debe
/// poder señalizar el pgid. No bloquea.
pub fn cosechar_si_termino(id: GroupId, child: &mut std::process::Child) -> bool {
    let mut r = reg();
    match child.try_wait() {
        Ok(None) => false,
        // ECHILD incluido: no hay a quién esperar.
        _ => {
            r.live.remove(&id.0);
            true
        }
    }
}

/// `SIGKILL` a TODOS los grupos inscritos. Red de seguridad de la salida: cubre
/// al que un barrido dejó tomado sin llegar a matarlo. Devuelve cuántos grupos
/// había.
pub fn kill_registered() -> usize {
    // Bajo el mismo cerrojo que inscribe y olvida: si se copiara la lista, un
    // grupo dado de baja entre la copia y la señal recibiría un pgid ajeno.
    let r = reg();
    for p in r.live.values() {
        killpg(*p, libc::SIGKILL);
    }
    r.live.len()
}

/// Olvida el grupo (ya cosechado). Un `kill` posterior no debe señalizar un
/// pgid que el SO puede haber reutilizado.
pub fn forget(id: GroupId) {
    reg().live.remove(&id.0);
}

/// `waitid` sin cosechar: el zombi retiene al líder (y el pgid) hasta llamar
/// a `child.wait()`. Reintenta en EINTR. Devuelve `false` si falla por otra
/// razón (p. ej. ECHILD): entonces el pgid ya NO está garantizado por el zombi.
fn wait_exited_nowait(pid: u32) -> bool {
    loop {
        let mut si: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::waitid(libc::P_PID, pid, &mut si, libc::WEXITED | libc::WNOWAIT) };
        if rc == 0 {
            return true;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return false;
        }
    }
}

/// Espera al hijo reteniendo el pgid hasta que el resto del grupo esté muerto.
///
/// Sustituye a `child.wait()`: `waitid(WNOWAIT)` deja el zombi —que fija el
/// pgid—, retira la entrada matando a los supervivientes si procede, y solo
/// entonces cosecha. El predicado `kill_rest` se lee BAJO EL CERROJO, después
/// de que el líder haya muerto: una cancelación lleguada durante la espera no
/// se pierde.
///
/// Si `waitid` falla (p. ej. ECHILD) el pgid no queda fijado por el zombi: se
/// retira la entrada sin `killpg` y se cosecha tal cual.
pub fn reap(
    id: GroupId,
    child: &mut Child,
    kill_rest: impl FnOnce() -> bool,
) -> io::Result<ExitStatus> {
    let pinned = wait_exited_nowait(child.id());
    {
        let mut r = reg();
        if let Some(p) = r.live.remove(&id.0) {
            if pinned && (r.closing || kill_rest()) {
                killpg(p, libc::SIGKILL);
            }
        }
    }
    child.wait()
}

/// Para dueños que descartan un hijo POSIBLEMENTE VIVO: mata primero el grupo
/// y cosecha después. NUNCA espera antes de matar (un ayudante inactivo no
/// moriría solo y colgaría la salida).
pub fn kill_and_reap(id: GroupId, child: &mut Child) -> io::Result<ExitStatus> {
    {
        let mut r = reg();
        if let Some(p) = r.live.remove(&id.0) {
            // El hijo aún sin cosechar fija el pgid.
            killpg(p, libc::SIGKILL);
        }
    }
    child.wait()
}

/// Salida normal: TERM a todos los grupos, espera breve, luego KILL (ambos con
/// el cerrojo tomado; la sona espera suelta el cerrojo en cada vuelta).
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
    let r = reg();
    for &p in r.live.values() {
        killpg(p, libc::SIGKILL);
    }
}

/// Gancho de pánico: nunca se bloquea, KILL inmediato. Reintenta brevemente si
/// el cerrojo está en disputa (10 × 2 ms); a lo sumo pierde el barrido.
pub fn emergency_sweep() {
    let mut r = None;
    for _ in 0..10 {
        match REG.try_lock() {
            Ok(g) => {
                r = Some(g);
                break;
            }
            Err(TryLockError::Poisoned(e)) => {
                r = Some(e.into_inner());
                break;
            }
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    let Some(mut r) = r else { return };
    r.closing = true;
    for &p in r.live.values() {
        killpg(p, libc::SIGKILL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    fn sleepy(secs: u64) -> (Child, GroupId) {
        let mut cmd = Command::new("sleep");
        cmd.arg(secs.to_string());
        cmd.process_group(0);
        let child = cmd.spawn().expect("spawn sleep");
        let group = register(child.id() as i32);
        (child, group)
    }

    #[test]
    fn kill_and_reap_con_hijo_vivo_devuelve_en_segundos() {
        // Defecto B de la revisión: matar ANTES de esperar no puede colgar.
        let inicio = Instant::now();
        let (mut child, group) = sleepy(60);
        kill_and_reap(group, &mut child).expect("kill_and_reap");
        assert!(inicio.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn signal_y_reap_cierran_el_grupo() {
        let (mut child, group) = sleepy(60);
        assert!(signal(group, libc::SIGTERM));
        let status = reap(group, &mut child, || true).expect("reap");
        assert!(!status.success()); // murió por señal, no terminó solo
                                    // Entrada retirada: señalizar de nuevo no toca nada (pgid ya libre).
        assert!(!signal(group, libc::SIGTERM));
        // Pero registrar de nuevo un grupo con otro pgid sigue funcionando.
        let (_c2, g2) = sleepy(60);
        assert!(signal(g2, libc::SIGKILL));
    }

    #[test]
    fn salida_natural_con_rezagado_lectores_llegan_a_eof() {
        // Patrón del waiter de descargas: líder que termina solo y un
        // descendiente del MISMO grupo sujetando el extremo de escritura de la
        // tubería. `reap(.., || true)` debe permitir que los joins acaben.
        let inicio = Instant::now();
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("echo done; sleep 60 & exit 0");
        cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        cmd.process_group(0);
        let mut child = cmd.spawn().expect("spawn sh");
        let group = register(child.id() as i32);
        let stdout = child.stdout.take().unwrap();

        let lector = std::thread::spawn(move || {
            use std::io::Read;
            let mut s = String::new();
            let mut f = stdout;
            let _ = f.read_to_string(&mut s);
            s
        });
        let status = reap(group, &mut child, || true).expect("reap");
        let salida = lector.join().expect("lector");
        let total = inicio.elapsed();
        assert!(status.success());
        assert!(salida.contains("done"));
        assert!(
            total < Duration::from_secs(10),
            "los joins colgaron: {total:?}"
        );
        // Registro vacío tras cosechar el único grupo de este test.
        let vacio = { reg().live.contains_key(&group.0) };
        assert!(!vacio);
    }

    #[test]
    fn reap_sin_cancelacion_no_mata_nada_mas() {
        // Dos grupos; cosechar uno no debe afectar al otro. (Se mata al
        // primero para que reap no espere a que expire el sueño.)
        let (mut c1, g1) = sleepy(60);
        let (_c2, g2) = sleepy(60);
        assert!(signal(g1, libc::SIGTERM));
        let _ = reap(g1, &mut c1, || false);
        std::thread::sleep(Duration::from_millis(100));
        let vivo = {
            let r = reg();
            r.live.contains_key(&g2.0)
        };
        assert!(vivo);
    }
}
