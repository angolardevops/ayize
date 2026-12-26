//! Alvos sem FFI (Windows, Linux musl e outras arquitecturas): a mesma API, que recusa com um erro. A
//! forma de chamada de `unix.rs` não serve aqui; em Windows, por exemplo, um argumento ocupa a posição
//! nos dois conjuntos de registos.

use crate::policy::Target;
use crate::{Error, Ty, MAX_ARGS};
use std::ffi::CStr;

pub enum Raw {
    Word(u64),
    Float(f64),
    Str(Option<Vec<u8>>),
}

pub fn open(name: &str, _target: &Target) -> Result<usize, Error> {
    let why = ayize_target::host_supports(ayize_target::Feature::Ffi)
        .err()
        .unwrap_or_else(|| "FFI is not supported on this platform".into());
    Err(Error::Load(format!("cannot open `{name}`: {why}")))
}

pub fn symbol(_handle: usize, _name: &CStr) -> Option<usize> {
    None
}

pub fn call(_addr: usize, _i: &[u64; MAX_ARGS], _f: &[f64; MAX_ARGS], _ret: Ty) -> Raw {
    // Inalcançável: sem `open` não há `Func`.
    Raw::Word(0)
}
