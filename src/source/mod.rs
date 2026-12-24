//! Fuentes de contenido y lo que cada una sabe hacer.
//!
//! Este módulo es la costura única entre la interfaz y las fuentes: aquí viven
//! la capacidad ([`cap`]), el error de frontera y, en pasos siguientes, el
//! trait de adaptador con su registro.

#[allow(dead_code)] // la interfaz empieza a usarlos en S6-5
pub mod adapter;
pub mod attempt;
pub mod cap;
#[cfg(debug_assertions)]
pub mod fixture;
#[allow(dead_code)]
pub mod reg;
#[allow(dead_code)]
pub mod v1;

/// Adaptador para resolver un id guardado: el suyo, o `None` si es de una
/// fuente que esta compilación no tiene (un dato escrito por otra build).
pub fn fuente_de(id: &crate::ids::ContentId) -> Option<&'static dyn adapter::Source> {
    (!id.inerte()).then(|| reg::get(id.source))
}
