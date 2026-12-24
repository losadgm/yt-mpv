//! Registro de adaptadores: `SourceId` -> adaptador.
//!
//! Una entrada y una sola por fuente de `SourceId::ALL`. El tamaño del array sale
//! de `ALL`, así que olvidar una fuente es un error de compilación, y el orden
//! está comprobado por test. Sin E/S: los adaptadores son constantes.

use crate::ids::SourceId;
use crate::source::adapter::Source;
use crate::source::v1::V1;

/// Adaptador de esa fuente.
///
/// `match` SIN comodín: una variante nueva de `SourceId` no compila hasta que
/// aquí se le da adaptador. `SourceId::ALL` da el orden; esto da la búsqueda.
pub fn get(id: SourceId) -> &'static dyn Source {
    match id {
        SourceId::V1 => &V1,
        #[cfg(debug_assertions)]
        SourceId::Fixture => &crate::source::fixture::Fixture,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cada_fuente_de_all_tiene_su_adaptador() {
        for id in SourceId::ALL {
            assert_eq!(get(*id).id(), *id, "adaptador cruzado");
            assert!(!get(*id).name().is_empty());
            assert_eq!(SourceId::from_key(id.key()), Some(*id));
        }
    }

    #[test]
    fn all_no_repite_fuentes_ni_nombres() {
        for (i, id) in SourceId::ALL.iter().enumerate() {
            for otra in &SourceId::ALL[i + 1..] {
                assert_ne!(id, otra, "fuente repetida");
                // Dos fuentes con el mismo nombre son indistinguibles en la
                // interfaz.
                assert_ne!(get(*id).name(), get(*otra).name());
            }
        }
    }
}
