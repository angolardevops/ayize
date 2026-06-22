//! Runtime nativo mínimo da Ayize — AEP-0019, Fase 4 (primeira fatia: strings + print).
//!
//! Este crate é a contrapartida nativa da semântica do interpretador tree-walking
//! (`ayize-interp`): em particular a partilha por referência (`Rc`) das strings e o
//! `print` (Display, com `\n` final). É código NOSSO — não há crates de terceiros; só
//! a `std` do Rust (que por baixo usa `malloc`/`free`/stdout da libc).
//!
//! ## ABI / layout de memória
//!
//! Cada objecto refcontado começa por um **cabeçalho** `AyHeader { refcount: i64,
//! kind: i64 }`. O `kind` discrimina o tipo do objecto (string vs lista) para o
//! `release` saber reconstruir o `Layout` certo no `free` — sem isto, um `release` de
//! uma lista interpretá-la-ia como `AyStr` (free com o tamanho errado = UB). O
//! "ponteiro do objecto" que circula no código gerado aponta para o INÍCIO do
//! cabeçalho; o *payload* segue-se imediatamente (alinhado a 8 bytes). Decrementar a
//! contagem a 0 liberta o bloco inteiro com um único `free`.
//!
//! Uma string (`AyStr`, `kind == KIND_STR`) é:
//!
//! ```text
//!   offset 0 : AyHeader { refcount: i64, kind: i64 }  (16 bytes)
//!   offset16 : len: usize                              (8 bytes em alvos de 64 bits)
//!   offset24 : bytes UTF-8 [len]                       (o payload)
//! ```
//!
//! As strings são **imutáveis** e **UTF-8** (como o `Value::Str(Rc<String>)` do
//! interpretador). `concat` aloca uma string nova; nunca muta as de entrada.
//!
//! Uma lista (`AyList`, `kind == KIND_LIST`) — AEP-0019 Fase 4, fatia de listas
//! escalares homogéneas imutáveis — é:
//!
//! ```text
//!   offset 0 : AyHeader { refcount: i64, kind: i64 }  (16 bytes)
//!   offset16 : len: i64                                (nº de elementos)
//!   offset24 : payload de `len` slots de 8 bytes       (i64 OU f64 — ambos cabem em 8 bytes)
//! ```
//!
//! Como I64 e F64 cabem ambos em 8 bytes, UM só `AyList` (buffer de slots de 8 bytes)
//! serve para os dois; o codegen sabe o tipo do elemento e reinterpreta o slot. Os
//! elementos são escalares, por isso o `release` da lista não tem nada a libertar
//! recursivamente (só o cabeçalho+buffer). Listas são IMUTÁVEIS nesta fatia.
//!
//! ## Estratégia de refcount (balanceada — leak-free, sem UAF/double-free)
//!
//! `retain` incrementa, `release` decrementa e liberta a 0 — espelha `Rc::clone`/`Drop`.
//! Desde AEP-0019 Fase 4 (release no fim do scope), o codegen (`llvm.rs`) insere
//! `retain`/`release` **balanceados**: cada `alloc` que cria refcount (StrConst/
//! StrConcat/retorno-Str) e cada `retain` tem EXACTAMENTE um `release` a casar. A
//! disciplina (ver `llvm.rs`):
//!
//! - **slot (local string)** detém +1: `Store` faz `retain(novo)` + `release(antigo)`
//!   (o slot é inicializado a NULL → o primeiro `release` é no-op); o fim da função
//!   liberta o valor de cada slot string.
//! - **temporários donos** (StrConst/StrConcat/retorno-Str) têm +1 e são libertados no
//!   fim do bloco que os criou; `Load` de um local NÃO cria refcount (é um *borrow* —
//!   não é libertado).
//! - **retorno** de string transfere a posse: `retain(v)` antes de correr os releases
//!   de fim de função → o chamador recebe exactamente +1.
//!
//! Como nunca se liberta enquanto houver uma referência viva, não há *use-after-free* nem
//! *double-free*. Ciclos vazam (limitação documentada — o `Rc` do interpretador também
//! vaza ciclos; um GC é trabalho futuro). A contagem é um `i64` simples (não-atómico):
//! o código gerado é single-threaded por programa (o `print`/strings não cruzam
//! goroutines nesta fatia).
//!
//! O contador `LIVE` (acessível via `ayize_rt_live_count`) instrumenta isto: depois de um
//! programa correr, tem de regressar à linha de base — prova directa de leak-free sem
//! valgrind (ver os testes em `ayize-compiler`/`ayize-cli`).

use std::alloc::{alloc, dealloc, Layout};
use std::io::Write;
use std::sync::atomic::{AtomicI64, Ordering};

/// Contador de objectos refcontados VIVOS (alocados menos libertados). Serve para PROVAR,
/// sem valgrind, que o código gerado é leak-free: depois de um programa correr, o contador
/// tem de regressar à linha de base. É incrementado em cada alocação (`ayize_rt_alloc`/
/// `ayize_rt_str_from`/`ayize_rt_str_concat`) e decrementado no caminho de `free` do
/// `ayize_rt_release`. `Relaxed` chega (o código gerado desta fatia é single-threaded).
static LIVE: AtomicI64 = AtomicI64::new(0);

/// Lê o número de objectos refcontados vivos (alocados − libertados). Acessor de
/// instrumentação para os testes de leak (chamável cross-crate / pelo código gerado).
#[no_mangle]
pub extern "C" fn ayize_rt_live_count() -> i64 {
    LIVE.load(Ordering::Relaxed)
}

/// Discriminador de tipo de objecto (`AyHeader::kind`). O `release` usa-o para escolher
/// como reconstruir o `Layout` no `free`. Uma string é `KIND_STR`; uma lista `KIND_LIST`.
pub const KIND_STR: i64 = 0;
/// Ver [`KIND_STR`].
pub const KIND_LIST: i64 = 1;

/// O cabeçalho comum a todo o objecto refcontado. Fica no offset 0 da alocação.
#[repr(C)]
pub struct AyHeader {
    /// Contagem de referências vivas. Começa em 1 (a referência do criador).
    pub refcount: i64,
    /// O tipo do objecto (`KIND_STR`/`KIND_LIST`) — para o `release` despachar o `free`.
    pub kind: i64,
}

/// Uma string imutável UTF-8 refcontada. `bytes` é um *flexible array member*: os
/// `len` bytes seguem-se a este cabeçalho na MESMA alocação (ver `str_layout`).
#[repr(C)]
pub struct AyStr {
    pub header: AyHeader,
    pub len: usize,
    // bytes: [u8; len]  — seguem-se em memória; acedidos via `str_bytes_ptr`.
}

/// Uma lista imutável de escalares (I64 ou F64) refcontada. `slots` é um *flexible array
/// member*: os `len` slots de 8 bytes seguem-se a este cabeçalho (ver `list_layout`).
/// I64 e F64 cabem ambos em 8 bytes; o codegen sabe qual e reinterpreta o slot.
#[repr(C)]
pub struct AyList {
    pub header: AyHeader,
    pub len: i64,
    // slots: [i64; len]  — seguem-se em memória; acedidos via `list_slots_ptr`.
}

/// O `Layout` de uma alocação de `payload` bytes precedida pelo cabeçalho. O alinhamento
/// é o de `AyHeader` (8 em alvos de 64 bits) — suficiente para o `len`/bytes da `AyStr`.
fn header_layout(payload: usize) -> Layout {
    let header = std::mem::size_of::<AyHeader>();
    let align = std::mem::align_of::<AyHeader>();
    // Guardamos o tamanho TOTAL no início para o `release` reconstruir o `Layout`.
    // `header` já inclui o espaço do refcount; o payload segue-se.
    Layout::from_size_align(header + payload, align).expect("layout")
}

/// Aloca `payload` bytes precedidos por um cabeçalho com `refcount = 1`. Devolve o
/// ponteiro para o INÍCIO do cabeçalho (o "ponteiro do objecto"). O chamador escreve o
/// seu payload a partir do offset `size_of::<AyHeader>()`.
///
/// # Safety
/// `extern "C"`: chamada pelo código gerado. Não há panics em input não confiável —
/// `payload` é um tamanho calculado internamente pelo runtime/codegen.
#[no_mangle]
pub extern "C" fn ayize_rt_alloc(payload: usize) -> *mut u8 {
    // Guardamos o tamanho total imediatamente: precisamos dele no `free`. Para isso o
    // `AyStr` guarda o `len`; para o cabeçalho cru, o `release` reconstrói o layout a
    // partir do tipo concreto. Nesta fatia o ÚNICO objecto é a `AyStr`, cujo `len`
    // permite recalcular o layout — por isso `ayize_rt_alloc` não guarda o total; o
    // `release` usa `str_layout`. (Documentado: ver `ayize_rt_release`.)
    let layout = header_layout(payload);
    // SAFETY: layout não-zero (header >= 8 bytes).
    let p = unsafe { alloc(layout) };
    if p.is_null() {
        std::process::abort();
    }
    // SAFETY: `p` aponta para `>= size_of::<AyHeader>()` bytes alinhados.
    unsafe {
        (*(p as *mut AyHeader)).refcount = 1;
        // `ayize_rt_alloc` é o alocador cru de string (a única forma que reconstrói o
        // layout a partir do `len`); marca-se como `KIND_STR`.
        (*(p as *mut AyHeader)).kind = KIND_STR;
    }
    LIVE.fetch_add(1, Ordering::Relaxed);
    p
}

/// O `Layout` exacto de uma `AyStr` com `len` bytes (cabeçalho + len + bytes).
fn str_layout(len: usize) -> Layout {
    header_layout(std::mem::size_of::<usize>() + len)
}

/// Ponteiro para o primeiro byte do payload de texto de uma `AyStr`.
///
/// # Safety
/// `s` tem de apontar para uma `AyStr` válida.
unsafe fn str_bytes_ptr(s: *const AyStr) -> *const u8 {
    (s as *const u8).add(std::mem::size_of::<AyStr>())
}

/// Cria uma `AyStr` copiando `len` bytes de `bytes`. `refcount = 1`.
///
/// # Safety
/// `bytes` tem de ser válido para ler `len` bytes (ou `len == 0`).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_str_from(bytes: *const u8, len: usize) -> *mut AyStr {
    let layout = str_layout(len);
    let p = alloc(layout) as *mut AyStr;
    if p.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_STR;
    (*p).len = len;
    if len > 0 {
        let dst = (p as *mut u8).add(std::mem::size_of::<AyStr>());
        std::ptr::copy_nonoverlapping(bytes, dst, len);
    }
    LIVE.fetch_add(1, Ordering::Relaxed);
    p
}

/// `a + b` — concatena duas strings numa string NOVA (refcount = 1). Não muta `a`/`b`.
///
/// # Safety
/// `a` e `b` têm de apontar para `AyStr` válidas.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_str_concat(a: *const AyStr, b: *const AyStr) -> *mut AyStr {
    let la = (*a).len;
    let lb = (*b).len;
    let total = la + lb;
    let layout = str_layout(total);
    let p = alloc(layout) as *mut AyStr;
    if p.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_STR;
    (*p).len = total;
    let dst = (p as *mut u8).add(std::mem::size_of::<AyStr>());
    if la > 0 {
        std::ptr::copy_nonoverlapping(str_bytes_ptr(a), dst, la);
    }
    if lb > 0 {
        std::ptr::copy_nonoverlapping(str_bytes_ptr(b), dst.add(la), lb);
    }
    LIVE.fetch_add(1, Ordering::Relaxed);
    p
}

/// Helper interno: cria uma `AyStr` nova (refcount = 1) a partir de um `&str` Rust.
/// Usado pelas conversões `*_to_str` da interpolação. (`ayize_rt_str_from` é a versão
/// `extern "C"` com ponteiro+len cru; esta é o açúcar interno para uma `&str` segura.)
fn ay_str_from_rust(s: &str) -> *mut AyStr {
    // SAFETY: `s.as_ptr()`/`s.len()` descrevem um buffer UTF-8 válido para ler.
    unsafe { ayize_rt_str_from(s.as_ptr(), s.len()) }
}

/// `${i}` — converte um inteiro para uma `AyStr` nova (refcount = 1), formatado EXACTAMENTE
/// como o `Display` do interpretador (`value::display`: `Value::Int(n) => n.to_string()`) e
/// como `ayize_rt_print_int`. É a forma usada na interpolação de strings no backend
/// compilado. O chamador detém a referência (+1) e liberta-a (`ayize_rt_release`).
#[no_mangle]
pub extern "C" fn ayize_rt_int_to_str(i: i64) -> *mut AyStr {
    ay_str_from_rust(&i.to_string())
}

/// `${x}` — converte um float para uma `AyStr` nova (refcount = 1), com a MESMA formatação
/// do `Display` do interpretador (`value::display`) e do `ayize_rt_print_float`: floats com
/// valor inteiro mostram `.0` (ex.: `2.0`); o resto usa a forma curta de round-trip do Rust
/// (`{}`), p. ex. `0.1 + 0.2` → `0.30000000000000004` (igual ao interpretador, não `%g`).
/// O chamador detém a referência (+1).
#[no_mangle]
pub extern "C" fn ayize_rt_float_to_str(x: f64) -> *mut AyStr {
    let s = if x.is_finite() && x.fract() == 0.0 {
        format!("{x:.1}")
    } else {
        x.to_string()
    };
    ay_str_from_rust(&s)
}

/// `${b}` — converte um booleano (recebido como `i8`, 0/1) para uma `AyStr` nova
/// (refcount = 1): `true`/`false`, igual ao `Display` do interpretador e ao
/// `ayize_rt_print_bool`. O chamador detém a referência (+1).
#[no_mangle]
pub extern "C" fn ayize_rt_bool_to_str(b: i8) -> *mut AyStr {
    ay_str_from_rust(if b != 0 { "true" } else { "false" })
}

/// Igualdade de strings (byte-a-byte) — espelha `a == b` do interpretador. `1` = iguais.
///
/// # Safety
/// `a` e `b` têm de apontar para `AyStr` válidas.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_str_eq(a: *const AyStr, b: *const AyStr) -> i8 {
    if (*a).len != (*b).len {
        return 0;
    }
    let la = (*a).len;
    let sa = std::slice::from_raw_parts(str_bytes_ptr(a), la);
    let sb = std::slice::from_raw_parts(str_bytes_ptr(b), la);
    i8::from(sa == sb)
}

/// O comprimento em BYTES da string. (O `len` do interpretador conta caracteres; esta
/// função expõe os bytes — o codegen desta fatia não usa `len(str)` ainda.)
///
/// # Safety
/// `s` tem de apontar para uma `AyStr` válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_str_len(s: *const AyStr) -> i64 {
    (*s).len as i64
}

// ── Listas escalares homogéneas imutáveis (AEP-0019 Fase 4) ──────────────────────────

/// O `Layout` exacto de uma `AyList` com `len` slots de 8 bytes (cabeçalho + len + slots).
/// Usa-se tanto na alocação como no `release` (reconstrução a partir do `len`).
///
/// Alocamos sempre PELO MENOS 1 slot (mesmo numa lista vazia): o codegen do `list[i]`
/// verificado lê o slot 0 "seguro" no caminho de OOB sem ramificar, por isso o slot 0 tem
/// de existir sempre (evita uma leitura fora do buffer numa lista vazia). O valor lido é
/// descartado (o flag de erro já disparou); só precisa de ser memória válida.
fn list_cap(len: usize) -> usize {
    len.max(1)
}
fn list_layout(len: usize) -> Layout {
    // cabeçalho de `AyList` = AyHeader + i64 len; o payload são `cap` slots de 8 bytes.
    let header = std::mem::size_of::<AyList>();
    let align = std::mem::align_of::<AyList>();
    Layout::from_size_align(header + list_cap(len) * 8, align).expect("list layout")
}

/// Ponteiro para o primeiro slot de 8 bytes do payload de uma `AyList`.
///
/// # Safety
/// `l` tem de apontar para uma `AyList` válida.
unsafe fn list_slots_ptr(l: *mut AyList) -> *mut u8 {
    (l as *mut u8).add(std::mem::size_of::<AyList>())
}

/// Aloca uma `AyList` de `len` elementos (slots de 8 bytes), refcount = 1. O conteúdo dos
/// slots fica por inicializar — o código gerado faz `ayize_rt_list_set` de cada elemento
/// logo a seguir (como na construção de um literal). `elem_is_float` é guardado APENAS
/// como documentação/sanidade futura — o buffer é o mesmo (8 bytes) para I64 e F64; o
/// codegen sabe o tipo. Mantém-se na ABI para o caso de uma introspecção futura.
///
/// # Safety
/// `extern "C"`: chamada pelo código gerado. `len >= 0`.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_list_new(len: i64, _elem_is_float: i8) -> *mut AyList {
    let n = if len < 0 { 0 } else { len as usize };
    let layout = list_layout(n);
    let p = alloc(layout) as *mut AyList;
    if p.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_LIST;
    (*p).len = n as i64;
    LIVE.fetch_add(1, Ordering::Relaxed);
    p
}

/// O número de elementos de uma lista (`.len()` → `int`). Espelha `xs.borrow().len()`.
///
/// # Safety
/// `l` tem de apontar para uma `AyList` válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_list_len(l: *const AyList) -> i64 {
    (*l).len
}

/// Escreve o slot de 8 bytes `i` (os bits crus de um i64/f64). Usado pelo codegen na
/// construção de um literal. Sem verificação de limites (o codegen só chama com `i` válido,
/// `0 <= i < len`, ao construir o literal).
///
/// # Safety
/// `l` tem de apontar para uma `AyList` válida com `len > i`.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_list_set_raw(l: *mut AyList, i: i64, bits: i64) {
    let slot = (list_slots_ptr(l) as *mut i64).add(i as usize);
    *slot = bits;
}

/// Lê o slot de 8 bytes `i` (os bits crus) SEM verificação de limites — o codegen faz a
/// verificação de limites in-line (acende o flag de erro e bifurca, como a div-por-zero),
/// para que a leitura aqui seja sempre dentro dos limites. Devolve os bits crus; o codegen
/// reinterpreta-os como i64 ou f64 conforme o tipo do elemento.
///
/// # Safety
/// `l` tem de apontar para uma `AyList` válida com `len > i` (garantido pelo codegen).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_list_get_raw(l: *const AyList, i: i64) -> i64 {
    let slot = ((l as *const u8).add(std::mem::size_of::<AyList>()) as *const i64).add(i as usize);
    *slot
}

/// Incrementa a contagem de referências de um objecto refcontado (`Rc::clone`).
///
/// # Safety
/// `obj` tem de apontar para um objecto com cabeçalho válido (ou ser nulo → no-op).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_retain(obj: *mut u8) {
    if obj.is_null() {
        return;
    }
    let h = obj as *mut AyHeader;
    (*h).refcount += 1;
}

/// Decrementa a contagem; a 0, liberta o bloco. O `Layout` exacto é reconstruído a partir
/// do `kind` do cabeçalho: `KIND_STR` → a partir do `len` da `AyStr`; `KIND_LIST` → a
/// partir do `len` da `AyList` (`len` slots de 8 bytes). Como os elementos de uma lista
/// nesta fatia são escalares, não há nada a libertar recursivamente — só o cabeçalho+buffer.
///
/// # Safety
/// `obj` tem de apontar para uma `AyStr`/`AyList` válida (ou ser nulo → no-op). Após
/// libertar, `obj` fica pendente — o chamador não o pode voltar a usar.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_release(obj: *mut u8) {
    if obj.is_null() {
        return;
    }
    let h = obj as *mut AyHeader;
    (*h).refcount -= 1;
    if (*h).refcount <= 0 {
        let layout = match (*h).kind {
            KIND_LIST => {
                let l = obj as *mut AyList;
                list_layout((*l).len as usize)
            }
            // KIND_STR (e qualquer outro, defensivamente): reconstrói a partir do `len`.
            _ => {
                let s = obj as *mut AyStr;
                str_layout((*s).len)
            }
        };
        dealloc(obj, layout);
        LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

/// `print(s)` para uma string: escreve os bytes + `\n` no stdout (igual ao `println!`
/// do interpretador). NÃO consome a referência (o codegen liberta `s` à parte).
///
/// # Safety
/// `s` tem de apontar para uma `AyStr` válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_print_str(s: *const AyStr) {
    let bytes = std::slice::from_raw_parts(str_bytes_ptr(s), (*s).len);
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(bytes);
    let _ = out.write_all(b"\n");
}

/// `print(i)` — inteiro (Display = `to_string`, com `\n`).
#[no_mangle]
pub extern "C" fn ayize_rt_print_int(i: i64) {
    println!("{i}");
}

/// `print(x)` — float. Formatação IDÊNTICA ao `Display` do interpretador
/// (`ayize-interp/src/value.rs::display`): floats com valor inteiro mostram `.0`
/// (ex.: `2.0`); o resto usa a forma curta de round-trip do Rust (`{}`). Isto corrige
/// também a divergência do `%g` do AOT da Fase 3 para o caminho do `print`.
#[no_mangle]
pub extern "C" fn ayize_rt_print_float(x: f64) {
    if x.is_finite() && x.fract() == 0.0 {
        println!("{x:.1}");
    } else {
        println!("{x}");
    }
}

/// `print(b)` — booleano (`true`/`false`, com `\n`). Recebe-se como `i8` (0/1).
#[no_mangle]
pub extern "C" fn ayize_rt_print_bool(b: i8) {
    println!("{}", b != 0);
}

/// Aborta o programa com um erro de runtime VERIFICADO (overflow / divisão-por-zero /
/// índice fora de limites). Só o AOT a chama: o binário nativo não tem o interpretador
/// para reportar o código de erro exacto, por isso, quando o flag de erro disparou, esta
/// função escreve uma mensagem para o stderr e sai com código != 0 — fazendo o programa
/// FALHAR de forma observável, como o interpretador (que reporta E0501/E0502/E0521…). A
/// mensagem é genérica (o AOT não distingue qual dos erros verificados ocorreu); ver a nota
/// de gap no AEP-0019. (No JIT, o caminho é outro: `run_main` lê o flag e cai no
/// interpretador, que dá a mensagem exacta.)
#[no_mangle]
pub extern "C" fn ayize_rt_abort_error() -> ! {
    eprintln!(
        "runtime error: a checked operation failed (integer overflow, division by zero, \
         or list index out of range). Run with the interpreter (`ayize run`) for the exact \
         error code and message."
    );
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mutex que SERIALIZA os testes de leak. O contador `LIVE` é global ao processo; os
    /// testes de leak lêem `base`/`after` à volta de um bloco que aloca/liberta. Como o
    /// `cargo test` corre testes em paralelo por omissão, dois testes de leak a alocar ao
    /// mesmo tempo enviesariam a leitura um do outro — este lock impede-o.
    static LEAK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Cria uma `AyStr` a partir de um `&str` Rust (helper de teste).
    fn mk(s: &str) -> *mut AyStr {
        unsafe { ayize_rt_str_from(s.as_ptr(), s.len()) }
    }
    /// Lê uma `AyStr` de volta para um `String` Rust (helper de teste).
    fn read(s: *const AyStr) -> String {
        unsafe {
            let bytes = std::slice::from_raw_parts(str_bytes_ptr(s), (*s).len);
            String::from_utf8(bytes.to_vec()).unwrap()
        }
    }

    #[test]
    fn str_from_e_len() {
        let s = mk("hello");
        unsafe {
            assert_eq!(ayize_rt_str_len(s), 5);
            assert_eq!(read(s), "hello");
            ayize_rt_release(s as *mut u8);
        }
    }

    #[test]
    fn str_from_vazia() {
        let s = mk("");
        unsafe {
            assert_eq!(ayize_rt_str_len(s), 0);
            assert_eq!(read(s), "");
            ayize_rt_release(s as *mut u8);
        }
    }

    #[test]
    fn concat() {
        let a = mk("a");
        let b = mk("bc");
        unsafe {
            let c = ayize_rt_str_concat(a, b);
            assert_eq!(read(c), "abc");
            assert_eq!(ayize_rt_str_len(c), 3);
            // concat não tocou nos operandos.
            assert_eq!(read(a), "a");
            assert_eq!(read(b), "bc");
            ayize_rt_release(a as *mut u8);
            ayize_rt_release(b as *mut u8);
            ayize_rt_release(c as *mut u8);
        }
    }

    #[test]
    fn eq() {
        let a = mk("hi");
        let b = mk("hi");
        let c = mk("ho");
        unsafe {
            assert_eq!(ayize_rt_str_eq(a, b), 1);
            assert_eq!(ayize_rt_str_eq(a, c), 0);
            // tamanhos diferentes.
            let d = mk("hix");
            assert_eq!(ayize_rt_str_eq(a, d), 0);
            ayize_rt_release(a as *mut u8);
            ayize_rt_release(b as *mut u8);
            ayize_rt_release(c as *mut u8);
            ayize_rt_release(d as *mut u8);
        }
    }

    #[test]
    fn retain_release_liberta_a_zero() {
        let s = mk("ref");
        unsafe {
            // refcount começa em 1.
            assert_eq!((*s).header.refcount, 1);
            ayize_rt_retain(s as *mut u8);
            assert_eq!((*s).header.refcount, 2);
            // primeiro release: ainda viva (não liberta).
            ayize_rt_release(s as *mut u8);
            assert_eq!((*s).header.refcount, 1);
            assert_eq!(read(s), "ref"); // ainda legível
            // segundo release: liberta a 0 (não há assert pós-free — seria UAF).
            ayize_rt_release(s as *mut u8);
        }
    }

    #[test]
    fn release_nulo_e_noop() {
        unsafe {
            ayize_rt_release(std::ptr::null_mut());
            ayize_rt_retain(std::ptr::null_mut());
        }
    }

    /// Prova directa de leak-free (sem valgrind): exercita o MESMO padrão que o código
    /// gerado emite — temporários donos libertados no fim de cada "bloco", um slot que
    /// faz `retain(novo)`+`release(antigo)` — num laço grande, e confirma que o contador
    /// de objectos vivos regressa à linha de base (0 fugas líquidas).
    ///
    /// Nota: corre serializado com os outros testes que mexem no `LIVE` (cada um leva o
    /// contador de volta à base que leu antes de começar) — usamos um delta relativo.
    #[test]
    fn live_count_regressa_a_base_num_laco_de_concat() {
        let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = ayize_rt_live_count();
        // Emula `let mut slot = NULL; loop N { let a; let b; let c = a+b; slot = c }`.
        let mut slot: *mut AyStr = std::ptr::null_mut();
        for _ in 0..100_000 {
            unsafe {
                // temporários donos (StrConst×2 + StrConcat).
                let a = mk("foo");
                let b = mk("bar");
                let c = ayize_rt_str_concat(a, b);
                // Store no slot: retain(novo) + release(antigo) — slot detém +1.
                ayize_rt_retain(c as *mut u8);
                ayize_rt_release(slot as *mut u8); // 1ª iteração: NULL → no-op
                slot = c;
                // fim do bloco: liberta os temporários donos (a, b, c).
                ayize_rt_release(a as *mut u8);
                ayize_rt_release(b as *mut u8);
                ayize_rt_release(c as *mut u8);
            }
        }
        // fim do scope da função: liberta o valor do slot.
        unsafe { ayize_rt_release(slot as *mut u8) };
        assert_eq!(
            ayize_rt_live_count(),
            base,
            "live count must return to baseline — no leaks"
        );
    }

    #[test]
    fn int_to_str_formata_como_display() {
        let s = ayize_rt_int_to_str(42);
        unsafe {
            assert_eq!(read(s), "42");
            ayize_rt_release(s as *mut u8);
        }
        let s = ayize_rt_int_to_str(-7);
        unsafe {
            assert_eq!(read(s), "-7");
            ayize_rt_release(s as *mut u8);
        }
        let s = ayize_rt_int_to_str(0);
        unsafe {
            assert_eq!(read(s), "0");
            ayize_rt_release(s as *mut u8);
        }
    }

    #[test]
    fn float_to_str_formata_como_display() {
        // valor inteiro → `.0` (distinguível de um int), igual ao interpretador.
        let s = ayize_rt_float_to_str(2.0);
        unsafe {
            assert_eq!(read(s), "2.0");
            ayize_rt_release(s as *mut u8);
        }
        // forma curta de round-trip: 0.1 + 0.2 == 0.30000000000000004 (NÃO `%g`).
        let s = ayize_rt_float_to_str(0.1 + 0.2);
        unsafe {
            assert_eq!(read(s), "0.30000000000000004");
            ayize_rt_release(s as *mut u8);
        }
        let s = ayize_rt_float_to_str(3.5);
        unsafe {
            assert_eq!(read(s), "3.5");
            ayize_rt_release(s as *mut u8);
        }
    }

    #[test]
    fn bool_to_str_formata_como_display() {
        let t = ayize_rt_bool_to_str(1);
        let fa = ayize_rt_bool_to_str(0);
        unsafe {
            assert_eq!(read(t), "true");
            assert_eq!(read(fa), "false");
            ayize_rt_release(t as *mut u8);
            ayize_rt_release(fa as *mut u8);
        }
    }

    // ── Listas escalares (AEP-0019 Fase 4) ──────────────────────────────────────────

    #[test]
    fn list_new_len_e_get_i64() {
        unsafe {
            let l = ayize_rt_list_new(3, 0);
            assert_eq!(ayize_rt_list_len(l), 3);
            assert_eq!((*l).header.kind, KIND_LIST);
            ayize_rt_list_set_raw(l, 0, 10);
            ayize_rt_list_set_raw(l, 1, 20);
            ayize_rt_list_set_raw(l, 2, 30);
            assert_eq!(ayize_rt_list_get_raw(l, 0), 10);
            assert_eq!(ayize_rt_list_get_raw(l, 1), 20);
            assert_eq!(ayize_rt_list_get_raw(l, 2), 30);
            ayize_rt_release(l as *mut u8);
        }
    }

    #[test]
    fn list_guarda_bits_de_float() {
        unsafe {
            let l = ayize_rt_list_new(2, 1);
            // os slots guardam os BITS crus; o codegen reinterpreta como f64.
            ayize_rt_list_set_raw(l, 0, 1.5f64.to_bits() as i64);
            ayize_rt_list_set_raw(l, 1, 2.5f64.to_bits() as i64);
            assert_eq!(f64::from_bits(ayize_rt_list_get_raw(l, 0) as u64), 1.5);
            assert_eq!(f64::from_bits(ayize_rt_list_get_raw(l, 1) as u64), 2.5);
            ayize_rt_release(l as *mut u8);
        }
    }

    #[test]
    fn list_vazia() {
        unsafe {
            let l = ayize_rt_list_new(0, 0);
            assert_eq!(ayize_rt_list_len(l), 0);
            ayize_rt_release(l as *mut u8);
        }
    }

    #[test]
    fn list_retain_release_liberta_a_zero() {
        unsafe {
            let l = ayize_rt_list_new(1, 0);
            assert_eq!((*l).header.refcount, 1);
            ayize_rt_retain(l as *mut u8);
            assert_eq!((*l).header.refcount, 2);
            ayize_rt_release(l as *mut u8);
            assert_eq!((*l).header.refcount, 1);
            assert_eq!(ayize_rt_list_len(l), 1); // ainda viva
            ayize_rt_release(l as *mut u8); // liberta a 0
        }
    }

    #[test]
    fn list_live_count_regressa_a_base() {
        let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = ayize_rt_live_count();
        for _ in 0..50_000 {
            unsafe {
                let l = ayize_rt_list_new(4, 0);
                ayize_rt_list_set_raw(l, 0, 1);
                ayize_rt_list_set_raw(l, 3, 4);
                ayize_rt_release(l as *mut u8);
            }
        }
        assert_eq!(
            ayize_rt_live_count(),
            base,
            "list live count must return to baseline — no leaks"
        );
    }

    #[test]
    fn print_float_formata_como_o_interpretador() {
        // Não capturamos stdout aqui (é um teste de fumo de que não entra em pânico);
        // a equivalência exacta é coberta pelo teste nativo no `ayize-cli`.
        ayize_rt_print_float(2.0);
        ayize_rt_print_float(3.5);
        ayize_rt_print_int(42);
        ayize_rt_print_bool(1);
    }
}
