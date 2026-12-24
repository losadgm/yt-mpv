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
