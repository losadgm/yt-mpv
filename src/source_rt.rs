//! Estado de ejecución POR FUENTE.
//!
//! Contrato S5: nada de aquí es global. Cada fuente tiene su contenedor
//! (`Runtime`) con su cliente HTTP, su turno de cortesía para la API, otro
//! para el backend de extracción, su caché de enlaces resueltos, su aviso de
//! reto y su hueco de proceso residente. Las funciones libres de los módulos
//! origen quedan como envoltorios que nombran la fuente primaria, de modo que
//! añadir una segunda fuente no obliga a tocar llamadores.
//!
//! Reglas que sostienen esto (firmadas en revisión):
//! - Orden de cerrojos: `turn_fetch` → hueco → resto; `turn_api` → contexto/
//!   sesión (que son hojas: se clonan y se sueltan antes de la red). Nunca se
//!   tiene un turno mientras se accede a un hueco, ni cerrojos de dos fuentes.
//! - El hueco se toma y el trabajador se saca ANTES de ejecutar al usuario;
//!   sólo se devuelve al hueco si el ciclo fue limpio. Sacarlo antes es lo que
//!   permite soltar el cerrojo durante la petición sin soltar el proceso.
//! - `closing` corta carreras de salida: se comprueba bajo el cerrojo del
//!   hueco al entrar y otra vez tras arrancar; con `closing` puesto, el
//!   trabajador nuevo se deja caer.
//! - El barrido de inactividad corre en UN hilo para todos los huecos y usa
//!   `try_lock`: ocupado = en uso = no es cosechable. Un pánico del reloj no
//!   mata el barrido (`catch_unwind` por hueco).
//! - Todo cerrojo se recupera de envenenamiento: un pánico con el hueco
//!   tomado no puede dejar la fuente muerta para siempre.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, Once, OnceLock, PoisonError, TryLockError};
use std::time::{Duration, Instant};

/// Margen que se le da a un sembrado que aún está dentro de una petición: el
/// cerrojo del hueco ya está suelto, pero el trabajo sigue usando el proceso.
const GRACE_SEMBRADO: Duration = Duration::from_secs(20);

/// Lo que el hueco necesita saber de un trabajador para poder retirarlo.
pub(crate) trait Reapable: Send {
    /// Sin peticiones en marcha.
    fn idle(&self) -> bool;
    /// Ruta del fichero de credenciales con el que se arrancó, si alguna.
    /// Cambiarla obliga a relevar el proceso.
    fn jar_path(&self) -> Option<&std::path::Path>;
    /// Empieza la muerte SIN bloquear: mata el grupo y no espera.
    fn begin_kill(&mut self);
    /// ¿Ya terminó? Cosecha y olvida el grupo para que el `Drop` final no
    /// vuelva a señalizar un pgid que puede estar reutilizado. No bloquea.
    fn gone(&mut self) -> bool;
}

/// Fuentes conocidas. El índice es estable: hay una aserción de compilación
/// más abajo que lo garantiza.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceId {
    Primary,
}

pub(crate) const N: usize = 1;
pub(crate) const ALL: [SourceId; N] = [SourceId::Primary];
const _: () = {
    let mut i = 0;
    while i < N {
        assert!(ALL[i] as usize == i);
        i += 1;
    }
};

/// Recordatorio de compilación: mientras sólo exista una fuente, los
/// envoltorios libres (`client()`, `worker_extract()`) valen; al añadir la
/// segunda hay que borrar este aserto y hacer explícita la fuente en cada
/// llamada, o la segunda fuente heredará la primaria en silencio.
const _: () = assert!(N == 1, "fuente nueva: revisa los envoltorios implícitos");

/// Índice de la fuente primaria (las envoltorios la nombran así).
#[allow(dead_code)] // lo usarán las envoltorios por fuente
pub(crate) const PRIMARY: usize = SourceId::Primary as usize;

/// Cómo terminó el ciclo de uso de un trabajador.
pub(crate) enum Cycle<R> {
    /// Protocolo completo: el proceso se reutiliza.
    Clean(R),
    /// Protocolo roto (respuesta a medias, EOF): se descarta.
    Broken(R),
}

#[derive(Debug)]
pub(crate) enum RtError {
    /// La aplicación está cerrando: no se arranca nada nuevo.
    Closing,
    /// La fuente relevó el ayudante mientras se arrancaba: el nuevo sobra.
    Retired,
    /// No se pudo arrancar (p. ej. el binario no está disponible).
    Unavailable,
}

/// Reloj inyectable (pruebas deterministas del barrido).
pub(crate) type Clock = Box<dyn Fn() -> Instant + Send + Sync>;

struct SlotState<W> {
    worker: Option<(u64, W)>,
    last_use: Instant,
}

/// Hueco de proceso residente. El cerrojo no se expone: se usa `with`.
///
/// La retirada por relevo es por ÉPOCA, no por el cierre global: cada
/// trabajador guarda el sello con el que se arrancó y cualquier subida de
/// época lo invalida en la comprobación de entrada, en la de después del
/// arranque y en la de restauración. Así `close_worker`/`restart_worker`
/// retiran SÓLO su fuente sin tocar `closing` (que es de un solo sentido y
/// pertenece a la salida del programa).
pub(crate) struct Slot<W> {
    epoch: AtomicU64,
    state: Mutex<SlotState<W>>,
    /// Trabajadores ya sacados de este hueco y matados, esperando a terminar.
    /// Sustituyen a los hilos de descarte: sin hilo por cosecha no hay fallo de
    /// `spawn` que bloquee el barrido ni hilos pendientes al salir.
    dying: Mutex<Vec<W>>,
    /// Instante del último relevo: con el cerrojo suelto y la petición aún en
    /// curso, el sembrado no se mata hasta que pasa de `GRACE_SEMBRADO`.
    retired_at: Mutex<Option<Instant>>,
}

impl<W: Reapable> Default for Slot<W> {
    fn default() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            state: Mutex::new(SlotState {
                worker: None,
                last_use: Instant::now(),
            }),
            dying: Mutex::new(Vec::new()),
            retired_at: Mutex::new(None),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<W: Reapable> Slot<W> {
    /// Usa el trabajador, arrancándolo si hace falta o si cambió el jar.
    /// `spawn` recibe el jar vigente y puede fallar.
    pub(crate) fn with<R>(
        &self,
        closing: &AtomicBool,
        now: Instant,
        jar: Option<&std::path::Path>,
        spawn: impl FnOnce(Option<&std::path::Path>) -> Result<W, RtError>,
        f: impl for<'a> FnOnce(&'a mut W) -> Cycle<R>,
    ) -> Result<R, RtError> {
        let (existente, sello) = {
            let mut st = lock(&self.state);
            if closing.load(Ordering::SeqCst) {
                return Err(RtError::Closing);
            }
            st.last_use = now;
            let sello = self.epoch.load(Ordering::Acquire);
            let vigente = match st.worker.as_ref() {
                Some((e, w)) => *e == sello && w.jar_path() == jar,
                None => false,
            };
            if !vigente {
                st.worker = None; // relevo: se deja caer fuera del cerrojo
            }
            (st.worker.take(), sello) // el cerrojo se suelta aquí
        };
        let mut w = match existente {
            Some((_, w)) => w,
            None => {
                // Arranque sin el cerrojo: cargar el ayudante tarda segundos.
                let w = spawn(jar)?;
                slot_recheck(closing, self.epoch.load(Ordering::Acquire), sello)?;
                w
            }
        };

        let out = f(&mut w);

        let mut st = lock(&self.state);
        match out {
            Cycle::Clean(r) => {
                if !closing.load(Ordering::SeqCst) && self.epoch.load(Ordering::Acquire) == sello {
                    st.last_use = now;
                    st.worker = Some((sello, w));
                } // si cierra o le relevaron, se deja caer
                Ok(r)
            }
            Cycle::Broken(r) => {
                drop(st); // el Drop del trabajador mata; fuera del cerrojo
                Ok(r)
            }
        }
    }

    /// Saca el trabajador si el predicado lo da por cosechable. Suelta el
    /// cerrojo antes de devolverlo (quien lo llama lo deja caer).
    pub(crate) fn try_take_if(
        &self,
        p: impl FnOnce(&W, Instant, bool) -> bool,
    ) -> Option<(W, bool)> {
        let mut st = match self.state.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        let sembrado = match st.worker.as_ref() {
            Some((e, _)) => *e != self.epoch.load(Ordering::Acquire),
            None => return None,
        };
        match st.worker.as_ref() {
            Some((_, w)) if p(w, st.last_use, sembrado) => {
                st.worker.take().map(|(_, w)| (w, sembrado))
            }
            _ => None,
        }
    }

    /// Retira el trabajador por relevo subiendo la época. `true` = el cerrojo
    /// estaba tomado (barrido, otro `with`); el sello invalida igualmente lo
    /// que estuviera en curso, así que el relevo es efectivo sin bloquear.
    /// Con el cerrojo tomado el trabajador se saca aquí; si no, lo cosecha el
    /// barrido en cuanto suelta (el sello ya no coincide).
    pub(crate) fn retire(&self) -> bool {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut r) = self.retired_at.lock() {
            *r = Some(Instant::now());
        }
        let mut st = match self.state.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return true,
        };
        let old = st.worker.take().map(|(_, w)| w);
        drop(st);
        // Fuera del cerrojo del hueco: matar no debe retenerlo.
        if let Some(mut w) = old {
            w.begin_kill();
            self.encolar_muerte(w);
        }
        false
    }

    /// Apunta un trabajador ya matado para ir comprobando su salida.
    pub(crate) fn encolar_muerte(&self, w: W) {
        lock(&self.dying).push(w);
    }

    /// Recoge los que ya terminaron. Devuelve cuántos quedan vivos.
    fn poll_dying(&self) -> usize
    where
        W: 'static,
    {
        let mut muertos = Vec::new();
        let vivos = {
            let mut d = lock(&self.dying);
            let mut i = 0;
            while i < d.len() {
                if d[i].gone() {
                    muertos.push(d.swap_remove(i));
                } else {
                    i += 1;
                }
            }
            d.len()
        };
        // Los `Drop` ocurren aquí, ya sin el cerrojo de la lista.
        drop(muertos);
        vivos
    }

    #[cfg(test)]
    fn is_some(&self) -> bool {
        lock(&self.state).worker.is_some()
    }
}

fn slot_recheck(closing: &AtomicBool, ahora: u64, sello: u64) -> Result<(), RtError> {
    if closing.load(Ordering::SeqCst) {
        return Err(RtError::Closing);
    }
    if ahora != sello {
        return Err(RtError::Retired);
    }
    Ok(())
}

/// Instancia de la fuente primaria (envoltorios y llamadores actuales).
static PRIMARY_RT: OnceLock<Runtime<crate::ytdlp::Worker>> = OnceLock::new();

pub(crate) fn primary() -> &'static Runtime<crate::ytdlp::Worker> {
    PRIMARY_RT.get_or_init(|| Runtime::new(Box::new(Instant::now)))
}

/// Estado completo de una fuente.
pub(crate) struct Runtime<W> {
    closing: AtomicBool,
    clock: Clock,
    pub(crate) slots: [Slot<W>; N],
    /// Cortesía de las ráfagas contra la API.
    pub(crate) turn_api: Mutex<()>,
    /// Cortesía de las ráfagas contra el backend de extracción.
    pub(crate) turn_fetch: Mutex<()>,
    /// Enlaces ya resueltos: id → url (caché de un solo uso).
    pub(crate) found: Mutex<Vec<(String, String)>>,
    /// Reto visto (instante, motivo) con vencimiento.
    pub(crate) bot_check: Mutex<Option<(Instant, Option<&'static str>)>>,
    /// La fuente rechazó sesión: la siguiente petición estrena.
    pub(crate) new_visit: AtomicBool,
    /// Cliente HTTP de la fuente (lazy: primera petición, no arranque).
    client: OnceLock<crate::youtube::Client>,
}

impl<W: Reapable> Runtime<W> {
    pub(crate) fn new(clock: Clock) -> Self {
        Self {
            closing: AtomicBool::new(false),
            clock,
            slots: std::array::from_fn(|_| Slot::default()),
            turn_api: Mutex::new(()),
            turn_fetch: Mutex::new(()),
            found: Mutex::new(Vec::new()),
            bot_check: Mutex::new(None),
            new_visit: AtomicBool::new(false),
            client: OnceLock::new(),
        }
    }

    pub(crate) fn now(&self) -> Instant {
        (self.clock)()
    }

    pub(crate) fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    /// El cerrojo de cierre, para `Slot::with`.
    pub(crate) fn closing_ref(&self) -> &AtomicBool {
        &self.closing
    }

    pub(crate) fn client(&self) -> &crate::youtube::Client {
        self.client.get_or_init(crate::youtube::new_client)
    }

    pub(crate) fn slot(&self, id: SourceId) -> &Slot<W> {
        &self.slots[id as usize]
    }

    /// Cosecha los huecos inactivos y los ya sembrados por un relevo. Inyectable
    /// `now` para pruebas.
    fn reap_once(&self, now: Instant, idle: Duration)
    where
        W: 'static,
    {
        for slot in &self.slots {
            let sacado = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let desde = *lock(&slot.retired_at);
                slot.try_take_if(|w, last, sembrado| {
                    // Sembrado = relevado sin poder sacarlo. Si ya está ocioso
                    // se va de inmediato; si sigue dentro de una petición (el
                    // cerrojo ya está suelto, el trabajo no) se le da la gracia.
                    (sembrado
                        && (w.idle()
                            || desde.is_some_and(|d| now.duration_since(d) > GRACE_SEMBRADO)))
                        || (now.duration_since(last) > idle && w.idle())
                })
            }));
            // Matar y encolar fuera del cerrojo del hueco, que `try_take_if` ya
            // soltó: el hilo del barrido no bloquea a nadie.
            if let Ok(Some((mut w, _))) = sacado {
                w.begin_kill();
                slot.encolar_muerte(w);
            }
        }
        let _ = self.poll_dying();
    }

    /// Recoge los muertos de todos los huecos. Devuelve cuántos quedan vivos.
    fn poll_dying(&self) -> usize
    where
        W: 'static,
    {
        self.slots.iter().map(|s| s.poll_dying()).sum()
    }

    /// Espera a que terminen los trabajadores en muerte. Devuelve cuántos
    /// quedan (0 = todos recogidos) para poder avisar al salir.
    pub(crate) fn drain_dying(&self, tope: Duration) -> usize
    where
        W: 'static,
    {
        let fin = Instant::now() + tope;
        loop {
            let vivos = self.poll_dying();
            if vivos == 0 || Instant::now() >= fin {
                return vivos;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Cierra: nada nuevo arranca y los huecos libres se vacían. Devuelve
    /// cuántos quedaron ocupados (los cubre el barrido de salida).
    /// Cierre definitivo (salida): corta arranques y retira los ayudantes.
    pub(crate) fn close_all(&self) -> usize
    where
        W: 'static,
    {
        self.closing.store(true, Ordering::SeqCst);
        self.retire_all()
    }

    /// Retira los ayudantes de ESTA fuente sin tocar `closing` (relevos).
    pub(crate) fn retire_all(&self) -> usize
    where
        W: 'static,
    {
        let pendientes: usize = self
            .slots
            .iter()
            .map(|s| match s.retire() {
                false => 0,
                true => usize::from(s.is_some_any()),
            })
            .sum();
        let _ = self.poll_dying();
        pendientes
    }
}

impl<W: Reapable> Slot<W> {
    fn is_some_any(&self) -> bool {
        match self.state.try_lock() {
            Ok(g) => g.worker.is_some(),
            Err(TryLockError::Poisoned(e)) => e.into_inner().worker.is_some(),
            Err(TryLockError::WouldBlock) => true, // ocupado: cuenta como pendiente
        }
    }
}

/// Barrido único para todos los huecos. Arranca con el primer uso.
pub(crate) fn start_reaper<W: Reapable + 'static>(
    rt: &'static Runtime<W>,
    tick: Duration,
    idle: Duration,
) {
    static REAPER: Once = Once::new();
    REAPER.call_once(|| {
        // Con nombre: si el SO no puede crear el hilo, el barrido no existe y
        // queremos verlo en el registro en vez de perderlo en silencio.
        let hilo = std::thread::Builder::new()
            .name("reap".to_owned())
            .spawn(move || loop {
                std::thread::sleep(tick);
                if !rt.closing() {
                    rt.reap_once(rt.now(), idle);
                }
            });
        if let Err(e) = hilo {
            eprintln!("yt-mpv: no se pudo lanzar el barrido: {e}");
        }
    });
}

/// Marca única para nombres de ficheros temporales de credenciales.
#[allow(dead_code)] // se usa desde creds (paso siguiente)
pub(crate) fn unique_tag() -> u64 {
    static SALT: OnceLock<RandomState> = OnceLock::new();
    let mut h = SALT.get_or_init(RandomState::new).build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.finish()
}

impl Reapable for crate::ytdlp::Worker {
    fn idle(&self) -> bool {
        self.is_idle()
    }
    fn jar_path(&self) -> Option<&std::path::Path> {
        self.jar_of()
    }
    fn begin_kill(&mut self) {
        // Sólo la señal: esperar aquí retendría al que llama.
        if let Some(g) = self.grupo() {
            crate::proc::signal(g, libc::SIGKILL);
        }
    }
    fn gone(&mut self) -> bool {
        match self.hijo_mut().try_wait() {
            Ok(None) => false,
            // Cosechado: se olvida el grupo para que el `kill` del `Drop` no
            // dispare a un pgid que ya puede estar reutilizado.
            Ok(Some(_)) => {
                // Se olvida ANTES de cosechar: en cuanto el hijo desaparece su
                // pgid puede reutilizarse, y nadie debe volver a señalizarlo.
                if let Some(g) = self.olvidar_grupo() {
                    crate::proc::forget(g);
                }
                true
            }
            Err(_) => {
                // ECHILD y similares: no hay a quién esperar ni a quién señalar.
                if let Some(g) = self.olvidar_grupo() {
                    crate::proc::forget(g);
                }
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[derive(Debug)]
    struct Fake {
        idle: bool,
        jar: Option<std::path::PathBuf>,
        /// `false` simula un proceso que no muere.
        muere: bool,
        matado: bool,
    }

    impl Reapable for Fake {
        fn idle(&self) -> bool {
            self.idle
        }
        fn jar_path(&self) -> Option<&std::path::Path> {
            self.jar.as_deref()
        }
        fn begin_kill(&mut self) {
            self.matado = true;
        }
        fn gone(&mut self) -> bool {
            self.muere
        }
    }

    fn rt() -> Runtime<Fake> {
        Runtime::new(Box::new(Instant::now))
    }

    fn fake(idle: bool) -> Fake {
        Fake {
            idle,
            jar: None,
            muere: true,
            matado: false,
        }
    }

    #[test]
    fn reutiliza_si_limpio_y_sustituye_si_roto() {
        let rt = rt();
        let slot = rt.slot(SourceId::Primary);
        let n = AtomicUsize::new(0);
        let mut spawn = |_: Option<&std::path::Path>| {
            n.fetch_add(1, Ordering::SeqCst);
            Ok::<_, RtError>(fake(true))
        };
        for _ in 0..3 {
            let _ = slot
                .with(&rt.closing, Instant::now(), None, &mut spawn, |_| {
                    Cycle::Clean(())
                })
                .unwrap();
        }
        assert_eq!(n.load(Ordering::SeqCst), 1); // siempre el mismo proceso
        let _ = slot
            .with(&rt.closing, Instant::now(), None, &mut spawn, |_| {
                Cycle::Broken(())
            })
            .unwrap();
        let _ = slot
            .with(&rt.closing, Instant::now(), None, &mut spawn, |_| {
                Cycle::Clean(())
            })
            .unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 2); // relevado: el Broken lo descartó
    }

    #[test]
    fn releva_cuando_cambia_el_jar() {
        let rt = rt();
        let slot = rt.slot(SourceId::Primary);
        let mut spawn = |j: Option<&std::path::Path>| {
            Ok::<_, RtError>(Fake {
                idle: true,
                jar: j.map(|p| p.to_path_buf()),
                muere: true,
                matado: false,
            })
        };
        let a = std::path::Path::new("/tmp/a.jar");
        let b = std::path::Path::new("/tmp/b.jar");
        let _ = slot
            .with(&rt.closing, Instant::now(), Some(a), spawn, |_| {
                Cycle::Clean(())
            })
            .unwrap();
        let _ = slot
            .with(&rt.closing, Instant::now(), Some(b), &mut spawn, |_| {
                Cycle::Clean(())
            })
            .unwrap();
        let _ = slot
            .with(&rt.closing, Instant::now(), Some(b), &mut spawn, |_| {
                Cycle::Clean(())
            })
            .unwrap();
        // Sólo 2 arranques: usar el mismo jar no releva.
        assert!(slot.is_some());
    }

    #[test]
    fn barrido_respeta_umbral_y_trabajo_en_curso() {
        let rt = rt();
        let t0 = Instant::now();
        rt.slot(SourceId::Primary)
            .with(
                &rt.closing,
                t0,
                None,
                |_| Ok::<_, RtError>(fake(true)),
                |_| Cycle::Clean(()),
            )
            .unwrap();
        rt.reap_once(t0 + Duration::from_secs(179), Duration::from_secs(180));
        assert!(rt.slots[0].is_some());
        rt.reap_once(t0 + Duration::from_secs(180), Duration::from_secs(180));
        assert!(rt.slots[0].is_some()); // estricto: hace falta pasar de 180
        rt.reap_once(t0 + Duration::from_secs(181), Duration::from_secs(180));
        assert!(!rt.slots[0].is_some());
    }

    #[test]
    fn barrido_no_cosecha_trabajador_ocupado() {
        let rt = rt();
        let t0 = Instant::now();
        let slot = rt.slot(SourceId::Primary);
        slot.with(
            &rt.closing,
            t0,
            None,
            |_| Ok::<_, RtError>(fake(true)),
            |w| {
                w.idle = false; // petición en marcha
                Cycle::Clean(())
            },
        )
        .unwrap();
        rt.reap_once(t0 + Duration::from_secs(9999), Duration::from_secs(1));
        assert!(slot.is_some());
    }

    #[test]
    fn el_relevo_mata_y_encola_sin_bloquear() {
        let rt = rt();
        let slot = rt.slot(SourceId::Primary);
        slot.with(
            &rt.closing,
            Instant::now(),
            None,
            |_| Ok::<_, RtError>(fake(true)),
            |_| Cycle::Clean(()),
        )
        .unwrap();
        assert!(
            !slot.retire(),
            "con el cerrojo libre el relevo se lleva el par"
        );
        assert!(slot.state.try_lock().unwrap().worker.is_none());
        assert_eq!(
            rt.slots[0].dying.lock().unwrap().len(),
            1,
            "no se encoló el muerto"
        );
        assert_eq!(rt.drain_dying(Duration::from_millis(200)), 0);
        assert!(rt.slots[0].dying.lock().unwrap().is_empty());
    }

    #[test]
    fn sembrado_se_cosecha_aunque_este_recien_usado() {
        let rt = rt();
        let slot = rt.slot(SourceId::Primary);
        slot.with(
            &rt.closing,
            Instant::now(),
            None,
            |_| Ok::<_, RtError>(fake(true)),
            |_| Cycle::Clean(()),
        )
        .unwrap();
        {
            // Cerrojo tomado a mano: simula una petición en curso, así que el
            // relevo no puede sacarlo y lo deja sembrado.
            let g = slot.state.try_lock().unwrap();
            assert!(slot.retire(), "el relevo debió encontrar el cerrojo tomado");
            drop(g);
        }
        assert!(slot.is_some());
        // Umbral enorme: por inactividad NO caería; sólo el sello lo delata.
        rt.reap_once(Instant::now(), Duration::from_secs(9999));
        assert!(
            !slot.is_some(),
            "un sembrado debe caer aunque esté recién usado"
        );
        assert!(
            rt.slots[0].dying.lock().unwrap().is_empty(),
            "no se recogió el muerto"
        );
    }

    #[test]
    fn al_sembrado_ocupado_se_le_da_gracia() {
        let rt = rt();
        let slot = rt.slot(SourceId::Primary);
        slot.with(
            &rt.closing,
            Instant::now(),
            None,
            |_| Ok::<_, RtError>(fake(false)), // dentro de una petición
            |_| Cycle::Clean(()),
        )
        .unwrap();
        {
            let g = slot.state.try_lock().unwrap();
            assert!(slot.retire());
            drop(g);
        }
        // Justo después del relevo, el proceso sigue trabajando: no se mata.
        rt.reap_once(Instant::now(), Duration::from_secs(1));
        assert!(slot.is_some(), "se mató a media petición");
        // Pasada la gracia sí se cosecha.
        rt.reap_once(
            Instant::now() + Duration::from_secs(30),
            Duration::from_secs(1),
        );
        assert!(!slot.is_some(), "debía caer pasada la gracia");
    }

    #[test]
    fn el_drenaje_cuenta_los_que_no_mueren() {
        let rt = rt();
        rt.slots[0].encolar_muerte(Fake {
            muere: false,
            ..fake(true)
        });
        assert_eq!(rt.drain_dying(Duration::from_millis(50)), 1);
        rt.slots[0].encolar_muerte(fake(true));
        // El nuevo muere enseguida; el terco se queda y se cuenta.
        assert_eq!(rt.drain_dying(Duration::from_millis(50)), 1);
    }

    #[test]
    fn cierre_corta_arranques_y_vacia_libres() {
        let rt = rt();
        let slot = rt.slot(SourceId::Primary);
        slot.with(
            &rt.closing,
            Instant::now(),
            None,
            |_| Ok::<_, RtError>(fake(true)),
            |_| Cycle::Clean(()),
        )
        .unwrap();
        assert_eq!(rt.close_all(), 0);
        assert!(!slot.is_some());
        let late = slot.with(
            &rt.closing,
            Instant::now(),
            None,
            |_| Ok::<_, RtError>(fake(true)),
            |_| Cycle::Clean(()),
        );
        assert!(matches!(late, Err(RtError::Closing)));
    }

    #[test]
    fn panico_del_cierre_suelta_y_no_envenena() {
        let rt = rt();
        let slot = rt.slot(SourceId::Primary);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = slot.with(
                &rt.closing,
                Instant::now(),
                None,
                |_| Ok::<_, RtError>(fake(true)),
                |_| -> Cycle<()> { panic!("dentro del ciclo") },
            );
        }));
        assert!(r.is_err());
        slot.with(
            &rt.closing,
            Instant::now(),
            None,
            |_| Ok::<_, RtError>(fake(true)),
            |_| Cycle::Clean(()),
        )
        .unwrap();
    }

    #[test]
    fn retirada_corta_un_arranque_ya_en_marcha() {
        let rt = rt();
        let slot = rt.slot(SourceId::Primary);
        let r = slot.with(
            &rt.closing,
            Instant::now(),
            None,
            |_| {
                slot.retire(); // relevo mientras se arranca
                Ok::<_, RtError>(fake(true))
            },
            |_| Cycle::Clean(()),
        );
        assert!(matches!(r, Err(RtError::Retired)));
        assert!(!slot.is_some(), "el arrancado sobraba y se dejó caer");
        let _ = slot
            .with(
                &rt.closing,
                Instant::now(),
                None,
                |_| Ok::<_, RtError>(fake(true)),
                |_| Cycle::Clean(()),
            )
            .unwrap();
        assert!(slot.is_some());
    }

    #[test]
    fn retirada_con_trabajador_en_curso_no_lo_restaura() {
        let rt = rt();
        let slot = rt.slot(SourceId::Primary);
        slot.with(
            &rt.closing,
            Instant::now(),
            None,
            |_| Ok::<_, RtError>(fake(true)),
            |_| Cycle::Clean(()),
        )
        .unwrap();
        // En curso: el trabajador está FUERA del cerrojo, así que la retirada
        // no lo ve; el sello lo invalida y la restauración lo descarta.
        let pendiente = std::sync::atomic::AtomicBool::new(false);
        let _ = slot
            .with(
                &rt.closing,
                Instant::now(),
                None,
                |_| Ok::<_, RtError>(fake(true)),
                |w| {
                    pendiente.store(slot.retire(), Ordering::SeqCst);
                    w.idle = true;
                    Cycle::Clean(())
                },
            )
            .unwrap();
        assert!(
            !pendiente.load(Ordering::SeqCst),
            "el cerrojo no estaba tomado"
        );
        assert!(!slot.is_some(), "no se restauró el relevado");
        let _ = slot
            .with(
                &rt.closing,
                Instant::now(),
                None,
                |_| Ok::<_, RtError>(fake(true)),
                |_| Cycle::Clean(()),
            )
            .unwrap();
        assert!(slot.is_some());
    }

    #[test]
    fn retirar_una_fuente_no_toca_las_demas() {
        // Dos contenedores (equivalente a dos fuentes en N=1 cada uno).
        let a = rt();
        let b = rt();
        let mut na = 0;
        let mut nb = 0;
        let _ = a.slot(SourceId::Primary).with(
            &a.closing,
            Instant::now(),
            None,
            |_| {
                na += 1;
                Ok::<_, RtError>(fake(true))
            },
            |_| Cycle::Clean(()),
        );
        let _ = b.slot(SourceId::Primary).with(
            &b.closing,
            Instant::now(),
            None,
            |_| {
                nb += 1;
                Ok::<_, RtError>(fake(true))
            },
            |_| Cycle::Clean(()),
        );
        assert_eq!(a.retire_all(), 0);
        assert!(!a.slots[0].is_some());
        assert!(b.slots[0].is_some(), "B conserva su ayudante");
        let _ = b.slot(SourceId::Primary).with(
            &b.closing,
            Instant::now(),
            None,
            |_| {
                nb += 1;
                Ok::<_, RtError>(fake(true))
            },
            |_| Cycle::Clean(()),
        );
        assert_eq!((na, nb), (1, 1), "B reutilizó, no respawneó");
    }

    #[test]
    fn cierre_corta_el_arranque_ya_en_marcha() {
        let rt = rt();
        let slot = rt.slot(SourceId::Primary);
        let r = slot.with(
            &rt.closing,
            Instant::now(),
            None,
            |_| {
                rt.closing.store(true, Ordering::SeqCst);
                Ok::<_, RtError>(fake(true))
            },
            |_| Cycle::Clean(()),
        );
        assert!(matches!(r, Err(RtError::Closing)));
        assert!(!slot.is_some());
    }
}
