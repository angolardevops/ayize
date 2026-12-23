//! `dlopen` e a chamada, em macOS e Linux (x86-64 e arm64). Todo o `unsafe` do FFI está aqui.
//!
//! **Porque basta uma forma de chamada.** Nestas duas convenções (System V AMD64 e AAPCS64), os
//! argumentos inteiros e ponteiros ocupam os registos gerais pela sua ordem, e os decimais ocupam os
//! registos vectoriais pela deles; uma sequência não depende da outra. Uma função
//! `f(int, double, char*)` lê o 1.º e o 2.º registo geral e o 1.º vectorial. Por isso chama-se
//! qualquer combinação enchendo 6 registos de cada: os que a função não declarou são ignorados, e com
//! o limite de 6 nada vai para a pilha. Só o retorno precisa de formas diferentes (3).
//!
//! Não serve para funções variádicas (`printf`): em arm64 da Apple os argumentos variáveis vão na
//! pilha, e em x86-64 o registo `al` tem de levar a contagem dos vectoriais.

use crate::policy::Target;
use crate::{Error, Ty, MAX_ARGS};
use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
#[cfg(not(target_os = "macos"))]
use std::path::PathBuf;

pub enum Raw {
    Word(u64),
    Float(f64),
    Str(Option<Vec<u8>>),
}

pub fn open(name: &str, target: &Target) -> Result<usize, Error> {
    match target {
        Target::File(p) => dlopen(p).map_err(|e| Error::Load(format!("cannot open `{name}`: {e}"))),
        Target::System => open_system(name),
    }
}

/// As pastas do sistema, por ordem. Uma lista nossa, e um caminho absoluto no `dlopen`, em vez de lhe
/// passar o nome: assim o `LD_LIBRARY_PATH` e a pasta actual não escolhem a biblioteca autorizada.
#[cfg(target_os = "macos")]
const SYSTEM_DIRS: &[&str] = &["/usr/lib", "/usr/local/lib"];
#[cfg(all(not(target_os = "macos"), target_arch = "x86_64"))]
const SYSTEM_DIRS: &[&str] = &[
    "/lib/x86_64-linux-gnu",
    "/usr/lib/x86_64-linux-gnu",
    "/lib64",
    "/usr/lib64",
    "/lib",
    "/usr/lib",
    "/usr/local/lib/x86_64-linux-gnu",
    "/usr/local/lib64",
    "/usr/local/lib",
];
#[cfg(all(not(target_os = "macos"), target_arch = "aarch64"))]
const SYSTEM_DIRS: &[&str] = &[
    "/lib/aarch64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
    "/lib64",
    "/usr/lib64",
    "/lib",
    "/usr/lib",
    "/usr/local/lib/aarch64-linux-gnu",
    "/usr/local/lib64",
    "/usr/local/lib",
];

fn not_found(name: &str) -> Error {
    Error::Load(format!(
        "system library `{name}` not found (searched {})\n  hint: for a library elsewhere, use its path, with a `/`",
        SYSTEM_DIRS.join(", ")
    ))
}

#[cfg(target_os = "macos")]
fn open_system(name: &str) -> Result<usize, Error> {
    let file = if name.ends_with(".dylib") { name.to_string() } else { format!("lib{name}.dylib") };
    for dir in SYSTEM_DIRS {
        let p = Path::new(dir).join(&file);
        match dlopen(&p) {
            Ok(h) => return Ok(h),
            // As bibliotecas do sistema vivem na cache do dyld e não existem como ficheiro: só um
            // ficheiro que EXISTE e não abre é um erro a mostrar.
            Err(e) if p.exists() => return Err(Error::Load(format!("cannot open `{name}`: {e}"))),
            Err(_) => {}
        }
    }
    Err(not_found(name))
}

#[cfg(not(target_os = "macos"))]
fn open_system(name: &str) -> Result<usize, Error> {
    for dir in SYSTEM_DIRS {
        let found = candidates(Path::new(dir), name);
        match found.as_slice() {
            [] => {}
            [p] => return dlopen(p).map_err(|e| Error::Load(format!("cannot open `{name}`: {e}"))),
            many => {
                // Escolher por nós daria um programa que muda de biblioteca ao actualizar o sistema.
                let names: Vec<String> = many
                    .iter()
                    .filter_map(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
                    .collect();
                return Err(Error::Load(format!(
                    "`{name}` is ambiguous in {dir}: {}\n  hint: open (and allow) the exact file name",
                    names.join(", ")
                )));
            }
        }
    }
    Err(not_found(name))
}

/// Os ficheiros de `dir` a que `name` se pode referir: o próprio, se já é um nome de ficheiro
/// (`libz.so.1`), ou `lib<name>.so` e `lib<name>.so.<N>`. Sem o pacote `-dev` instalado só existe a
/// forma com versão. Ligações para o mesmo ficheiro contam uma vez. O `libc.so` da glibc é um script
/// do linker, não uma biblioteca, e fica de fora por não começar por `\x7fELF`.
#[cfg(not(target_os = "macos"))]
fn candidates(dir: &Path, name: &str) -> Vec<PathBuf> {
    let is_elf = |p: &Path| {
        use std::io::Read;
        let mut magic = [0u8; 4];
        std::fs::File::open(p).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && &magic == b"\x7fELF"
    };
    if name.contains(".so") {
        let p = dir.join(name);
        return if is_elf(&p) { vec![p] } else { Vec::new() };
    }
    let stem = format!("lib{name}.so");
    let mut real: std::collections::BTreeMap<PathBuf, PathBuf> = Default::default();
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| {
            let f = e.file_name();
            let Some(rest) = f.to_str().and_then(|f| f.strip_prefix(&stem)) else { return false };
            rest.is_empty()
                || rest.strip_prefix('.').is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|e| e.path())
        .collect();
    files.sort();
    for p in files {
        if is_elf(&p) {
            if let Ok(c) = p.canonicalize() {
                real.entry(c).or_insert(p);
            }
        }
    }
    real.into_values().collect()
}

fn dlopen(path: &Path) -> Result<usize, String> {
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| "the path contains a NUL byte".to_string())?;
    // SAFETY: `c` é uma string C válida durante a chamada. Os construtores da biblioteca correm aqui;
    // quem autorizou a biblioteca aceitou-o. `RTLD_NOW` faz faltar um símbolo aqui, como erro, e não
    // a meio de uma chamada, onde mataria o processo.
    let h = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if !h.is_null() {
        return Ok(h as usize);
    }
    // SAFETY: `dlerror` devolve nulo ou uma string C válida até à próxima chamada `dl*` nesta thread.
    let e = unsafe {
        let p = libc::dlerror();
        (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
    };
    Err(e.unwrap_or_else(|| "unknown loader error".to_string()))
}

pub fn symbol(handle: usize, name: &CStr) -> Option<usize> {
    // SAFETY: `handle` veio do `dlopen` e nunca é fechado; `name` é uma string C válida.
    let p = unsafe { libc::dlsym(handle as *mut libc::c_void, name.as_ptr()) };
    (!p.is_null()).then_some(p as usize)
}

type Ints = [u64; MAX_ARGS];
type Floats = [f64; MAX_ARGS];

macro_rules! regs_fn {
    ($ret:ty) => {
        extern "C" fn(u64, u64, u64, u64, u64, u64, f64, f64, f64, f64, f64, f64) -> $ret
    };
}

pub fn call(addr: usize, i: &Ints, f: &Floats, ret: Ty) -> Raw {
    macro_rules! go {
        ($ret:ty) => {{
            // SAFETY: `addr` veio do `dlsym` e a biblioteca nunca é descarregada. O tipo não é o da
            // função C, mas põe cada argumento no registo onde ela o vai ler (ver o topo do módulo).
            // Que a assinatura declarada seja a verdadeira é responsabilidade do programa.
            let func: regs_fn!($ret) = unsafe { std::mem::transmute::<usize, regs_fn!($ret)>(addr) };
            func(i[0], i[1], i[2], i[3], i[4], i[5], f[0], f[1], f[2], f[3], f[4], f[5])
        }};
    }
    match ret {
        Ty::F64 => Raw::Float(go!(f64)),
        Ty::F32 => Raw::Float(go!(f32) as f64),
        Ty::Str => {
            let p = go!(u64) as *const libc::c_char;
            // SAFETY: a função declarou devolver uma string C; nulo trata-se à parte. Copia-se já: a
            // memória é da biblioteca, e pode ser reescrita na chamada seguinte.
            Raw::Str((!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_bytes().to_vec()))
        }
        _ => Raw::Word(go!(u64)),
    }
}
