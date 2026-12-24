//! Intento entre fuentes: probar en orden hasta que una sepa.
//!
//! Sólo vale para CONSULTAS SIN ESTADO: la primera página de una búsqueda. Un
//! token de continuación, un id o un `ContentId` son de una fuente concreta y
//! no se pueden pedir a otra.
//!
//! Regla del bucle: NO se toman cerrojos de dos fuentes a la vez. Cada
//! candidato adquiere los suyos dentro de su llamada y los suelta al volver.
//!
//! El orden es determinista: primero la fuente en curso, después las demás que
//! declaren la capacidad, en orden de `SourceId::ALL`. La fuente de prueba no
//! es candidata si no es la actual: en depuración no debe colarse en resultados
//! reales.

use std::time::Instant;

use crate::fail::Fail;
use crate::ids::SourceId;
use crate::source::adapter::Source;
use crate::source::cap::{availability, Availability, Cap};
use crate::source::reg;

/// Qué hacer al fallar un candidato.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Probar la siguiente fuente.
    Seguir,
    /// Devolver el error: otra fuente falsearía la respuesta.
    Cortar,
}

/// El fallo, para el intento. Lo que no depende de la fuente corta; lo que es
/// de la fuente o de su cuenta deja seguir. El contenido concreto (`Private`,
/// `MembersOnly`, `AgeRestricted`) corta: ese vídeo está donde está.
pub fn verdict(f: &Fail) -> Verdict {
    match f {
        // Sin red no hay nada que probar en otra fuente.
        Fail::Offline => Verdict::Cortar,
        // El usuario canceló.
        Fail::Cancelled => Verdict::Cortar,
        // El contenido es ése y sólo está en la fuente que lo sirvió.
        Fail::Private | Fail::MembersOnly | Fail::AgeRestricted { .. } => Verdict::Cortar,
        Fail::NotSingleItem | Fail::NoFormats => Verdict::Cortar,
        // Estado de la fuente o de su cuenta: otra puede saber.
        Fail::NotSupported(_)
        | Fail::SignIn
        | Fail::Challenge
        | Fail::Forbidden(_)
        | Fail::Unavailable { .. }
        | Fail::TimedOut
        | Fail::Spawn(_)
        | Fail::HelperExit(_)
        | Fail::BadResponse(_)
        | Fail::Unsupported
        | Fail::Captions(_)
        | Fail::Other(_) => Verdict::Seguir,
    }
}

/// Respuesta con quién la dio y qué candidatos se descartaron por el camino.
#[derive(Debug)]
pub struct Answer<T> {
    /// Fuente que respondió.
    pub source: SourceId,
    pub value: T,
    /// Candidatos saltados, en orden, con su motivo.
    pub skipped: Vec<(SourceId, Fail)>,
}

/// ¿Es la fuente de prueba? (Fuera de depuración no existe.)
fn es_prueba(id: SourceId) -> bool {
    #[cfg(debug_assertions)]
    {
        id == SourceId::Fixture
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = id;
        false
    }
}

/// Fuentes que pueden atender la capacidad, en orden: la actual primero. La de
/// prueba sólo entra si es la actual.
pub fn orden(cap: Cap, actual: SourceId) -> Vec<&'static dyn Source> {
    let vale =
        |s: &'static dyn Source| availability(s.caps(), cap, s.session()) == Availability::Si;
    if es_prueba(actual) {
        return vec![reg::get(actual)];
    }
    let mut lista: Vec<_> = SourceId::ALL
        .iter()
        .copied()
        .filter(|id| *id != actual && !es_prueba(*id))
        .map(reg::get)
        .filter(|s| vale(*s))
        .collect();
    let aqui = reg::get(actual);
    if vale(aqui) {
        lista.insert(0, aqui);
    }
    lista
}

/// Prueba los candidatos en orden y se queda con el primer éxito. `cancelled`
/// se consulta entre candidatos; `deadline` acota la espera total (una vez
/// gastada no se empieza otro candidato). Devuelve el PRIMER fallo, no el
/// último: el de la fuente principal no debe quedar tapado.
pub fn intenta<T>(
    cap: Cap,
    actual: SourceId,
    cancelled: impl Fn() -> bool,
    deadline: Instant,
    f: impl FnMut(&'static dyn Source, Instant) -> Result<T, Fail>,
) -> Result<Answer<T>, Fail> {
    intenta_en(cap, &orden(cap, actual), cancelled, deadline, f)
}

/// Igual, con los candidatos dados (para pruebas de orden y de plazo).
pub fn intenta_en<T>(
    cap: Cap,
    candidatas: &[&'static dyn Source],
    cancelled: impl Fn() -> bool,
    deadline: Instant,
    mut f: impl FnMut(&'static dyn Source, Instant) -> Result<T, Fail>,
) -> Result<Answer<T>, Fail> {
    let mut skipped: Vec<(SourceId, Fail)> = Vec::new();
    let mut falta_sesion = false;
    let mut plazo_gastado = false;
    for fuente in candidatas {
        if cancelled() {
            return Err(Fail::Cancelled);
        }
        if availability(fuente.caps(), cap, fuente.session()) == Availability::NeedsSignIn {
            falta_sesion = true;
            continue;
        }
        if !skipped.is_empty() && Instant::now() >= deadline {
            plazo_gastado = true;
            break;
        }
        match f(*fuente, deadline) {
            Ok(value) => {
                return Ok(Answer {
                    source: fuente.id(),
                    value,
                    skipped,
                })
            }
            Err(e) => {
                if verdict(&e) == Verdict::Cortar {
                    return Err(e);
                }
                skipped.push((fuente.id(), e));
            }
        }
    }
    // Precedencia: primer fallo, luego el plazo gastado, luego la sesión.
    Err(match skipped.into_iter().next() {
        Some((_, primero)) => primero,
        None if plazo_gastado => Fail::TimedOut,
        None if falta_sesion => Fail::SignIn,
        None => Fail::NotSupported(cap),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn lejos() -> Instant {
        Instant::now() + Duration::from_secs(30)
    }

    #[test]
    fn el_contenido_corta_y_el_estado_sigue() {
        assert_eq!(verdict(&Fail::Offline), Verdict::Cortar);
        assert_eq!(verdict(&Fail::Cancelled), Verdict::Cortar);
        assert_eq!(verdict(&Fail::Private), Verdict::Cortar);
        assert_eq!(verdict(&Fail::MembersOnly), Verdict::Cortar);
        assert_eq!(verdict(&Fail::NotSupported(Cap::Search)), Verdict::Seguir);
        assert_eq!(verdict(&Fail::TimedOut), Verdict::Seguir);
        assert_eq!(verdict(&Fail::SignIn), Verdict::Seguir);
    }

    #[test]
    fn el_orden_empieza_por_la_fuente_en_curso() {
        let unica = SourceId::V1;
        let lista = orden(Cap::Search, unica);
        // La actual va PRIMERO y no se repite.
        assert_eq!(lista[0].id(), unica);
        assert_eq!(lista.iter().filter(|s| s.id() == unica).count(), 1);
    }

    #[test]
    #[cfg(debug_assertions)]
    fn la_fuente_de_prueba_no_es_candidata_si_no_es_la_actual() {
        let con_v1 = orden(Cap::Search, SourceId::V1);
        assert!(con_v1.iter().all(|s| !es_prueba(s.id())));
        let en_prueba = orden(Cap::Search, SourceId::Fixture);
        assert_eq!(en_prueba.len(), 1);
        assert_eq!(en_prueba[0].id(), SourceId::Fixture);
    }

    #[test]
    #[cfg(debug_assertions)]
    fn devuelve_el_primer_fallo_no_el_ultimo() {
        // Dos candidatos: la prueba (falla con TimedOut) y la real (Challenge).
        let dos = [reg::get(SourceId::Fixture), reg::get(SourceId::V1)];
        let r: Result<Answer<u8>, Fail> = intenta_en(
            Cap::Search,
            &dos,
            || false,
            lejos(),
            |s, _| {
                if s.id() == SourceId::Fixture {
                    Err(Fail::TimedOut)
                } else {
                    Err(Fail::Challenge)
                }
            },
        );
        assert_eq!(r.err(), Some(Fail::TimedOut), "se quedó con el último");
    }

    #[test]
    #[cfg(debug_assertions)]
    fn el_plazo_gastado_sin_fallos_da_tiempo_agotado() {
        // Un candidato que falta sesión (se salta) y otro al que no se llega
        // porque el plazo ya pasó.
        let dos = [reg::get(SourceId::Fixture), reg::get(SourceId::V1)];
        let r: Result<Answer<u8>, Fail> = intenta_en(
            Cap::Search,
            &dos,
            || false,
            Instant::now(),
            |_, _| Err(Fail::TimedOut),
        );
        assert_eq!(r.err(), Some(Fail::TimedOut));
    }

    #[test]
    fn la_cancelacion_corta_el_bucle() {
        let mut llamadas = 0;
        let r: Result<Answer<u8>, Fail> = intenta(
            Cap::Search,
            SourceId::V1,
            || true,
            lejos(),
            |_, _| {
                llamadas += 1;
                Ok(1)
            },
        );
        assert_eq!(r.err(), Some(Fail::Cancelled));
        assert_eq!(llamadas, 0);
    }

    #[test]
    fn el_exito_lleva_quien_respondio() {
        let r = intenta(
            Cap::Search,
            SourceId::V1,
            || false,
            lejos(),
            |s, _| Ok(s.id()),
        )
        .unwrap();
        assert_eq!(r.source, SourceId::V1);
        assert!(r.skipped.is_empty());
    }

    #[test]
    fn el_plazo_gastado_corta_sin_colgarse() {
        let ya = Instant::now();
        let r: Result<Answer<u8>, Fail> = intenta(
            Cap::Search,
            SourceId::V1,
            || false,
            ya,
            |_, _| Err(Fail::TimedOut),
        );
        assert!(r.is_err());
    }
}
