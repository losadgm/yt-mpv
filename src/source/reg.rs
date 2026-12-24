//! Registro de adaptadores: `SourceId` -> adaptador.
//!
//! Una entrada y una sola por fuente de `SourceId::ALL`. El tamaño del array sale
//! de `ALL`, así que olvidar una fuente es un error de compilación, y el orden
//! está comprobado por test. Sin E/S: los adaptadores son constantes.

use crate::ids::SourceId;
use crate::source::adapter::Source;
use crate::source::v1::V1;

/// Un adaptador por fuente, en el orden de `SourceId::ALL`. La de prueba sólo
/// va en depuración: en release no ocupa sitio ni aparece en la interfaz.
#[cfg(debug_assertions)]
static ADAPTADORES: [&dyn Source; SourceId::ALL.len()] = [&V1, &crate::source::fixture::Fixture];
#[cfg(not(debug_assertions))]
static ADAPTADORES: [&dyn Source; SourceId::ALL.len()] = [&V1];

/// Adaptador de esa fuente.
pub fn get(id: SourceId) -> &'static dyn Source {
    ADAPTADORES[pos(id)]
}

/// Posición de la fuente en `ALL` (y en el registro).
fn pos(id: SourceId) -> usize {
    SourceId::ALL
        .iter()
        .position(|s| *s == id)
        .expect("fuente de ALL sin adaptador")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_registro_cubre_all_en_orden_y_sin_repetir() {
        assert_eq!(ADAPTADORES.len(), SourceId::ALL.len());
        for (i, id) in SourceId::ALL.iter().enumerate() {
            assert_eq!(ADAPTADORES[i].id(), *id, "adaptador fuera de sitio");
            assert_eq!(get(*id).id(), *id);
        }
        for (i, a) in ADAPTADORES.iter().enumerate() {
            for b in &ADAPTADORES[i + 1..] {
                assert_ne!(a.id(), b.id(), "adaptador repetido");
            }
        }
    }

    #[test]
    fn los_nombres_no_se_repiten() {
        // Dos fuentes con el mismo nombre son indistinguibles en la interfaz.
        for (i, a) in ADAPTADORES.iter().enumerate() {
            for b in &ADAPTADORES[i + 1..] {
                assert_ne!(a.name(), b.name());
            }
        }
    }
}
