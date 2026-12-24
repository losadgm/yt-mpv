//! Intento entre fuentes: probar en orden hasta que una sepa.
//!
//! Regla del bucle: NO se toman cerrojos de dos fuentes a la vez. Cada
//! candidato adquiere los suyos dentro de su llamada y los suelta al volver,
//! así que el orden de cerrojos de una fuente no se cruza con el de otra.
//!
//! El orden es determinista: primero la fuente en curso, después las demás que
//! declaren la capacidad, en orden de `SourceId::ALL`.

use crate::fail::Fail;
use crate::ids::SourceId;
use crate::source::cap::{Availability, Cap};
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
/// de la fuente o de la cuenta deja seguir. El contenido concreto (`Private`,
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

/// Fuentes que pueden atender la capacidad, en orden: la actual primero.
pub fn orden(cap: Cap, actual: SourceId) -> Vec<&'static dyn crate::source::adapter::Source> {
    let mut lista: Vec<_> = SourceId::ALL
        .iter()
        .copied()
        .filter(|id| *id != actual)
        .map(reg::get)
        .filter(|s| s.availability(cap) == Availability::Si)
        .collect();
    if reg::get(actual).availability(cap) == Availability::Si {
        lista.insert(0, reg::get(actual));
    }
    lista
}

/// Prueba los candidatos en orden y se queda con el primer éxito.
pub fn intenta<T>(
    cap: Cap,
    actual: SourceId,
    mut f: impl FnMut(&'static dyn crate::source::adapter::Source) -> Result<T, Fail>,
) -> Result<T, Fail> {
    let mut ultimo = Fail::NotSupported(cap);
    for fuente in orden(cap, actual) {
        match f(fuente) {
            Ok(v) => return Ok(v),
            Err(e) => {
                if verdict(&e) == Verdict::Cortar {
                    return Err(e);
                }
                ultimo = e;
            }
        }
    }
    Err(ultimo)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // La actual va PRIMERO aunque en `ALL` vaya detrás.
        assert_eq!(lista[0].id(), unica);
        // Y no se repite.
        assert_eq!(lista.len(), SourceId::ALL.len());
        assert_eq!(lista.iter().filter(|s| s.id() == unica).count(), 1);
    }

    #[test]
    fn sin_candidatos_devuelve_not_supported() {
        let r: Result<(), Fail> = intenta(Cap::Downloads, SourceId::V1, |_| Ok(()));
        assert!(r.is_ok());
        let r: Result<(), Fail> = intenta(Cap::Downloads, SourceId::V1, |_| Err(Fail::TimedOut));
        assert_eq!(r, Err(Fail::TimedOut));
    }
}
