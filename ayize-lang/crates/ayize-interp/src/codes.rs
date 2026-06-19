//! Códigos de erro de runtime — definidos no crate base [`ayize_stdlib::codes`] para
//! que **tanto o interpretador como a stdlib** os emitam de forma tipada na origem
//! (`err(Code::E0533, …)`). Re-exportado aqui para manter `crate::codes::Code` em todo
//! o interpretador.

pub use ayize_stdlib::codes::{err, Code};
