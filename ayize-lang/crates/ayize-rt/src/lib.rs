//! Runtime nativo mínimo da Ayize — AEP-0019, Fase 4 (primeira fatia: strings + print).
//!
//! Este crate é a contrapartida nativa da semântica do interpretador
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
//! escalares homogéneas MUTÁVEIS (push + atribuição indexada) — é um **handle de tamanho
//! fixo** com um **buffer alocado à parte**:
//!
//! ```text
//!   AyList (handle, NUNCA se move):
//!     offset 0 : AyHeader { refcount: i64, kind: i64 }  (16 bytes)
//!     offset16 : len: i64                                (nº de elementos usados)
//!     offset24 : cap: i64                                (slots alocados em `buf`)
//!     offset32 : buf: *mut slot                          (buffer de `cap` slots de 8 bytes)
//!
//!   buffer (alocação SEPARADA, realocável):
//!     [i64; cap]  — `len` slots usados; pode crescer (realloc) sem mover o handle.
//! ```
//!
//! ### Porquê handle+buffer (aliasing sob crescimento)
//!
//! As listas da Ayize são `Rc<RefCell<Vec>>` (semântica de referência partilhada): em
//! `let a = [1,2]  let b = a  b.push(3)`, o `a` TEM de ver `[1,2,3]`. Se o objecto guardasse
//! os elementos inline (header+len+slots contíguos), crescer obrigaria a MOVER o objecto —
//! invalidando o `a` (que ainda apontava para o sítio antigo). Com o handle de tamanho fixo,
//! o `push` realoca só o `buf` e actualiza `len`/`cap`/`buf` DENTRO do handle; o handle nunca
//! se move, por isso todos os aliases (que detêm o MESMO ponteiro de handle) vêem a mudança.
//!
//! Como I64 e F64 cabem ambos em 8 bytes, UM só buffer (slots de 8 bytes) serve para os
//! dois; o codegen sabe o tipo do elemento e reinterpreta o slot. Os elementos são
//! escalares, por isso o `release` da lista liberta o buffer E o handle — sem nada a
//! libertar recursivamente por elemento.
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

#[cfg(all(feature = "mimalloc", target_env = "musl"))]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;
use std::io::Write;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

/// Carimbo de ABI deste build do runtime (auditoria M2): versão + hash das fontes (`build.rs`).
/// O compilador AOT, ligado ao rlib do MESMO build, só aceita ligar uma `libayize_rt.a` que contenha
/// exactamente estes bytes — uma staticlib velha/de outro perfil é recusada com erro claro em vez de
/// ser ligada em silêncio (antes: "o `deps/libayize_rt-*.a` mais recente").
pub const ABI_STAMP: &str = concat!(
    "AYIZE_RT_ABI_STAMP/v1/ayize-rt/",
    env!("CARGO_PKG_VERSION"),
    "/",
    env!("AYIZE_RT_SRC_HASH"),
    "\0"
);

/// Copia uma `&str` constante para um array de tamanho fixo (para o `static` exportado).
pub const fn stamp_bytes<const N: usize>(s: &str) -> [u8; N] {
    let b = s.as_bytes();
    let mut out = [0u8; N];
    let mut i = 0;
    while i < N {
        out[i] = b[i];
        i += 1;
    }
    out
}

/// Os bytes de [`ABI_STAMP`] embutidos na staticlib (`#[used]` + `#[no_mangle]`: sobrevivem a DCE/LTO
/// na staticlib, onde o AOT os procura antes de ligar).
#[no_mangle]
#[used]
pub static AYIZE_RT_ABI_STAMP: [u8; ABI_STAMP.len()] = stamp_bytes(ABI_STAMP);

/// Contador de objectos refcontados VIVOS (alocados menos libertados). Serve para PROVAR,
/// sem valgrind, que o código gerado é leak-free: depois de um programa correr, o contador
/// tem de regressar à linha de base. É incrementado em cada alocação (`ayize_rt_str_from`/
/// `ayize_rt_str_concat` e os construtores de cada tipo) e decrementado no caminho de `free` do
/// `ayize_rt_release`. `Relaxed` chega (o código gerado desta fatia é single-threaded).
static LIVE: AtomicI64 = AtomicI64::new(0);

/// Lê o número de objectos refcontados vivos (alocados − libertados). Acessor de
/// instrumentação para os testes de leak (chamável cross-crate / pelo código gerado).
#[no_mangle]
pub extern "C" fn ayize_rt_live_count() -> i64 {
    LIVE.load(Ordering::Relaxed)
}

// Flag de erro de runtime dos valores DINÂMICOS (`AyValue`). As operações `ayize_rt_dyn_*`
// e `ayize_rt_unbox_*` acendem-no (guardando o código de erro) em vez de entrar em pânico —
// porque correm dentro do código gerado (JIT/AOT), onde um pânico de Rust seria UB ao cruzar
// a fronteira FFI. O caminho de erro espelha o mecanismo do flag de overflow do `llvm.rs`:
// depois de `main` correr, o código gerado lê este flag; != 0 → no JIT cai no interpretador
// (que reporta o código/mensagem exactos), no AOT aborta. Guarda o CÓDIGO numérico (501/510/
// 521) do erro que disparou (o último a disparar; basta para distinguir a classe).
// THREAD-LOCAL (não partilhado): cada thread (a principal e cada worker de `parallel.map`/
// `parallel.go`) tem o SEU flag. Isto torna a deteção de erro CORRETA sob execução nativa
// concorrente — uma worker que erra não acende o flag de outra (cada chamada de callback nativo
// faz limpa→chama→lê à sua volta, ver `invoke_native_closure`). No caso single-thread (o comum)
// comporta-se exatamente como antes.
thread_local! {
    static DYN_ERROR: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

/// Códigos de erro de runtime, alinhados com o interpretador (`ayize-interp/src/codes.rs`):
/// `E0501` divisão/resto por zero, `E0510` operação/tipo inválido, `E0521` overflow inteiro.
const ERR_DIV0: i64 = 501;
const ERR_TYPE: i64 = 510;
const ERR_OVERFLOW: i64 = 521;
/// `E0553` — chave em falta num mapa (`m[k]` com `k` ausente), igual ao interpretador.
const ERR_KEY: i64 = 553;
/// `E0547` — nenhum braço de `match` casou com o valor, igual ao interpretador.
const ERR_NO_MATCH: i64 = 547;
/// `E0540` — acesso a um campo num valor que NÃO é um struct (`x.f` com `x` não-struct).
const ERR_FIELD_ON_NONSTRUCT: i64 = 540;
/// `E0541` — o struct não tem o campo pedido (`s.f` com `f` inexistente no tipo).
const ERR_NO_FIELD: i64 = 541;
/// `E0502` — índice fora de limites (`xs[i]` com `i` inválido), igual ao interpretador. Acendido
/// pelos acessores de lista do PRÓPRIO runtime (defesa em profundidade): um índice inválido NUNCA
/// chega à memória, mesmo que o código gerado falhe a sua verificação in-line.
const ERR_INDEX: i64 = 502;

/// Acende o flag de erro dinâmico com o `code` dado (não sobrescreve um erro já presente —
/// fica com o PRIMEIRO, que é o que o utilizador vê primeiro ao correr passo-a-passo).
fn set_dyn_error(code: i64) {
    DYN_ERROR.with(|e| {
        if e.get() == 0 {
            e.set(code);
        }
    });
}

/// Lê o flag de erro dinâmico (0 = sem erro; senão o código E05xx). O código gerado lê-o
/// depois de correr `main` (como o flag de overflow). Chamável pelo JIT/AOT e pelos testes.
#[no_mangle]
pub extern "C" fn ayize_rt_dyn_error() -> i64 {
    DYN_ERROR.with(|e| e.get())
}

/// Limpa o flag de erro dinâmico (volta a 0). Os testes chamam-no entre execuções; o JIT
/// (`run_main`) chama-o ANTES de correr `main` para partir de um estado limpo.
#[no_mangle]
pub extern "C" fn ayize_rt_dyn_error_clear() {
    DYN_ERROR.with(|e| e.set(0));
    CHECKED_PENDING.with(|c| c.set(false));
}

// Flag "uma operação VERIFICADA do código gerado (overflow / div-por-zero / índice OOB) já falhou".
// Esse erro vive num global `i32` POR-MÓDULO no código gerado (`ayize_overflow`, ver `llvm.rs`), que
// o runtime não vê; o codegen copia-o para aqui (`ayize_rt_note_checked_flag`) imediatamente antes
// de cada chamada à ponte da stdlib, para que a ponte RECUSE efeitos (fs/os/http/sql) depois de um
// erro — sem alterar o código E05xx do `DYN_ERROR` (o abort/fallback continuam a reportar o mesmo).
thread_local! {
    static CHECKED_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Regista (do código gerado) o valor actual do flag de operações verificadas: `!= 0` → há um erro
/// pendente. Nunca apaga um registo anterior (só `ayize_rt_dyn_error_clear` o limpa).
#[no_mangle]
pub extern "C" fn ayize_rt_note_checked_flag(flag: i32) {
    if flag != 0 {
        CHECKED_PENDING.with(|c| c.set(true));
    }
}

// Contador de EFEITOS OBSERVÁVEIS (prints e chamadas à ponte da stdlib) desde o último
// `ayize_rt_effects_reset`. O JIT usa-o para decidir se, após um erro de runtime, pode re-executar o
// programa no interpretador (para o diagnóstico exacto) sem duplicar efeitos: só quando é ZERO.
thread_local! {
    static EFFECTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Regista um efeito observável (um `print`, uma chamada à stdlib). Ver `EFFECTS`.
#[no_mangle]
pub extern "C" fn ayize_rt_note_effect() {
    EFFECTS.with(|c| c.set(c.get().saturating_add(1)));
}

/// Quantos efeitos observáveis correram desde o último `ayize_rt_effects_reset`.
#[no_mangle]
pub extern "C" fn ayize_rt_effects() -> u64 {
    EFFECTS.with(|c| c.get())
}

/// Volta o contador de efeitos a zero (o JIT chama-o antes de correr `main`).
#[no_mangle]
pub extern "C" fn ayize_rt_effects_reset() {
    EFFECTS.with(|c| c.set(0));
}

/// `1` se já há um erro de runtime pendente (dinâmico `DYN_ERROR` ou de operação verificada
/// registado por `ayize_rt_note_checked_flag`). A ponte da stdlib (`ayize-rt-std`) consulta-o antes
/// de executar QUALQUER chamada: depois de um erro, nenhum efeito (escrita de ficheiro, `os.exec`,
/// HTTP, SQL) pode correr com valores errados — espelha o interpretador, que pára no erro.
#[no_mangle]
pub extern "C" fn ayize_rt_error_pending() -> i8 {
    let dyn_err = DYN_ERROR.with(|e| e.get()) != 0;
    let checked = CHECKED_PENDING.with(|c| c.get());
    i8::from(dyn_err || checked)
}

/// Acende o flag de erro dinâmico com um `code` E05xx arbitrário, a partir de OUTRO crate (a
/// ponte da stdlib `ayize-rt-std`, AEP-0022). É a forma pública de `set_dyn_error`: a ponte
/// `ayize_rt_call`/`ayize_rt_method` mapeia um `Err(code_msg)` da stdlib para o MESMO flag
/// global (`DYN_ERROR`) que o resto do runtime já usa, para que o JIT caia no interpretador e o
/// AOT aborte como em qualquer outro erro de runtime. O `code` é o número E05xx (ex.: 533);
/// `0` é ignorado (não há erro). Não sobrescreve um erro já presente (fica com o primeiro).
#[no_mangle]
pub extern "C" fn ayize_rt_set_dyn_error(code: i64) {
    if code != 0 {
        set_dyn_error(code);
    }
}

/// Acende o flag E0547 (nenhum braço de `match` casou). Chamado pelo código gerado no ramo
/// `default` de um `match-expr` de enum EXAUSTIVO (sem `_`): provavelmente inalcançável, mas se um
/// valor de tipo inesperado lá chegar, o native sinaliza o MESMO erro que o interpretador (E0547),
/// que o JIT/AOT lê depois de `main` (fallback/abort) — sem divergir da fonte de verdade.
#[no_mangle]
pub extern "C" fn ayize_rt_match_fail() {
    set_dyn_error(ERR_NO_MATCH);
}

/// Discriminador de tipo de objecto (`AyHeader::kind`). O `release` usa-o para escolher
/// como reconstruir o `Layout` no `free`. Uma string é `KIND_STR`; uma lista `KIND_LIST`.
pub const KIND_STR: i64 = 0;
/// Ver [`KIND_STR`].
pub const KIND_LIST: i64 = 1;
/// `kind` de uma célula `AyResult` (`Ok(v)`/`Err(e)`). O `release` usa-o para libertar
/// recursivamente o `AyValue` interior antes de libertar a célula.
pub const KIND_RESULT: i64 = 3;
/// `kind` de um `AyMap` (mapa com ordem de inserção, chaves string → valores `AyValue`). O
/// `release` usa-o para libertar as chaves (`AyStr`) e os valores (recursivo) antes da célula.
pub const KIND_MAP: i64 = 4;
/// `kind` de um `AySet` (conjunto com ordem de inserção, elementos `AyValue` únicos). O
/// `release` usa-o para libertar recursivamente os elementos antes da célula.
pub const KIND_SET: i64 = 5;
/// `kind` de um `AyEnum` (valor de um enum/tipo-soma: `type_id` + `variant_id` + payload de
/// `AyValue`). O `release` usa-o para libertar recursivamente os campos do payload antes da célula.
pub const KIND_ENUM: i64 = 6;
/// `kind` de um `AyClosure` (função anónima com ambiente capturado). O `release` usa-o para libertar
/// recursivamente as capturas (`AyValue`s) do ambiente antes da célula.
pub const KIND_CLOSURE: i64 = 7;
/// `kind` de um `AyStruct` (instância de um `type` com campos de heap/dinâmicos: `type_id` + N
/// campos `AyValue`). O `release` usa-o para libertar recursivamente os campos antes da célula.
pub const KIND_STRUCT: i64 = 8;
/// `kind` de um `AyObject` (handle OPACO da stdlib: Tensor/Var/Gpt/Frame/Regex/Rng/… — AEP-0022
/// Fase 2). A célula guarda um ponteiro opaco (`payload`) + um `drop_fn` (callback C-ABI). O
/// `release` a 0 chama `drop_fn(payload)` (que do lado da ponte reconstrói e larga o `Box<Value>`,
/// soltando exactamente um dono `Rc` do objecto do interpretador) e depois liberta a célula. O
/// `ayize-rt` fica AGNÓSTICO ao `Value`: só vê um ponteiro opaco e um callback de destruição.
pub const KIND_OBJECT: i64 = 9;
/// `kind` de um `AyTuple` (tuplo imutável de tamanho fixo: N elementos `AyValue`). Espelha o
/// `Value::Tuple(Rc<Vec<Value>>)` do interpretador. O `release` usa-o para libertar recursivamente
/// os elementos antes da célula. Permite que um tuplo (ex.: o `(stream, peer)` de
/// `TcpListener.accept` ou o `(bytes, from)` de `UdpSocket.recv`) atravesse a ponte C-ABI da stdlib.
pub const KIND_TUPLE: i64 = 10;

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

/// Uma lista MUTÁVEL de escalares (I64 ou F64) refcontada. É um **handle de tamanho fixo**:
/// o buffer dos elementos vive numa alocação SEPARADA (`buf`), realocável, para que `push`
/// possa crescer a lista sem mover o handle — preservando o aliasing (`Rc<RefCell<Vec>>`).
/// I64 e F64 cabem ambos em 8 bytes; o codegen sabe qual e reinterpreta o slot.
#[repr(C)]
pub struct AyList {
    pub header: AyHeader,
    /// Número de elementos usados.
    pub len: i64,
    /// Slots de 8 bytes alocados em `buf` (`cap >= len`, sempre `>= 1`).
    pub cap: i64,
    /// Buffer dos elementos (alocação separada de `cap` slots de 8 bytes).
    pub buf: *mut i64,
}

/// Uma célula `Result` refcontada — a contrapartida nativa de `Value::Result(bool, Rc<Value>)`
/// do interpretador. Guarda `is_ok` (1 = `Ok`, 0 = `Err`) e o `AyValue` interior (o `v` de
/// `Ok(v)`/`Err(v)`). É um objecto de heap (`KIND_RESULT`) para que um `Result` seja um valor
/// dinâmico de primeira classe (cabe num `AyValue` como ponteiro, pode viver em listas, ser
/// devolvido, etc.). `release` a 0 liberta primeiro o `AyValue` interior (recursivo) e depois a
/// célula. Tamanho fixo → não precisa do truque handle+buffer das listas.
#[repr(C)]
pub struct AyResult {
    pub header: AyHeader,
    /// `1` = `Ok`, `0` = `Err`.
    pub is_ok: i64,
    /// O valor interior (`v` em `Ok(v)`/`Err(v)`) — detém a sua própria +1 do payload de heap.
    pub payload: AyValue,
}

/// Uma célula de handle OPACO refcontada — a contrapartida nativa de `Value::Object` do
/// interpretador (Tensor/Var/Gpt/Frame/Regex/Rng/… — AEP-0022 Fase 2). O `ayize-rt` fica
/// AGNÓSTICO ao `Value`: a célula só guarda um ponteiro opaco (`payload`) e um `drop_fn` (callback
/// C-ABI). Do lado da ponte (`ayize-rt-std`), `payload` é um `Box<Value>` (um `Value::Object` cujo
/// `Rc` interior é UM dono partilhado) tornado cru via `Box::into_raw`; `drop_fn` reconstrói o Box e
/// larga-o, soltando esse dono `Rc`.
///
/// ## Modelo de tempo de vida (aliasing == `Rc` do interpretador)
/// A célula é o objecto refcontado: `ayize_rt_retain` incrementa `header.refcount`, `ayize_rt_release`
/// decrementa e, a 0, chama `drop_fn(payload)` e liberta a célula. Copiar um `AyValue::Object` (guardar
/// num local, passar como argumento, devolver) RETÉM a MESMA célula → todos os aliases partilham o
/// MESMO ponteiro opaco e, logo, o MESMO objecto subjacente. Como `drop_fn` só corre na ÚLTIMA
/// libertação (refcount 0), o objecto do interpretador é solto exactamente UMA vez — sem
/// use-after-free, sem double-free, sem leak. Não há clone profundo: o aliasing é por refcount da
/// célula (espelha `Rc::clone`/`Drop` do interpretador). Ciclos vazam (igual ao resto do runtime).
#[repr(C)]
pub struct AyObject {
    pub header: AyHeader,
    /// Callback de destruição C-ABI: chamado UMA vez (em refcount 0) com o `payload` opaco. Do
    /// lado da ponte: reconstrói `Box::from_raw(payload as *mut Value)` e larga-o.
    pub drop_fn: unsafe extern "C" fn(*mut ()),
    /// Ponteiro opaco para o objecto (do lado da ponte: um `Box<Value>` tornado cru). O `ayize-rt`
    /// nunca o desreferencia — só o passa de volta ao `drop_fn`.
    pub payload: *mut (),
}

/// Cria um `AyValue::Object` a partir de um ponteiro opaco + o seu `drop_fn` (AEP-0022 Fase 2).
/// Aloca uma célula `AyObject` refcontada (refcount = 1) e embrulha-a num `AyValue` (tag `Object`).
/// O chamador (a ponte) DETÉM a +1 — libertada por `ayize_rt_val_release`/`ayize_rt_release`, que a
/// 0 chama `drop_fn(payload)`. O `ayize-rt` é agnóstico ao que `payload` aponta.
///
/// # Safety
/// `payload`/`drop_fn` têm de formar um par válido: `drop_fn(payload)` há-de libertar o objecto
/// exactamente uma vez.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_object_new(
    payload: *mut (),
    drop_fn: unsafe extern "C" fn(*mut ()),
) -> AyValue {
    let layout = Layout::new::<AyObject>();
    let p = alloc(layout) as *mut AyObject;
    if p.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_OBJECT;
    (*p).drop_fn = drop_fn;
    (*p).payload = payload;
    LIVE.fetch_add(1, Ordering::Relaxed);
    AyValue { tag: TAG_OBJECT, payload: p as usize as i64 }
}

/// Lê o ponteiro opaco de um `AyValue::Object` (NÃO transfere posse — é um *borrow*). A ponte
/// usa-o para reconstruir o `&Value` ao marshallar Object → Value. Tag errado → E0510 + NULL.
///
/// # Safety
/// Se `v` for um Object, o seu payload tem de ser uma célula `AyObject` válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_object_payload(v: AyValue) -> *mut () {
    if v.tag != TAG_OBJECT {
        set_dyn_error(ERR_TYPE);
        return std::ptr::null_mut();
    }
    let o = v.as_ptr() as *const AyObject;
    (*o).payload
}

/// `1` se `v` é um `Object` (handle opaco), `0` caso contrário. Permite ao código gerado / à ponte
/// ramificar pelo tipo dinâmico sem ler o tag directamente.
#[no_mangle]
pub extern "C" fn ayize_rt_object_is(v: AyValue) -> i8 {
    i8::from(v.tag == TAG_OBJECT)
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

// (O antigo `ayize_rt_alloc` exportado foi REMOVIDO — auditoria M4: marcava a célula como
// `KIND_STR` sem escrever o `len`, por isso um `release` reconstruiria o `Layout` a partir de lixo.
// Nenhum código gerado o chamava; as strings nascem sempre por `ayize_rt_str_from`/`_concat`.)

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

/// Ponteiro para o primeiro byte UTF-8 do payload de uma `AyStr` (acessor PÚBLICO, para a ponte
/// `ayize-rt-std` ler os bytes de uma string ao marshallar `AyValue` → `Value` — AEP-0022). Os
/// bytes vivem na MESMA alocação, logo a seguir ao cabeçalho; ler `ayize_rt_str_len` bytes a
/// partir deste ponteiro dá a string completa. NÃO transfere posse (é um *borrow*).
///
/// # Safety
/// `s` tem de apontar para uma `AyStr` válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_str_bytes(s: *const AyStr) -> *const u8 {
    str_bytes_ptr(s)
}

// ── Listas escalares homogéneas imutáveis (AEP-0019 Fase 4) ──────────────────────────

/// O `Layout` de um buffer de `cap` slots de 8 bytes (a alocação SEPARADA dos elementos).
/// Usa-se na alocação inicial, no realloc do `push` e no `free` do buffer (no `release`).
///
/// Alocamos sempre PELO MENOS 1 slot (mesmo numa lista vazia): o codegen do `list[i]`
/// verificado lê o slot 0 "seguro" no caminho de OOB sem ramificar, por isso o slot 0 tem
/// de existir sempre (evita uma leitura fora do buffer numa lista vazia). O valor lido é
/// descartado (o flag de erro já disparou); só precisa de ser memória válida.
fn list_cap(len: usize) -> usize {
    len.max(1)
}
fn buf_layout(cap: usize) -> Layout {
    Layout::from_size_align(cap * 8, 8).expect("list buffer layout")
}

/// Aloca uma `AyList` (handle de tamanho fixo) de `len` elementos, com um buffer SEPARADO de
/// `cap >= len` slots de 8 bytes. refcount = 1. O conteúdo dos slots fica por inicializar — o
/// código gerado faz `ayize_rt_list_set_raw` de cada elemento logo a seguir (como na
/// construção de um literal). `elem_is_float` é guardado APENAS como documentação/sanidade
/// futura — o buffer é o mesmo (8 bytes) para I64 e F64; o codegen sabe o tipo. Mantém-se na
/// ABI para o caso de uma introspecção futura.
///
/// # Safety
/// `extern "C"`: chamada pelo código gerado. `len >= 0`.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_list_new(len: i64, _elem_is_float: i8) -> *mut AyList {
    let n = if len < 0 { 0 } else { len as usize };
    let cap = list_cap(n);
    // O handle tem tamanho fixo (`size_of::<AyList>()`); o buffer é uma alocação à parte.
    let handle_layout = Layout::new::<AyList>();
    let p = alloc(handle_layout) as *mut AyList;
    if p.is_null() {
        std::process::abort();
    }
    let buf = alloc(buf_layout(cap)) as *mut i64;
    if buf.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_LIST;
    (*p).len = n as i64;
    (*p).cap = cap as i64;
    (*p).buf = buf;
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

/// Escreve o slot de 8 bytes `i` (os bits crus de um i64/f64) no buffer. Usado pelo codegen na
/// construção de um literal e na atribuição indexada (`xs[i] = v`). Sem verificação de limites
/// (o codegen verifica os limites in-line, como no `get`).
///
/// # Safety
/// `l` tem de apontar para uma `AyList` válida. Um `i` fora de `[0, len)` NÃO escreve nada e
/// acende E0502 (defesa em profundidade — antes escrevia fora do buffer).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_list_set_raw(l: *mut AyList, i: i64, bits: i64) {
    if !slot_in_bounds(l, i) {
        set_dyn_error(ERR_INDEX);
        return;
    }
    *(*l).buf.add(i as usize) = bits;
}

/// `true` se o slot `i` está dentro de `[0, len)` E de `[0, cap)` — a condição para tocar no buffer.
///
/// # Safety
/// `l` tem de apontar para uma `AyList` válida.
unsafe fn slot_in_bounds(l: *const AyList, i: i64) -> bool {
    i >= 0 && i < (*l).len && i < (*l).cap
}

/// Lê o slot de 8 bytes `i` (os bits crus) do buffer SEM verificação de limites — o codegen
/// faz a verificação de limites in-line (acende o flag de erro e bifurca, como a div-por-zero),
/// para que a leitura aqui seja sempre dentro dos limites. Devolve os bits crus; o codegen
/// reinterpreta-os como i64 ou f64 conforme o tipo do elemento.
///
/// # Safety
/// `l` tem de apontar para uma `AyList` válida. Um `i` fora de `[0, len)` NÃO lê memória: acende
/// E0502 e devolve 0 (defesa em profundidade — antes lia fora do buffer).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_list_get_raw(l: *const AyList, i: i64) -> i64 {
    if !slot_in_bounds(l, i) {
        set_dyn_error(ERR_INDEX);
        return 0;
    }
    *(*l).buf.add(i as usize)
}

/// `xs.push(v)` — acrescenta o slot de 8 bytes `bits` ao FIM da lista, IN-PLACE no handle.
/// Quando `len == cap`, duplica a capacidade (realloc do buffer; o handle nunca se move, por
/// isso todos os aliases vêem o crescimento). Depois grava o elemento e incrementa `len`.
/// Espelha `xs.borrow_mut().push(v)` do interpretador.
///
/// # Safety
/// `l` tem de apontar para uma `AyList` válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_list_push_raw(l: *mut AyList, bits: i64) {
    let len = (*l).len as usize;
    let cap = (*l).cap as usize;
    if len == cap {
        // duplica a capacidade (cap >= 1 sempre, por isso `cap * 2 >= 2`).
        let new_cap = cap * 2;
        let old = (*l).buf as *mut u8;
        let new_buf = std::alloc::realloc(old, buf_layout(cap), new_cap * 8) as *mut i64;
        if new_buf.is_null() {
            std::process::abort();
        }
        (*l).buf = new_buf;
        (*l).cap = new_cap as i64;
    }
    *(*l).buf.add(len) = bits;
    (*l).len = (len + 1) as i64;
}

// ── Valor dinâmico *tagged* `AyValue` (AEP-0019 Fase 4) ──────────────────────────────
//
// O `AyValue` é a contrapartida nativa do `Value` do interpretador para os nós cujo tipo
// estático é `Dynamic`: um par `{ tag, payload }` de 16 bytes (dois eightbytes), passado por
// valor no código gerado (a ABI System V coloca-o em dois registos). O `tag` discrimina o
// conteúdo; o `payload` guarda os 8 bytes do valor:
//   - escalares (Int/Float/Bool) INLINE (bit-reinterpretados);
//   - Nil sem payload (0);
//   - Str/List o PONTEIRO do objecto refcontado (a `AyStr`/`AyList` existente).
// Boxar um objecto de heap RETÉM-no (+1); `val_release` de um Str/List liberta o payload —
// é o que mantém a disciplina leak-free para os dinâmicos que carregam heap.
//
// As operações `ayize_rt_dyn_*` espelham EXACTAMENTE o `apply_binop` do interpretador
// (`ayize-interp/src/eval.rs`): mesma coerção Int↔Float, mesmos erros (E0501 div0, E0510
// tipo, E0521 overflow), mesma igualdade estrutural de `==`/`!=`. Em erro, acendem o flag
// `DYN_ERROR` (em vez de pânico) e devolvem Nil — o código gerado lê o flag e cai no
// interpretador (JIT) / aborta (AOT), igual ao caminho do overflow.

/// Discriminadores do `AyValue::tag`. Têm de bater com os usados pelo codegen (`llvm.rs`).
pub const TAG_INT: i64 = 0;
pub const TAG_FLOAT: i64 = 1;
pub const TAG_BOOL: i64 = 2;
pub const TAG_NIL: i64 = 3;
pub const TAG_STR: i64 = 4;
pub const TAG_LIST: i64 = 5;
/// Tag de um `Result` (`Ok(v)`/`Err(e)`). O payload é o PONTEIRO de uma célula `AyResult`
/// refcontada (`KIND_RESULT`) que guarda `is_ok` + o `AyValue` interior. Boxar/retain/release
/// de um `Result` retém/liberta essa célula (e o seu payload, recursivamente).
pub const TAG_RESULT: i64 = 6;
/// Tag de um `Map` (`{k: v}`). O payload é o PONTEIRO de um `AyMap` refcontado (`KIND_MAP`).
/// Boxar/retain/release de um Map retém/liberta esse objecto (e os seus pares, recursivamente).
pub const TAG_MAP: i64 = 7;
/// Tag de um `Set` (`set{…}`). O payload é o PONTEIRO de um `AySet` refcontado (`KIND_SET`).
pub const TAG_SET: i64 = 8;
/// Tag de um `Enum` (valor de um tipo-soma, ex.: `Circle(2.0)`/`Empty`). O payload é o PONTEIRO
/// de uma célula `AyEnum` refcontada (`KIND_ENUM`) que guarda `type_id`+`variant_id`+os campos.
/// Boxar/retain/release de um Enum retém/liberta essa célula (e o seu payload, recursivamente).
pub const TAG_ENUM: i64 = 9;
/// Tag de uma `Closure` (função anónima `fn(x) => ...` com ambiente capturado). O payload é o
/// PONTEIRO de uma célula `AyClosure` refcontada (`KIND_CLOSURE`) que guarda o `fn_ptr` da função
/// içada (lambda-lifted) + o ambiente de capturas (`AyValue`s). Boxar/retain/release de uma
/// Closure retém/liberta essa célula (e as suas capturas, recursivamente).
pub const TAG_CLOSURE: i64 = 10;
/// Tag de um `Struct` (instância de um `type` com campos de heap/dinâmicos, ex.: `User { name, age }`).
/// O payload é o PONTEIRO de uma célula `AyStruct` refcontada (`KIND_STRUCT`) que guarda o `type_id`
/// e os N campos (`AyValue`). Espelha `Value::Struct { type_name, fields }` do interpretador (semântica
/// de referência: a célula é partilhada e mutável). Boxar/retain/release de um Struct retém/liberta
/// essa célula (e os seus campos, recursivamente).
pub const TAG_STRUCT: i64 = 11;
/// Tag de um `Object` (handle OPACO da stdlib: Tensor/Var/Gpt/Frame/Regex/Rng/… — AEP-0022 Fase 2).
/// O payload é o PONTEIRO de uma célula `AyObject` refcontada (`KIND_OBJECT`) que guarda um ponteiro
/// opaco + o `drop_fn`. Boxar/retain/release de um Object retém/liberta essa célula; quando a célula
/// chega a refcount 0, o `drop_fn` solta o objecto do interpretador (um dono `Rc`). Aliasar um
/// `AyValue::Object` (store-to-local, pass-as-arg, return) PARTILHA a MESMA célula → o MESMO objecto
/// subjacente (igual ao `Rc::clone` do interpretador); `release` solta exactamente um dono.
pub const TAG_OBJECT: i64 = 12;
/// Tag de um `Tuple` (tuplo imutável de tamanho fixo, ex.: `(stream, peer)`). O payload é o PONTEIRO
/// de uma célula `AyTuple` refcontada (`KIND_TUPLE`) que guarda os N elementos (`AyValue`). Espelha
/// `Value::Tuple(Rc<Vec<Value>>)` do interpretador. Boxar/retain/release de um Tuple retém/liberta
/// essa célula (e os seus elementos, recursivamente). Permite que funções/métodos da stdlib que
/// devolvem tuplos (`TcpListener.accept`, `UdpSocket.recv`, …) atravessem a ponte C-ABI nativa.
pub const TAG_TUPLE: i64 = 13;

/// O valor dinâmico *tagged*. `#[repr(C)]` + dois `i64` = dois eightbytes → passado em dois
/// registos pela ABI System V (e por `inkwell` como um `{i64,i64}` por valor).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AyValue {
    /// Discriminador (`TAG_*`).
    pub tag: i64,
    /// Os 8 bytes do valor: escalar inline (bits de i64/f64/bool) ou ponteiro do objecto.
    pub payload: i64,
}

impl AyValue {
    fn int(n: i64) -> AyValue {
        AyValue { tag: TAG_INT, payload: n }
    }
    fn float(x: f64) -> AyValue {
        AyValue { tag: TAG_FLOAT, payload: x.to_bits() as i64 }
    }
    fn boolean(b: bool) -> AyValue {
        AyValue { tag: TAG_BOOL, payload: i64::from(b) }
    }
    fn nil() -> AyValue {
        AyValue { tag: TAG_NIL, payload: 0 }
    }
    fn as_int(&self) -> i64 {
        self.payload
    }
    fn as_float(&self) -> f64 {
        f64::from_bits(self.payload as u64)
    }
    fn as_bool(&self) -> bool {
        self.payload != 0
    }
    fn as_ptr(&self) -> *mut u8 {
        self.payload as usize as *mut u8
    }
}

// ── Boxing: tipado → AyValue ─────────────────────────────────────────────────────────

/// Embrulha um inteiro num `AyValue` (`Int`). Sem refcount (inline).
#[no_mangle]
pub extern "C" fn ayize_rt_box_int(n: i64) -> AyValue {
    AyValue::int(n)
}
/// Embrulha um float (`Float`).
#[no_mangle]
pub extern "C" fn ayize_rt_box_float(x: f64) -> AyValue {
    AyValue::float(x)
}
/// Embrulha um booleano (recebido como `i8`, 0/1) (`Bool`).
#[no_mangle]
pub extern "C" fn ayize_rt_box_bool(b: i8) -> AyValue {
    AyValue::boolean(b != 0)
}
/// O valor `nil` (`Nil`).
#[no_mangle]
pub extern "C" fn ayize_rt_box_nil() -> AyValue {
    AyValue::nil()
}
/// Embrulha uma `AyStr` (`Str`). RETÉM o objecto (+1): o `AyValue` passa a deter a sua
/// própria referência (libertada por `val_release`). NULL → `Nil` (defensivo).
///
/// # Safety
/// `s` tem de apontar para uma `AyStr` válida (ou ser nulo).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_box_str(s: *mut AyStr) -> AyValue {
    if s.is_null() {
        return AyValue::nil();
    }
    ayize_rt_retain(s as *mut u8);
    AyValue { tag: TAG_STR, payload: s as usize as i64 }
}
/// Embrulha uma célula `AyObject` (`Object`). RETÉM o objecto (+1). NULL → `Nil` (defensivo).
///
/// # Safety
/// `o` tem de apontar para uma `AyObject` válida (ou ser nulo).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_box_object(o: *mut AyObject) -> AyValue {
    if o.is_null() {
        return AyValue::nil();
    }
    ayize_rt_retain(o as *mut u8);
    AyValue { tag: TAG_OBJECT, payload: o as usize as i64 }
}
/// Embrulha uma `AyList` (`List`). RETÉM o objecto (+1).
///
/// # Safety
/// `l` tem de apontar para uma `AyList` válida (ou ser nulo).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_box_list(l: *mut AyList) -> AyValue {
    if l.is_null() {
        return AyValue::nil();
    }
    ayize_rt_retain(l as *mut u8);
    AyValue { tag: TAG_LIST, payload: l as usize as i64 }
}
/// Embrulha um `AyMap` (`Map`). RETÉM o objecto (+1). NULL → `Nil` (defensivo).
///
/// # Safety
/// `m` tem de apontar para um `AyMap` válido (ou ser nulo).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_box_map(m: *mut AyMap) -> AyValue {
    if m.is_null() {
        return AyValue::nil();
    }
    ayize_rt_retain(m as *mut u8);
    AyValue { tag: TAG_MAP, payload: m as usize as i64 }
}
/// Embrulha um `AySet` (`Set`). RETÉM o objecto (+1). NULL → `Nil` (defensivo).
///
/// # Safety
/// `s` tem de apontar para um `AySet` válido (ou ser nulo).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_box_set(s: *mut AySet) -> AyValue {
    if s.is_null() {
        return AyValue::nil();
    }
    ayize_rt_retain(s as *mut u8);
    AyValue { tag: TAG_SET, payload: s as usize as i64 }
}

// ── Unboxing / typecheck ─────────────────────────────────────────────────────────────

/// O tag de um `AyValue` (`TAG_*`). Permite ao código gerado ramificar pelo tipo dinâmico.
#[no_mangle]
pub extern "C" fn ayize_rt_val_tag(v: AyValue) -> i64 {
    v.tag
}

/// Desembrulha um `Int`; tag errado → acende E0510 e devolve 0 (o código gerado abandona).
#[no_mangle]
pub extern "C" fn ayize_rt_unbox_int(v: AyValue) -> i64 {
    if v.tag == TAG_INT {
        v.as_int()
    } else {
        set_dyn_error(ERR_TYPE);
        0
    }
}
/// Desembrulha um `Float` (com coerção Int→Float, como o interpretador ao usar um int onde
/// se espera float). Tag não-numérico → E0510, devolve 0.0.
#[no_mangle]
pub extern "C" fn ayize_rt_unbox_float(v: AyValue) -> f64 {
    match v.tag {
        TAG_FLOAT => v.as_float(),
        TAG_INT => v.as_int() as f64,
        _ => {
            set_dyn_error(ERR_TYPE);
            0.0
        }
    }
}
/// Desembrulha um `Bool` → `i8` (0/1). Tag errado → E0510, devolve 0.
#[no_mangle]
pub extern "C" fn ayize_rt_unbox_bool(v: AyValue) -> i8 {
    if v.tag == TAG_BOOL {
        i8::from(v.as_bool())
    } else {
        set_dyn_error(ERR_TYPE);
        0
    }
}
/// Desembrulha uma `Str` → ponteiro `AyStr`. NÃO transfere posse (é um *borrow*: o `AyValue`
/// mantém a sua +1). Tag errado → E0510, devolve NULL.
#[no_mangle]
pub extern "C" fn ayize_rt_unbox_str(v: AyValue) -> *mut AyStr {
    if v.tag == TAG_STR {
        v.as_ptr() as *mut AyStr
    } else {
        // Tag errado → E0510 + uma string VAZIA (sentinela seguro, NÃO null) — mesmo princípio do
        // `ayize_rt_unbox_list`: evita um deref de null antes da verificação do flag no fim do programa.
        set_dyn_error(ERR_TYPE);
        // SAFETY: cria uma `AyStr` vazia (refcount 1); o chamador trata-a como *borrow* (caminho de erro).
        unsafe { ayize_rt_str_from(b"".as_ptr(), 0) }
    }
}
/// Confere `v` com os retornos que ficaram por conferir numa cadeia de chamadas em cauda (AEP-0059): um bit
/// por tipo, `int` 1, `float` 2 (aceita `int`), `bool` 4, `string` 8. Se algum não servir → E0510, como os
/// `ayize_rt_unbox_*`.
#[no_mangle]
pub extern "C" fn ayize_rt_check_owed(v: AyValue, owed: i64) {
    let ok = match v.tag {
        TAG_INT => 1 | 2,
        TAG_FLOAT => 2,
        TAG_BOOL => 4,
        TAG_STR => 8,
        _ => 0,
    };
    if owed & !ok != 0 {
        set_dyn_error(ERR_TYPE);
    }
}
/// Desembrulha uma `List` → ponteiro `AyList` (*borrow*). Tag errado → E0510 + uma lista VAZIA
/// (sentinela seguro, NÃO null): o modelo do backend é "acende o flag, devolve sentinela seguro,
/// aborta no fim do programa" — um null faria os acessores (`dyn_list_len`/`get`) derefenciar null e
/// segfaultar antes de o flag ser verificado (ex.: um callback de HOF que falha → a ponte devolve
/// nil → desboxe-para-lista). A sentinela vaza uma lista vazia, mas só no caminho de erro (o
/// programa aborta a seguir → o SO recupera). Tudo o que itera/mede uma lista tolera-a (len 0).
#[no_mangle]
pub extern "C" fn ayize_rt_unbox_list(v: AyValue) -> *mut AyList {
    if v.tag == TAG_LIST {
        v.as_ptr() as *mut AyList
    } else {
        set_dyn_error(ERR_TYPE);
        // SAFETY: aloca uma `AyList` dinâmica vazia (refcount 1); o chamador trata-a como *borrow*.
        unsafe { ayize_rt_dyn_list_new(0) }
    }
}

// ── Refcount de AyValue ──────────────────────────────────────────────────────────────

/// `true` se um `AyValue` com este `tag` carrega um ponteiro de objecto refcontado no payload.
fn tag_is_heap(tag: i64) -> bool {
    matches!(
        tag,
        TAG_STR | TAG_LIST | TAG_RESULT | TAG_MAP | TAG_SET | TAG_ENUM | TAG_CLOSURE | TAG_STRUCT
            | TAG_OBJECT | TAG_TUPLE
    )
}

/// Retém o payload de heap de um `AyValue` (`Str`/`List`/`Result`); no-op para escalares/Nil.
///
/// # Safety
/// Se `v.tag` for um tag de heap, `v.payload` tem de ser o ponteiro de um objecto refcontado VIVO
/// (ou nulo). Um `AyValue` forjado com um tag de heap e um payload arbitrário é UB — por isso a
/// função é `unsafe` (antes era `extern "C" fn` "segura" a desreferenciar um ponteiro cru).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_val_retain(v: AyValue) {
    if tag_is_heap(v.tag) {
        ayize_rt_retain(v.as_ptr());
    }
}
/// Liberta o payload de heap de um `AyValue` (`Str`/`List`/`Result`); no-op para escalares/Nil.
///
/// # Safety
/// Como `ayize_rt_val_retain`; além disso o chamador tem de deter a referência que está a largar.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_val_release(v: AyValue) {
    if tag_is_heap(v.tag) {
        ayize_rt_release(v.as_ptr());
    }
}

// ── Helpers de coerção (espelham `apply_binop` do interpretador) ──────────────────────

/// Lê os bytes UTF-8 de uma `AyStr` num `&str` (para as ops de string dinâmicas).
///
/// # Safety
/// `s` tem de apontar para uma `AyStr` válida.
unsafe fn ay_str_as_str<'a>(s: *const AyStr) -> &'a str {
    let bytes = std::slice::from_raw_parts(str_bytes_ptr(s), (*s).len);
    std::str::from_utf8_unchecked(bytes)
}

/// `Display` de um `AyValue`, IDÊNTICO ao `value::display` do interpretador (incl. listas
/// `[a, b]`, `nil`, floats com `.0`). Usado por `dyn_to_str`/`dyn_print`.
///
/// # Safety
/// Os payloads de heap (`Str`/`List`) têm de apontar para objectos válidos.
unsafe fn ay_display(v: AyValue) -> String {
    ay_display_at(v, false)
}

/// Como [`ay_display`]; `nested` diz se `v` está dentro de outro valor (um `Frame` é uma tabela no topo
/// e uma linha numa lista).
unsafe fn ay_display_at(v: AyValue, nested: bool) -> String {
    match v.tag {
        TAG_INT => v.as_int().to_string(),
        TAG_FLOAT => {
            let x = v.as_float();
            if x.is_finite() && x.fract() == 0.0 {
                format!("{x:.1}")
            } else {
                x.to_string()
            }
        }
        TAG_BOOL => v.as_bool().to_string(),
        TAG_NIL => "nil".to_string(),
        TAG_STR => ay_str_as_str(v.as_ptr() as *const AyStr).to_string(),
        TAG_LIST => {
            // Uma lista dinâmica (`KIND_DYNLIST`) tem elementos AyValue (2 slots cada); uma
            // lista escalar (`KIND_LIST`) tem i64/f64 crus. Distinguimos pelo `kind`.
            let l = v.as_ptr() as *mut AyList;
            if (*l).header.kind == KIND_DYNLIST {
                let n = ayize_rt_dyn_list_len(l);
                let parts: Vec<String> =
                    (0..n).map(|i| ay_display_at(ayize_rt_dyn_list_get(l, i), true)).collect();
                format!("[{}]", parts.join(", "))
            } else {
                // lista escalar embrulhada como dinâmica (raro nesta fatia): mostra os i64.
                let n = (*l).len;
                let parts: Vec<String> =
                    (0..n).map(|i| ayize_rt_list_get_raw(l, i).to_string()).collect();
                format!("[{}]", parts.join(", "))
            }
        }
        TAG_RESULT => {
            // `Ok(<display do interior>)` / `Err(<...>)`, idêntico a `value::display` do interp.
            let r = v.as_ptr() as *const AyResult;
            let inner = ay_display_at((*r).payload, true);
            if (*r).is_ok != 0 {
                format!("Ok({inner})")
            } else {
                format!("Err({inner})")
            }
        }
        TAG_MAP => {
            // `{k: v, ...}` por ordem de inserção, idêntico a `value::display` do interpretador.
            let m = v.as_ptr() as *const AyMap;
            let n = ayize_rt_map_len(m);
            let parts: Vec<String> = (0..n)
                .map(|i| {
                    let k = ay_str_as_str(map_key_at(m, i));
                    let val = ay_display_at(map_val_at(m, i), true);
                    format!("{k}: {val}")
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        TAG_SET => {
            // `set{e1, e2, ...}` por ordem de inserção, idêntico a `value::display`.
            let s = v.as_ptr() as *const AySet;
            let n = ayize_rt_set_len(s);
            let parts: Vec<String> = (0..n).map(|i| ay_display_at(set_elem_at(s, i), true)).collect();
            format!("set{{{}}}", parts.join(", "))
        }
        TAG_ENUM => {
            // `Variant` (nulária) ou `Variant(c1, c2, ...)`, idêntico a `value::display` do
            // interpretador. O nome da variante vem do registo (`ayize_rt_enum_register`),
            // indexado por (type_id, variant_id) — o runtime só guarda ids; os nomes são
            // injetados pelo codegen no arranque do `main`.
            let e = v.as_ptr() as *const AyEnum;
            let name = enum_variant_name((*e).type_id, (*e).variant_id);
            let n = enum_nfields(e);
            if n == 0 {
                name
            } else {
                let parts: Vec<String> =
                    (0..n).map(|i| ay_display_at(enum_field_at(e, i), true)).collect();
                format!("{name}({})", parts.join(", "))
            }
        }
        TAG_STRUCT => {
            // `T { a: 1, name: "x" }` — IDÊNTICO ao `value::display` do interpretador: o nome do
            // tipo, depois os campos por ordem ALFABÉTICA do nome (o interpretador ordena as chaves
            // do `HashMap` para uma saída determinística). Os nomes (do tipo e dos campos) vêm do
            // registo (`ayize_rt_struct_register`), indexado por `type_id`; o runtime só guarda ids.
            let s = v.as_ptr() as *const AyStruct;
            let n = struct_nfields(s);
            let type_name = struct_type_name((*s).type_id);
            // pares (nome-do-campo, valor) na ordem de declaração; depois ordena por nome.
            let mut parts: Vec<(String, String)> = (0..n)
                .map(|i| (struct_field_name((*s).type_id, i), ay_display_at(struct_field_at(s, i), true)))
                .collect();
            parts.sort_by(|a, b| a.0.cmp(&b.0));
            let body: Vec<String> = parts.iter().map(|(k, val)| format!("{k}: {val}")).collect();
            format!("{type_name} {{ {} }}", body.join(", "))
        }
        TAG_TUPLE => {
            // `(e1, e2, ...)` — IDÊNTICO ao `value::display` do interpretador para um `Tuple`.
            let t = v.as_ptr() as *const AyTuple;
            let n = tuple_nelems(t);
            let parts: Vec<String> = (0..n).map(|i| ay_display_at(tuple_elem_at(t, i), true)).collect();
            format!("({})", parts.join(", "))
        }
        // `<fn>` — IDÊNTICO ao `value::display` do interpretador para uma `Closure` (o `print`
        // usa `display`, que devolve `<fn>`; o `Display` directo daria `<closure>`, mas esse
        // caminho não é o usado por `print`).
        TAG_CLOSURE => "<fn>".to_string(),
        // Object (handle opaco): o `ayize-rt` não conhece o tipo concreto (Tensor/Frame/…) nem o
        // `Display` do interpretador (`<Tensor>`). A ponte (`ayize-rt-std`) regista um callback
        // `OBJECT_DISPLAY` no arranque (`ayize_rt_set_object_display`) que reconstrói o `&Value` e
        // devolve `value::display`. Sem callback registado (não devia acontecer quando há Objects),
        // cai num `<object>` genérico defensivo.
        TAG_OBJECT => {
            let f = OBJECT_DISPLAY.load(Ordering::Relaxed);
            if f.is_null() {
                "<object>".to_string()
            } else {
                // SAFETY: `f` foi registado por `ayize_rt_set_object_display` com a assinatura certa.
                let cb: unsafe extern "C" fn(AyValue, bool) -> *mut AyStr = std::mem::transmute(f);
                let s = cb(v, nested);
                if s.is_null() {
                    "<object>".to_string()
                } else {
                    let out = ay_str_as_str(s).to_string();
                    ayize_rt_release(s as *mut u8); // a ponte deu-nos +1; largamo-la
                    out
                }
            }
        }
        _ => "nil".to_string(),
    }
}

/// Callback de `Display` de um `Object` opaco, registado pela ponte (`ayize-rt-std`) no arranque.
/// O `ayize-rt` é agnóstico ao `Value`, por isso delega o `Display` (`<Tensor>`, etc.) à ponte, que
/// reconstrói o `&Value` a partir do ponteiro opaco e devolve `value::display` numa `AyStr` (+1, que
/// o `ay_display` larga). Um `AtomicPtr` evita dependência de ciclo entre os crates. `Relaxed` chega
/// (registado uma vez no arranque, single-thread). `null` = não registado → `<object>` defensivo.
static OBJECT_DISPLAY: std::sync::atomic::AtomicPtr<()> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Regista o callback de `Display` de Objects (chamado pela ponte no arranque do `main`). `f` recebe
/// um `AyValue::Object` e se ele está dentro de outro valor, e devolve uma `AyStr` (+1) com o
/// `value::display` (ou `display_nested`) do objecto.
///
/// # Safety
/// `f` tem de ter a assinatura `unsafe extern "C" fn(AyValue, bool) -> *mut AyStr` e devolver uma `AyStr` válida
/// (+1) ou NULL.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_object_display(f: unsafe extern "C" fn(AyValue, bool) -> *mut AyStr) {
    OBJECT_DISPLAY.store(f as *mut (), Ordering::Relaxed);
}

/// Callback dos operadores binários com um `Object`, registado pela ponte como o [`OBJECT_DISPLAY`]:
/// só ela sabe comparar dois `bytes` ou somar dois tensores.
static OBJECT_BINOP: std::sync::atomic::AtomicPtr<()> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// O tipo do callback de [`ayize_rt_set_object_binop`].
pub type ObjectBinop = unsafe extern "C" fn(i64, AyValue, AyValue) -> AyValue;

/// Os códigos de operador do callback: 0–5 são os de `dyn_arith`, estes as comparações.
pub const OBJ_EQ: i64 = 6;
/// Ver [`OBJ_EQ`]. As ordens são `OBJ_ORDER + which`, com o `which` de `dyn_order` (`<`, `<=`, `>`, `>=`).
pub const OBJ_ORDER: i64 = 7;

/// Regista o callback dos operadores sobre Objects. `f` recebe o código do operador e os operandos
/// (emprestados), e devolve o resultado (+1); em erro, acende o flag dinâmico e devolve Nil.
#[no_mangle]
pub extern "C" fn ayize_rt_set_object_binop(f: ObjectBinop) {
    OBJECT_BINOP.store(f as *mut (), Ordering::Relaxed);
}

/// Aplica o operador pelo callback; sem ele registado, E0510.
///
/// # Safety
/// Os payloads de heap têm de ser válidos.
unsafe fn object_binop(op: i64, a: AyValue, b: AyValue) -> AyValue {
    let f = OBJECT_BINOP.load(Ordering::Relaxed);
    if f.is_null() {
        set_dyn_error(ERR_TYPE);
        return AyValue::nil();
    }
    // SAFETY: só `ayize_rt_set_object_binop` escreve aqui, com esta assinatura.
    let cb: ObjectBinop = std::mem::transmute(f);
    cb(op, a, b)
}

// ── Ops aritméticas/comparação dinâmicas (espelham `apply_binop`) ─────────────────────

/// Soma o operador `op` (0=Add,1=Sub,2=Mul,3=Div,4=Mod,5=Pow) entre dois `AyValue` numéricos,
/// com a MESMA coerção Int↔Float e os MESMOS erros do interpretador. Tipos não-numéricos →
/// `+` entre strings concatena; o resto → E0510.
unsafe fn dyn_arith(op: i64, a: AyValue, b: AyValue) -> AyValue {
    match (a.tag, b.tag) {
        (TAG_INT, TAG_INT) => dyn_int_arith(op, a.as_int(), b.as_int()),
        (TAG_FLOAT, TAG_FLOAT) => dyn_float_arith(op, a.as_float(), b.as_float()),
        (TAG_INT, TAG_FLOAT) => dyn_float_arith(op, a.as_int() as f64, b.as_float()),
        (TAG_FLOAT, TAG_INT) => dyn_float_arith(op, a.as_float(), b.as_int() as f64),
        // strings: só `+` concatena (como `str_binop`); o resto é E0510.
        (TAG_STR, TAG_STR) if op == 0 => {
            let s = ayize_rt_str_concat(a.as_ptr() as *const AyStr, b.as_ptr() as *const AyStr);
            // `box_str` retém; depois larga a referência do `concat` (+1) → o AyValue fica +1.
            let v = ayize_rt_box_str(s);
            ayize_rt_release(s as *mut u8);
            v
        }
        // `xs + ys`: uma lista nova, que partilha os elementos.
        (TAG_LIST, TAG_LIST) if op == 0 => {
            let out = ayize_rt_dyn_list_new(0);
            for l in [a, b] {
                let l = l.as_ptr() as *const AyList;
                for i in 0..ayize_rt_dyn_list_len(l) {
                    ayize_rt_dyn_list_push(out, ayize_rt_dyn_list_get(l, i));
                }
            }
            AyValue { tag: TAG_LIST, payload: out as usize as i64 }
        }
        (TAG_OBJECT, _) | (_, TAG_OBJECT) => object_binop(op, a, b),
        _ => {
            set_dyn_error(ERR_TYPE);
            AyValue::nil()
        }
    }
}

fn dyn_int_arith(op: i64, a: i64, b: i64) -> AyValue {
    let checked = match op {
        0 => a.checked_add(b),
        1 => a.checked_sub(b),
        2 => a.checked_mul(b),
        3 => {
            if b == 0 {
                set_dyn_error(ERR_DIV0);
                return AyValue::nil();
            }
            a.checked_div(b)
        }
        4 => {
            if b == 0 {
                set_dyn_error(ERR_DIV0);
                return AyValue::nil();
            }
            a.checked_rem(b)
        }
        5 => {
            if b < 0 {
                // expoente inteiro negativo: o interpretador dá E0512; aqui reportamos a classe
                // de tipo/operação inválida (E0510) — o JIT cai no interpretador, que dá o
                // código/mensagem exactos. (Em AOT aborta — comportamento observável igual.)
                set_dyn_error(ERR_TYPE);
                return AyValue::nil();
            }
            u32::try_from(b).ok().and_then(|e| a.checked_pow(e))
        }
        _ => None,
    };
    match checked {
        Some(n) => AyValue::int(n),
        None => {
            set_dyn_error(ERR_OVERFLOW);
            AyValue::nil()
        }
    }
}

fn dyn_float_arith(op: i64, a: f64, b: f64) -> AyValue {
    match op {
        0 => AyValue::float(a + b),
        1 => AyValue::float(a - b),
        2 => AyValue::float(a * b),
        3 => AyValue::float(a / b), // IEEE-754 (±inf/NaN), como o interpretador
        5 => AyValue::float(a.powf(b)),
        // `%` de floats não está definido no subset do interpretador → E0510.
        _ => {
            set_dyn_error(ERR_TYPE);
            AyValue::nil()
        }
    }
}

/// `a + b` dinâmico (`apply_binop` Add). Coerção e erros idênticos ao interpretador.
///
/// # Safety
/// Os payloads de heap têm de ser válidos.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_add(a: AyValue, b: AyValue) -> AyValue {
    dyn_arith(0, a, b)
}
/// `a - b` dinâmico.
/// # Safety
/// Idem.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_sub(a: AyValue, b: AyValue) -> AyValue {
    dyn_arith(1, a, b)
}
/// `a * b` dinâmico.
/// # Safety
/// Idem.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_mul(a: AyValue, b: AyValue) -> AyValue {
    dyn_arith(2, a, b)
}
/// `a / b` dinâmico (int → E0501 em /0; float → IEEE).
/// # Safety
/// Idem.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_div(a: AyValue, b: AyValue) -> AyValue {
    dyn_arith(3, a, b)
}
/// `a % b` dinâmico (int → E0501 em %0; float → E0510).
/// # Safety
/// Idem.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_mod(a: AyValue, b: AyValue) -> AyValue {
    dyn_arith(4, a, b)
}
/// `a ** b` dinâmico.
/// # Safety
/// Idem.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_pow(a: AyValue, b: AyValue) -> AyValue {
    dyn_arith(5, a, b)
}

/// Igualdade ESTRUTURAL de dois `AyValue` — espelha `Value::eq` do interpretador: numéricos
/// comparam por valor (com coerção Int/Float), strings byte-a-byte, listas elemento-a-elemento,
/// nil==nil; tipos diferentes ⇒ não-iguais (NÃO é erro, como `==`/`!=` do interpretador).
///
/// # Safety
/// Os payloads de heap têm de ser válidos.
unsafe fn dyn_equal(a: AyValue, b: AyValue) -> bool {
    match (a.tag, b.tag) {
        (TAG_INT, TAG_INT) => a.as_int() == b.as_int(),
        (TAG_FLOAT, TAG_FLOAT) => a.as_float() == b.as_float(),
        (TAG_INT, TAG_FLOAT) => (a.as_int() as f64) == b.as_float(),
        (TAG_FLOAT, TAG_INT) => a.as_float() == (b.as_int() as f64),
        (TAG_BOOL, TAG_BOOL) => a.as_bool() == b.as_bool(),
        (TAG_NIL, TAG_NIL) => true,
        (TAG_STR, TAG_STR) => {
            ayize_rt_str_eq(a.as_ptr() as *const AyStr, b.as_ptr() as *const AyStr) != 0
        }
        (TAG_LIST, TAG_LIST) => {
            let la = a.as_ptr() as *const AyList;
            let lb = b.as_ptr() as *const AyList;
            if (*la).len != (*lb).len {
                return false;
            }
            let dyn_a = (*la).header.kind == KIND_DYNLIST;
            let dyn_b = (*lb).header.kind == KIND_DYNLIST;
            for i in 0..(*la).len {
                if dyn_a && dyn_b {
                    // ambas dinâmicas (elementos `AyValue`): comparação estrutural recursiva.
                    if !dyn_equal(ayize_rt_dyn_list_get(la, i), ayize_rt_dyn_list_get(lb, i)) {
                        return false;
                    }
                } else if !dyn_a && !dyn_b {
                    // ambas escalares (`KIND_LIST`, i64/f64 crus de 8 bytes): comparação por bits.
                    // Dentro do subset, duas listas escalares só aparecem com o MESMO tipo de
                    // elemento (ex.: dois campos `[int]`), por isso comparar os bits basta.
                    if ayize_rt_list_get_raw(la, i) != ayize_rt_list_get_raw(lb, i) {
                        return false;
                    }
                } else {
                    // layouts diferentes (uma escalar, outra dinâmica) → não-iguais.
                    return false;
                }
            }
            true
        }
        // Mapas iguais = mesmos pares na MESMA ordem (Vec<(String, Value)> do interpretador).
        (TAG_MAP, TAG_MAP) => {
            let ma = a.as_ptr() as *const AyMap;
            let mb = b.as_ptr() as *const AyMap;
            let n = ayize_rt_map_len(ma);
            if n != ayize_rt_map_len(mb) {
                return false;
            }
            for i in 0..n {
                if ayize_rt_str_eq(map_key_at(ma, i), map_key_at(mb, i)) == 0 {
                    return false;
                }
                if !dyn_equal(map_val_at(ma, i), map_val_at(mb, i)) {
                    return false;
                }
            }
            true
        }
        // Conjuntos iguais = mesmos elementos, SEM ordem (como o interpretador).
        (TAG_SET, TAG_SET) => {
            let sa = a.as_ptr() as *const AySet;
            let sb = b.as_ptr() as *const AySet;
            let n = ayize_rt_set_len(sa);
            if n != ayize_rt_set_len(sb) {
                return false;
            }
            for i in 0..n {
                if ayize_rt_set_contains(sb, set_elem_at(sa, i)) == 0 {
                    return false;
                }
            }
            true
        }
        // Enums iguais = mesmo type_id + variant_id + payloads iguais (recursivo), espelhando o
        // `PartialEq` do interpretador (`enum_name == && variant == && payload ==`). Como o
        // `type_id` identifica o enum 1-para-1 com o nome, comparar ids equivale a comparar nomes.
        (TAG_ENUM, TAG_ENUM) => {
            let ea = a.as_ptr() as *const AyEnum;
            let eb = b.as_ptr() as *const AyEnum;
            if (*ea).type_id != (*eb).type_id || (*ea).variant_id != (*eb).variant_id {
                return false;
            }
            let n = enum_nfields(ea);
            if n != enum_nfields(eb) {
                return false;
            }
            for i in 0..n {
                if !dyn_equal(enum_field_at(ea, i), enum_field_at(eb, i)) {
                    return false;
                }
            }
            true
        }
        // Structs iguais = mesmo type_id + campos iguais (recursivo), espelhando o `PartialEq` do
        // interpretador (`type_name == && fields ==`). O `type_id` identifica o tipo 1-para-1 com o
        // nome; comparar campos na ORDEM de declaração equivale a comparar os mapas (ambos têm as
        // MESMAS chaves nessa ordem para o mesmo tipo).
        (TAG_STRUCT, TAG_STRUCT) => {
            let sa = a.as_ptr() as *const AyStruct;
            let sb = b.as_ptr() as *const AyStruct;
            if (*sa).type_id != (*sb).type_id {
                return false;
            }
            let n = struct_nfields(sa);
            if n != struct_nfields(sb) {
                return false;
            }
            for i in 0..n {
                if !dyn_equal(struct_field_at(sa, i), struct_field_at(sb, i)) {
                    return false;
                }
            }
            true
        }
        // Tuplos iguais = mesmo nº de elementos + elementos iguais por posição (recursivo),
        // espelhando o `PartialEq` do interpretador (`Tuple(a) == Tuple(b)` ⇔ `a == b`).
        (TAG_TUPLE, TAG_TUPLE) => {
            let ta = a.as_ptr() as *const AyTuple;
            let tb = b.as_ptr() as *const AyTuple;
            let n = tuple_nelems(ta);
            if n != tuple_nelems(tb) {
                return false;
            }
            for i in 0..n {
                if !dyn_equal(tuple_elem_at(ta, i), tuple_elem_at(tb, i)) {
                    return false;
                }
            }
            true
        }
        (TAG_OBJECT, TAG_OBJECT) => {
            let r = object_binop(OBJ_EQ, a, b);
            r.tag == TAG_BOOL && r.as_bool()
        }
        _ => false,
    }
}

/// `a == b` dinâmico → `i8` (0/1). Igualdade estrutural; tipos diferentes ⇒ 0 (não erro).
///
/// # Safety
/// Os payloads de heap têm de ser válidos.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_eq(a: AyValue, b: AyValue) -> i8 {
    if a.tag == TAG_OBJECT || b.tag == TAG_OBJECT {
        return only_bool(object_binop(OBJ_EQ, a, b));
    }
    i8::from(dyn_equal(a, b))
}

/// O resultado de uma comparação com um objecto. Uma `Column` dá uma coluna, que não cabe aqui: só chega
/// a este caminho se o compilador não soube que o era. É E0510, e não um `false` calado.
unsafe fn only_bool(r: AyValue) -> i8 {
    if r.tag != TAG_BOOL {
        ayize_rt_val_release(r);
        set_dyn_error(ERR_TYPE);
        return 0;
    }
    i8::from(r.as_bool())
}
/// `a != b` dinâmico → `i8`.
/// # Safety
/// Idem.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_ne(a: AyValue, b: AyValue) -> i8 {
    i8::from(ayize_rt_dyn_eq(a, b) == 0)
}

/// Ordenação dinâmica (`< <= > >=`): entre numéricos (com coerção) ou entre strings (por
/// ponto de código, a ordem dos bytes UTF-8), como o interpretador. O resto dá E0510. `which`: 0=Lt,1=Le,2=Gt,3=Ge.
unsafe fn dyn_order(which: i64, a: AyValue, b: AyValue) -> i8 {
    let ord: Option<std::cmp::Ordering> = match (a.tag, b.tag) {
        (TAG_INT, TAG_INT) => Some(a.as_int().cmp(&b.as_int())),
        (TAG_FLOAT, TAG_FLOAT) => a.as_float().partial_cmp(&b.as_float()),
        (TAG_INT, TAG_FLOAT) => (a.as_int() as f64).partial_cmp(&b.as_float()),
        (TAG_FLOAT, TAG_INT) => a.as_float().partial_cmp(&(b.as_int() as f64)),
        (TAG_STR, TAG_STR) => {
            Some(ay_str_as_str(a.as_ptr() as *const AyStr).cmp(ay_str_as_str(b.as_ptr() as *const AyStr)))
        }
        (TAG_OBJECT, _) | (_, TAG_OBJECT) => {
            return only_bool(object_binop(OBJ_ORDER + which, a, b));
        }
        _ => {
            set_dyn_error(ERR_TYPE);
            return 0;
        }
    };
    let Some(ord) = ord else {
        // NaN: comparações dão `false` (IEEE), como o interpretador (`a < b` com NaN é false).
        return 0;
    };
    use std::cmp::Ordering::*;
    let r = match which {
        0 => ord == Less,
        1 => ord == Less || ord == Equal,
        2 => ord == Greater,
        3 => ord == Greater || ord == Equal,
        _ => false,
    };
    i8::from(r)
}

/// `a < b` dinâmico → `i8`.
/// # Safety
/// Os payloads de heap têm de ser válidos.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_lt(a: AyValue, b: AyValue) -> i8 {
    dyn_order(0, a, b)
}
/// `a <= b` dinâmico → `i8`.
/// # Safety
/// Idem.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_le(a: AyValue, b: AyValue) -> i8 {
    dyn_order(1, a, b)
}
/// `a > b` dinâmico → `i8`.
/// # Safety
/// Idem.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_gt(a: AyValue, b: AyValue) -> i8 {
    dyn_order(2, a, b)
}
/// `a >= b` dinâmico → `i8`.
/// # Safety
/// Idem.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_ge(a: AyValue, b: AyValue) -> i8 {
    dyn_order(3, a, b)
}

/// `a && b` dinâmico EAGER (sem curto-circuito — o curto-circuito é feito no MIR/codegen;
/// estas são o fallback eager). Ambos têm de ser `Bool` (E0510 caso contrário), como
/// `bool_binop` do interpretador.
///
/// # Safety
/// FFI; sem deref de ponteiros.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_and(a: AyValue, b: AyValue) -> AyValue {
    match (a.tag, b.tag) {
        (TAG_BOOL, TAG_BOOL) => AyValue::boolean(a.as_bool() && b.as_bool()),
        _ => {
            set_dyn_error(ERR_TYPE);
            AyValue::nil()
        }
    }
}
/// `a || b` dinâmico EAGER.
/// # Safety
/// Idem.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_or(a: AyValue, b: AyValue) -> AyValue {
    match (a.tag, b.tag) {
        (TAG_BOOL, TAG_BOOL) => AyValue::boolean(a.as_bool() || b.as_bool()),
        _ => {
            set_dyn_error(ERR_TYPE);
            AyValue::nil()
        }
    }
}
/// `!a` dinâmico. `a` tem de ser `Bool` (E0510 caso contrário, como `apply_unop`).
/// # Safety
/// FFI; sem deref de ponteiros.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_not(a: AyValue) -> AyValue {
    if a.tag == TAG_BOOL {
        AyValue::boolean(!a.as_bool())
    } else {
        set_dyn_error(ERR_TYPE);
        AyValue::nil()
    }
}

/// Negação aritmética `-a` dinâmica: int (verificado, E0521 em i64::MIN) / float; outro → E0510.
/// # Safety
/// FFI; sem deref de ponteiros.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_neg(a: AyValue) -> AyValue {
    match a.tag {
        TAG_INT => match a.as_int().checked_neg() {
            Some(n) => AyValue::int(n),
            None => {
                set_dyn_error(ERR_OVERFLOW);
                AyValue::nil()
            }
        },
        TAG_FLOAT => AyValue::float(-a.as_float()),
        _ => {
            set_dyn_error(ERR_TYPE);
            AyValue::nil()
        }
    }
}

/// Veracidade de um `AyValue` para uma condição (`if`/`while`) → `i8` (0/1). A Ayize é
/// ESTRITA: só `Bool` é uma condição válida (ver `eval_cond`, E0505 caso contrário). Um
/// não-bool acende E0510 (a classe de tipo/operação inválida — o JIT cai no interpretador, que
/// reporta o E0505 exacto) e devolve 0.
///
/// # Safety
/// FFI; sem deref de ponteiros.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_truthy(v: AyValue) -> i8 {
    if v.tag == TAG_BOOL {
        i8::from(v.as_bool())
    } else {
        set_dyn_error(ERR_TYPE);
        0
    }
}

/// `print(v)` para um valor dinâmico: `Display` (com `\n`), idêntico ao interpretador.
///
/// Se o flag de erro dinâmico JÁ disparou (uma op anterior falhou — ex.: um type-error que
/// produziu `Nil`), NÃO imprime: o programa vai cair no fallback/abort e o interpretador
/// reportará o erro a partir do início, por isso emitir aqui o valor de erro (`nil`)
/// poluiria o stdout com uma linha que o interpretador não emite. Espelha a semântica
/// observável: ou o JIT corre limpo (e imprime), ou um erro dispara e o caminho de erro toma
/// conta — sem saída parcial divergente.
///
/// # Safety
/// Os payloads de heap têm de ser válidos.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_print(v: AyValue) {
    if ayize_rt_dyn_error() != 0 {
        return;
    }
    write_line(ay_display(v).as_bytes());
}

/// `${v}` / conversão de um valor dinâmico para uma `AyStr` nova (refcount = 1), `Display`
/// idêntico ao interpretador. O chamador detém a +1 (liberta com `release`).
///
/// # Safety
/// Os payloads de heap têm de ser válidos.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_to_str(v: AyValue) -> *mut AyStr {
    ay_str_from_rust(&ay_display(v))
}

// ── Listas DINÂMICAS (elementos AyValue) ─────────────────────────────────────────────
//
// Uma `List(Dynamic)` reutiliza a `AyList` (handle+buffer), mas cada elemento é um `AyValue`
// de 16 bytes → ocupa DOIS slots de 8 bytes consecutivos (slot 2i = tag, slot 2i+1 = payload).
// Por isso o `len`/`cap` da `AyList` contam SLOTS (= 2× nº de elementos). As funções abaixo
// fazem a conversão índice→slot e tratam o refcount dos elementos de heap. O `release` da
// `AyList` (em `ayize_rt_release`) liberta o buffer escalar mas NÃO os payloads de heap dos
// elementos — por isso o `release` recursivo dos elementos dinâmicos é feito por
// `ayize_rt_dyn_list_clear` ANTES de libertar o handle (ver a integração no codegen e o
// `KIND_DYNLIST`). Para distinguir uma lista escalar de uma dinâmica no `release`, marcamos
// as dinâmicas com `KIND_DYNLIST`.

/// `kind` de uma lista DINÂMICA (elementos AyValue). O `release` usa-o para libertar
/// recursivamente os payloads de heap dos elementos antes de libertar handle+buffer.
pub const KIND_DYNLIST: i64 = 2;

/// Cria uma `AyList` para `n` elementos DINÂMICOS (2 slots cada). refcount = 1, marcada
/// `KIND_DYNLIST`. Os slots ficam por inicializar — o codegen faz `dyn_list_set` de cada um.
///
/// # Safety
/// FFI; `n >= 0`.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_list_new(n: i64) -> *mut AyList {
    let elems = if n < 0 { 0 } else { n as usize };
    let slots = elems * 2;
    let l = ayize_rt_list_new(slots as i64, 0);
    (*l).header.kind = KIND_DYNLIST;
    if (*l).cap < 2 {
        // `list_new(0)` aloca só 1 slot (8 bytes), mas um `AyValue` ocupa 2 (tag + payload). Garante
        // capacidade para um elemento inteiro e inicializa-a a Nil — nunca há slots por inicializar
        // nem um elemento "meio-alocado" (antes, `xs[0]` numa lista vazia lia/escrevia 8 bytes fora).
        let old = (*l).buf as *mut u8;
        let nb = std::alloc::realloc(old, buf_layout((*l).cap as usize), 2 * 8) as *mut i64;
        if nb.is_null() {
            std::process::abort();
        }
        (*l).buf = nb;
        (*l).cap = 2;
        *nb = TAG_NIL;
        *nb.add(1) = 0;
    }
    l
}

/// `true` se o ELEMENTO dinâmico `i` (slots `2i` e `2i+1`) está dentro de `len` e de `cap`.
///
/// # Safety
/// `l` tem de apontar para uma `AyList` dinâmica válida.
unsafe fn dyn_elem_in_bounds(l: *const AyList, i: i64) -> bool {
    i >= 0 && i < (*l).len / 2 && 2 * i + 1 < (*l).cap
}

/// O número de ELEMENTOS de uma lista dinâmica (`len` em slots / 2).
///
/// # Safety
/// `l` tem de apontar para uma `AyList` dinâmica válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_list_len(l: *const AyList) -> i64 {
    (*l).len / 2
}

/// Lê o elemento `i` (um `AyValue`) de uma lista dinâmica. NÃO retém (é um *borrow*; o codegen
/// retém se precisar de o guardar). Sem verificação de limites (o codegen verifica in-line).
///
/// # Safety
/// `l` válida com `len > 2*i+1`.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_list_get(l: *const AyList, i: i64) -> AyValue {
    if !dyn_elem_in_bounds(l, i) {
        // índice inválido: NUNCA toca na memória (nem no slot 0) — E0502 + Nil.
        set_dyn_error(ERR_INDEX);
        return AyValue::nil();
    }
    let i = i as usize;
    AyValue { tag: *(*l).buf.add(2 * i), payload: *(*l).buf.add(2 * i + 1) }
}

/// Escreve os 2 slots crus do elemento `i` (sem refcount). Só com `dyn_elem_in_bounds(l, i)`.
///
/// # Safety
/// `l` válida e `i` dentro dos limites (verificado pelo chamador).
unsafe fn dyn_slot_write(l: *mut AyList, i: i64, v: AyValue) {
    let i = i as usize;
    *(*l).buf.add(2 * i) = v.tag;
    *(*l).buf.add(2 * i + 1) = v.payload;
}

/// Escreve o elemento `i` de uma lista dinâmica (na construção de um literal). RETÉM o payload
/// de heap do novo valor (a lista passa a detê-lo). NÃO liberta o valor anterior (assume um
/// slot ainda não inicializado — uso de construção). Para reescrita (`xs[i] = v`) usa
/// `ayize_rt_dyn_list_set` (que liberta o antigo).
///
/// # Safety
/// `l` válida com `len > 2*i+1`.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_list_init(l: *mut AyList, i: i64, v: AyValue) {
    if !dyn_elem_in_bounds(l, i) {
        set_dyn_error(ERR_INDEX);
        return;
    }
    ayize_rt_val_retain(v);
    dyn_slot_write(l, i, v);
}

/// `xs[i] = v` numa lista dinâmica: liberta o valor ANTIGO do slot e retém o novo (semântica
/// de reatribuição, leak-free).
///
/// # Safety
/// `l` válida com `len > 2*i+1`.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_list_set(l: *mut AyList, i: i64, v: AyValue) {
    if !dyn_elem_in_bounds(l, i) {
        // índice inválido: não escreve, não liberta nada (antes libertava o "antigo" do slot 0 —
        // que podia ser um valor já devolvido por `pop` → use-after-free/double-free).
        set_dyn_error(ERR_INDEX);
        return;
    }
    let old = ayize_rt_dyn_list_get(l, i);
    ayize_rt_val_retain(v);
    dyn_slot_write(l, i, v);
    ayize_rt_val_release(old);
}

/// `xs.push(v)` numa lista dinâmica: empurra os 2 slots do `AyValue` (tag, payload) e RETÉM o
/// payload de heap. Espelha `xs.borrow_mut().push(v)`.
///
/// # Safety
/// `l` tem de apontar para uma `AyList` dinâmica válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_list_push(l: *mut AyList, v: AyValue) {
    ayize_rt_val_retain(v);
    ayize_rt_list_push_raw(l, v.tag);
    ayize_rt_list_push_raw(l, v.payload);
}

/// `xs.pop()` numa lista dinâmica: remove o ÚLTIMO elemento (2 slots) e DEVOLVE-O ao chamador.
/// Lista vazia → `Nil` (suave, == interpretador). Disciplina de refcount: o elemento detinha +1
/// (de `push`/`init`); ao encurtar `len` a lista deixa de o referenciar e a posse desse +1
/// TRANSFERE-SE para o chamador (sem `retain` nem `release` — apenas movimento). Espelha
/// `xs.borrow_mut().pop().unwrap_or(Nil)`.
///
/// # Safety
/// `l` tem de apontar para uma `AyList` dinâmica válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_list_pop(l: *mut AyList) -> AyValue {
    if (*l).len < 2 {
        return ayize_rt_box_nil();
    }
    let last = (*l).len / 2 - 1;
    let v = ayize_rt_dyn_list_get(l, last); // (tag, payload) — borrow
    // Apaga o slot (Nil): a posse passou ao chamador, por isso a lista não pode guardar uma cópia
    // do ponteiro (defesa em profundidade contra um release posterior do mesmo slot).
    dyn_slot_write(l, last, AyValue::nil());
    (*l).len -= 2; // a lista deixa de deter os 2 slots; o +1 do elemento passa ao chamador
    v
}

/// Converte uma lista ESCALAR (`KIND_LIST`, slots i64/f64 crus) numa lista DINÂMICA NOVA
/// (`KIND_DYNLIST`, elementos `AyValue`), boxando cada slot como `Int` (se `elem_is_float == 0`)
/// ou `Float` (se `!= 0`). Necessária para a ponte da stdlib (AEP-0022): uma lista escalar não
/// guarda o tipo do elemento por-slot, por isso o lowering, que SABE o tipo estático do elemento,
/// chama isto antes de boxar a lista para `ayize_rt_call`, dando à ponte uma lista *tagged* que
/// ela consegue marshallar sem ambiguidade. Devolve uma `AyList` dinâmica nova (refcount = 1, dono).
///
/// # Safety
/// `l` tem de apontar para uma `AyList` ESCALAR válida (`KIND_LIST`).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_scalar_list_to_dyn(l: *const AyList, elem_is_float: i8) -> *mut AyList {
    let n = (*l).len;
    let out = ayize_rt_dyn_list_new(n);
    for i in 0..n {
        let bits = ayize_rt_list_get_raw(l, i);
        let v = if elem_is_float != 0 {
            AyValue { tag: TAG_FLOAT, payload: bits }
        } else {
            AyValue { tag: TAG_INT, payload: bits }
        };
        ayize_rt_dyn_list_init(out, i, v);
    }
    out
}

/// Liberta recursivamente os payloads de heap de TODOS os elementos de uma lista dinâmica.
/// Chamada pelo `ayize_rt_release` quando uma lista `KIND_DYNLIST` chega a refcount 0, ANTES de
/// libertar handle+buffer — para não vazar os Str/List que os elementos detinham.
///
/// # Safety
/// `l` tem de apontar para uma `AyList` dinâmica válida.
unsafe fn dyn_list_release_elems(l: *mut AyList, work: &mut Vec<*mut u8>) {
    let n = ayize_rt_dyn_list_len(l);
    for i in 0..n {
        push_child(work, ayize_rt_dyn_list_get(l, i));
    }
}

// ── Mapas e conjuntos (AEP-0019 Fase 4) ──────────────────────────────────────────────
//
// Um `AyMap` é a contrapartida nativa de `Value::Map(Rc<RefCell<Vec<(String, Value)>>>)`: um
// vector de pares `(chave, valor)` com ORDEM DE INSERÇÃO preservada (NÃO é uma hash-table). A
// chave é uma `*mut AyStr` refcontada (string), o valor um `AyValue`. Um `AySet` é a
// contrapartida de `Value::Set(Rc<RefCell<Vec<Value>>>)`: um vector de `AyValue` únicos (por
// `dyn_eq`), também por ordem de inserção. Ambos são objectos de heap refcontados (`KIND_MAP`/
// `KIND_SET`) cujo "payload" é um `*mut Vec<…>` (um `Box<Vec>` Rust, alocado à parte): o handle
// de tamanho fixo nunca se move (preserva o aliasing `Rc<RefCell>`), e crescer só toca no Vec.
// O `release` a 0 liberta PRIMEIRO o conteúdo (chaves+valores / elementos, recursivo) e depois
// o handle. Boxados num `AyValue` (`TAG_MAP`/`TAG_SET`) são valores dinâmicos de 1ª classe.

/// Um par chave→valor de um `AyMap`. A chave é uma `AyStr` refcontada (o mapa detém +1); o
/// valor é um `AyValue` (o mapa detém o seu payload de heap, +1).
struct MapEntry {
    key: *mut AyStr,
    val: AyValue,
}

/// Um mapa com ordem de inserção (chaves string → valores `AyValue`). Handle de tamanho fixo +
/// um `Vec` de pares numa alocação à parte (`Box<Vec<MapEntry>>`), para que crescer não mova o
/// handle (aliasing partilhado, como `Rc<RefCell<Vec>>`).
#[repr(C)]
pub struct AyMap {
    pub header: AyHeader,
    entries: *mut Vec<MapEntry>,
}

/// Um conjunto com ordem de inserção (elementos `AyValue` únicos por `dyn_eq`). Mesmo desenho
/// handle+Vec do `AyMap`.
#[repr(C)]
pub struct AySet {
    pub header: AyHeader,
    elems: *mut Vec<AyValue>,
}

/// Cria um `AyMap` vazio (refcount = 1). O codegen insere os pares do literal a seguir com
/// `ayize_rt_map_insert` (que aplica a regra de chave-repetida: a última prevalece, mantendo a
/// posição original — como `Expr::Map` do interpretador).
///
/// # Safety
/// FFI; sem deref de input não confiável.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_map_new() -> *mut AyMap {
    let p = alloc(Layout::new::<AyMap>()) as *mut AyMap;
    if p.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_MAP;
    (*p).entries = Box::into_raw(Box::new(Vec::new()));
    LIVE.fetch_add(1, Ordering::Relaxed);
    p
}

/// O nº de pares de um mapa (`.len()` → int). Espelha `m.borrow().len()`.
///
/// # Safety
/// `m` tem de apontar para um `AyMap` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_map_len(m: *const AyMap) -> i64 {
    (*(*m).entries).len() as i64
}

/// A chave (`*AyStr`) do par `i` (ordem de inserção) — *borrow*, não retém.
///
/// # Safety
/// `m` válido com `i < len`.
unsafe fn map_key_at(m: *const AyMap, i: i64) -> *const AyStr {
    let entries = &*(*m).entries;
    entries[i as usize].key
}
/// O valor (`AyValue`) do par `i` — *borrow*, não retém.
///
/// # Safety
/// `m` válido com `i < len`.
unsafe fn map_val_at(m: *const AyMap, i: i64) -> AyValue {
    let entries = &*(*m).entries;
    entries[i as usize].val
}

/// A chave do par `i` como `AyValue` `Str` (RETÉM — para `keys()`/iteração do `for`). NULL se OOB.
///
/// # Safety
/// `m` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_map_key_at(m: *const AyMap, i: i64) -> AyValue {
    if i < 0 || i >= ayize_rt_map_len(m) {
        return AyValue::nil();
    }
    ayize_rt_box_str(map_key_at(m, i) as *mut AyStr)
}

/// O valor (`AyValue`) do par `i` (ordem de inserção), como acessor PÚBLICO para a ponte
/// `ayize-rt-std` marshallar `AyValue` Map → `Value::Map` (AEP-0022). NÃO retém (é um *borrow*:
/// a ponte lê e converte, sem guardar a referência). Nil se OOB.
///
/// # Safety
/// `m` tem de apontar para um `AyMap` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_map_val_at(m: *const AyMap, i: i64) -> AyValue {
    if i < 0 || i >= ayize_rt_map_len(m) {
        return AyValue::nil();
    }
    map_val_at(m, i)
}

/// `m[k] = v` / inserção de literal: se a chave já existir, ATUALIZA no lugar (mantém a posição);
/// senão acrescenta ao fim. RETÉM a chave (`AyStr`) e o payload de heap do valor; ao atualizar,
/// liberta o valor antigo. Espelha a regra de chave-repetida do interpretador (`Expr::Map`/
/// index-assign). `key` é uma `*AyStr` *borrow* (esta função retém a sua própria cópia).
///
/// # Safety
/// `m` válido; `key` aponta para uma `AyStr` válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_map_insert(m: *mut AyMap, key: *mut AyStr, v: AyValue) {
    let entries = &mut *(*m).entries;
    for e in entries.iter_mut() {
        if ayize_rt_str_eq(e.key, key) != 0 {
            // atualiza no lugar: liberta o valor antigo, retém o novo.
            ayize_rt_val_retain(v);
            ayize_rt_val_release(e.val);
            e.val = v;
            return;
        }
    }
    // chave nova: retém chave + valor e acrescenta ao fim.
    ayize_rt_retain(key as *mut u8);
    ayize_rt_val_retain(v);
    entries.push(MapEntry { key, val: v });
}

/// `m[k]` — leitura por chave. Se a chave existir, devolve o valor (RETÉM — temporário-dono); se
/// não, acende E0553 (chave em falta, como o interpretador) e devolve Nil.
///
/// # Safety
/// `m` válido; `key` aponta para uma `AyStr` válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_map_get(m: *const AyMap, key: *mut AyStr) -> AyValue {
    let entries = &*(*m).entries;
    for e in entries.iter() {
        if ayize_rt_str_eq(e.key, key) != 0 {
            ayize_rt_val_retain(e.val);
            return e.val;
        }
    }
    set_dyn_error(ERR_KEY);
    AyValue::nil()
}

/// `m.get(k)` / `k in m` suave: devolve o valor (RETÉM) ou Nil se ausente — SEM erro.
///
/// # Safety
/// `m` válido; `key` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_map_get_or_nil(m: *const AyMap, key: *mut AyStr) -> AyValue {
    let entries = &*(*m).entries;
    for e in entries.iter() {
        if ayize_rt_str_eq(e.key, key) != 0 {
            ayize_rt_val_retain(e.val);
            return e.val;
        }
    }
    AyValue::nil()
}

/// `m.contains(k)` / `m.has(k)` → i8 (0/1). Pertença de uma chave.
///
/// # Safety
/// `m` válido; `key` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_map_contains(m: *const AyMap, key: *mut AyStr) -> i8 {
    let entries = &*(*m).entries;
    i8::from(entries.iter().any(|e| ayize_rt_str_eq(e.key, key) != 0))
}

/// `m.remove(k)` → remove a chave e devolve o valor (RETÉM — temporário-dono), ou Nil se ausente.
/// Liberta a chave (`AyStr`) ao remover. Espelha `map_method` "remove" do interpretador.
///
/// # Safety
/// `m` válido; `key` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_map_remove(m: *mut AyMap, key: *mut AyStr) -> AyValue {
    let entries = &mut *(*m).entries;
    if let Some(pos) = entries.iter().position(|e| ayize_rt_str_eq(e.key, key) != 0) {
        let e = entries.remove(pos);
        ayize_rt_release(e.key as *mut u8); // o mapa larga a chave
        // transfere o valor ao chamador (a posse +1 do mapa passa a ser a sua).
        return e.val;
    }
    AyValue::nil()
}

/// Liberta o conteúdo de um mapa (chaves + valores, recursivo) e depois o `Vec`. Chamada pelo
/// `release` quando o `AyMap` chega a 0.
///
/// # Safety
/// `m` válido.
unsafe fn map_release_contents(m: *mut AyMap, work: &mut Vec<*mut u8>) {
    let boxed = Box::from_raw((*m).entries);
    for e in boxed.iter() {
        work.push(e.key as *mut u8);
        push_child(work, e.val);
    }
    // `boxed` é largado aqui → liberta o buffer do Vec.
}

// ── Conjuntos ────────────────────────────────────────────────────────────────────────

/// Cria um `AySet` vazio (refcount = 1). O codegen acrescenta os elementos do literal com
/// `ayize_rt_set_add` (que deduplica por `dyn_eq`, mantendo a 1ª ocorrência — como `Expr::SetLit`).
///
/// # Safety
/// FFI.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_new() -> *mut AySet {
    let p = alloc(Layout::new::<AySet>()) as *mut AySet;
    if p.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_SET;
    (*p).elems = Box::into_raw(Box::new(Vec::new()));
    LIVE.fetch_add(1, Ordering::Relaxed);
    p
}

/// O nº de elementos de um conjunto (`.len()`).
///
/// # Safety
/// `s` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_len(s: *const AySet) -> i64 {
    (*(*s).elems).len() as i64
}

/// O elemento `i` (ordem de inserção) — *borrow*, não retém.
///
/// # Safety
/// `s` válido com `i < len`.
unsafe fn set_elem_at(s: *const AySet, i: i64) -> AyValue {
    let elems = &*(*s).elems;
    elems[i as usize]
}

/// O elemento `i` como `AyValue` (RETÉM — para `to_list()`/iteração do `for`). Nil se OOB.
///
/// # Safety
/// `s` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_elem_at(s: *const AySet, i: i64) -> AyValue {
    if i < 0 || i >= ayize_rt_set_len(s) {
        return AyValue::nil();
    }
    let v = set_elem_at(s, i);
    ayize_rt_val_retain(v);
    v
}

/// `s.add(x)` / inserção de literal: acrescenta `x` se ainda não existir (por `dyn_eq`),
/// retendo o seu payload de heap; devolve i8 (1 = inserido, 0 = já existia) — como `set_method`
/// "add" do interpretador.
///
/// # Safety
/// `s` válido; o payload de heap de `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_add(s: *mut AySet, v: AyValue) -> i8 {
    let elems = &mut *(*s).elems;
    if elems.iter().any(|e| dyn_equal(*e, v)) {
        return 0;
    }
    ayize_rt_val_retain(v);
    elems.push(v);
    1
}

/// `s.contains(x)` → i8 (0/1). Pertença por `dyn_eq`.
///
/// # Safety
/// `s` válido; payload de `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_contains(s: *const AySet, v: AyValue) -> i8 {
    let elems = &*(*s).elems;
    i8::from(elems.iter().any(|e| dyn_equal(*e, v)))
}

/// `s.remove(x)` → i8 (1 = removido, 0 = ausente). Liberta o elemento ao remover.
///
/// # Safety
/// `s` válido; payload de `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_remove(s: *mut AySet, v: AyValue) -> i8 {
    let elems = &mut *(*s).elems;
    if let Some(pos) = elems.iter().position(|e| dyn_equal(*e, v)) {
        let old = elems.remove(pos);
        ayize_rt_val_release(old);
        1
    } else {
        0
    }
}

/// `s.union(o)` → um NOVO conjunto com os elementos de `s` e depois os de `o` que faltam (ordem
/// de inserção preservada). Espelha `set_method` "union". RETÉM os elementos no novo conjunto.
///
/// # Safety
/// `s` e `o` válidos.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_union(s: *const AySet, o: *const AySet) -> *mut AySet {
    let out = ayize_rt_set_new();
    let ns = ayize_rt_set_len(s);
    for i in 0..ns {
        ayize_rt_set_add(out, set_elem_at(s, i));
    }
    let no = ayize_rt_set_len(o);
    for i in 0..no {
        ayize_rt_set_add(out, set_elem_at(o, i));
    }
    out
}

/// `s.inter(o)` → NOVO conjunto com os elementos de `s` que TAMBÉM estão em `o` (ordem de `s`).
///
/// # Safety
/// `s` e `o` válidos.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_inter(s: *const AySet, o: *const AySet) -> *mut AySet {
    let out = ayize_rt_set_new();
    let ns = ayize_rt_set_len(s);
    for i in 0..ns {
        let e = set_elem_at(s, i);
        if ayize_rt_set_contains(o, e) != 0 {
            ayize_rt_set_add(out, e);
        }
    }
    out
}

/// `s.diff(o)` → NOVO conjunto com os elementos de `s` que NÃO estão em `o` (ordem de `s`).
///
/// # Safety
/// `s` e `o` válidos.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_diff(s: *const AySet, o: *const AySet) -> *mut AySet {
    let out = ayize_rt_set_new();
    let ns = ayize_rt_set_len(s);
    for i in 0..ns {
        let e = set_elem_at(s, i);
        if ayize_rt_set_contains(o, e) == 0 {
            ayize_rt_set_add(out, e);
        }
    }
    out
}

/// `s.to_list()` → uma `AyList` DINÂMICA nova com os elementos do conjunto (ordem de inserção).
///
/// # Safety
/// `s` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_to_list(s: *const AySet) -> *mut AyList {
    let n = ayize_rt_set_len(s);
    let l = ayize_rt_dyn_list_new(n);
    for i in 0..n {
        ayize_rt_dyn_list_init(l, i, set_elem_at(s, i));
    }
    l
}

/// `m.keys()` → `AyList` dinâmica das chaves (Str), por ordem de inserção.
///
/// # Safety
/// `m` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_map_keys(m: *const AyMap) -> *mut AyList {
    let n = ayize_rt_map_len(m);
    let l = ayize_rt_dyn_list_new(n);
    for i in 0..n {
        ayize_rt_dyn_list_init(l, i, ayize_rt_box_str(map_key_at(m, i) as *mut AyStr));
    }
    l
}

/// `m.values()` → `AyList` dinâmica dos valores, por ordem de inserção.
///
/// # Safety
/// `m` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_map_values(m: *const AyMap) -> *mut AyList {
    let n = ayize_rt_map_len(m);
    let l = ayize_rt_dyn_list_new(n);
    for i in 0..n {
        ayize_rt_dyn_list_init(l, i, map_val_at(m, i));
    }
    l
}

/// Liberta o conteúdo de um conjunto (elementos, recursivo) e depois o `Vec`.
///
/// # Safety
/// `s` válido.
unsafe fn set_release_contents(s: *mut AySet, work: &mut Vec<*mut u8>) {
    let boxed = Box::from_raw((*s).elems);
    for e in boxed.iter() {
        push_child(work, *e);
    }
}

// ── Enums (tipos-soma) como AyValue de primeira classe (AEP-0019 Fase 4) ─────────────
//
// Um valor de `enum` é um `AyValue` com `tag == TAG_ENUM` cujo `payload` é o ponteiro de uma
// célula `AyEnum` refcontada (`KIND_ENUM`). Espelha `Value::Enum { enum_name, variant, payload:
// Rc<Vec<Value>> }` do interpretador: a célula guarda o `type_id` (identifica o enum), o
// `variant_id` (identifica a variante DENTRO do enum, pela ordem de declaração) e os campos (um
// `Vec<AyValue>`, alocado à parte como nos mapas/conjuntos). O construtor RETÉM o payload de heap
// de cada campo; `release` a 0 liberta-os recursivamente e depois a célula. Como o runtime só tem
// ids (não nomes), o `Display` recorre a um REGISTO de nomes injetado pelo codegen no arranque do
// `main` (`ayize_rt_enum_register`) — assim o native imprime `Circle(2.0)`/`Empty` byte-a-byte
// igual ao interpretador. A igualdade compara (type_id, variant_id, payloads) — equivalente a
// comparar (enum_name, variant, payload), já que o type_id mapeia 1-para-1 com o nome do enum.

/// Uma célula de um valor de enum: `type_id` + `variant_id` + os campos (payload). O `Vec<AyValue>`
/// vive numa alocação à parte (`Box<Vec>`) — handle de tamanho fixo (como `AyMap`/`AySet`).
#[repr(C)]
pub struct AyEnum {
    pub header: AyHeader,
    /// Índice do enum no registo de enums da MIR (identifica o TIPO, ex.: `Shape`).
    pub type_id: i64,
    /// Índice da variante dentro do enum, pela ordem de declaração (ex.: `Circle`=0, `Rect`=1).
    pub variant_id: i64,
    /// Os campos da variante (`Circle(r)` → `[r]`; `Empty` → `[]`), cada um um `AyValue` que a
    /// célula DETÉM (+1 do payload de heap). Alocação à parte (`Box<Vec>`).
    fields: *mut Vec<AyValue>,
}

/// Nº de campos do payload de uma célula de enum.
///
/// # Safety
/// `e` válido.
unsafe fn enum_nfields(e: *const AyEnum) -> i64 {
    let fields = &*(*e).fields;
    fields.len() as i64
}

/// O campo `i` (um `AyValue`) — *borrow*, não retém.
///
/// # Safety
/// `e` válido com `i < nfields`.
unsafe fn enum_field_at(e: *const AyEnum, i: i64) -> AyValue {
    let fields = &*(*e).fields;
    fields[i as usize]
}

/// Cria um valor de enum vazio (sem campos ainda) com `type_id`/`variant_id`. O codegen acrescenta
/// os campos a seguir com `ayize_rt_enum_set_field` (na construção do literal `Circle(2.0)`).
/// refcount = 1; é um `AyValue` `TAG_ENUM` (dono).
///
/// # Safety
/// FFI; sem deref de input não confiável.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_enum_new(type_id: i64, variant_id: i64, nfields: i64) -> AyValue {
    let p = alloc(Layout::new::<AyEnum>()) as *mut AyEnum;
    if p.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_ENUM;
    (*p).type_id = type_id;
    (*p).variant_id = variant_id;
    let cap = if nfields < 0 { 0 } else { nfields as usize };
    (*p).fields = Box::into_raw(Box::new(Vec::with_capacity(cap)));
    LIVE.fetch_add(1, Ordering::Relaxed);
    AyValue { tag: TAG_ENUM, payload: p as usize as i64 }
}

/// Acrescenta um campo ao payload de uma célula de enum (na ordem de declaração da variante).
/// RETÉM o payload de heap do valor (a célula passa a detê-lo). Tag errado → E0510 (defensivo).
///
/// # Safety
/// `e` tem de ser um `AyValue` `TAG_ENUM` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_enum_set_field(e: AyValue, v: AyValue) {
    if e.tag != TAG_ENUM {
        set_dyn_error(ERR_TYPE);
        return;
    }
    let p = e.as_ptr() as *mut AyEnum;
    ayize_rt_val_retain(v);
    let fields = &mut *(*p).fields;
    fields.push(v);
}

/// O `variant_id` de um valor de enum (para o `match` despachar por variante via switch). Tag
/// errado (não-Enum) → E0510, devolve -1.
///
/// # Safety
/// `v` tem de ser um `AyValue` (se `TAG_ENUM`, com payload `AyEnum` válido).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_enum_variant(v: AyValue) -> i64 {
    if v.tag != TAG_ENUM {
        set_dyn_error(ERR_TYPE);
        return -1;
    }
    let e = v.as_ptr() as *const AyEnum;
    (*e).variant_id
}

/// O `type_id` de um valor de enum. Tag errado → E0510, devolve -1.
///
/// # Safety
/// `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_enum_type(v: AyValue) -> i64 {
    if v.tag != TAG_ENUM {
        set_dyn_error(ERR_TYPE);
        return -1;
    }
    let e = v.as_ptr() as *const AyEnum;
    (*e).type_id
}

/// O campo `i` do payload de um enum como `AyValue` (RETÉM — temporário-dono, sobrevive para lá
/// da vida do enum; o `match` liga-o a uma variável). Tag errado / OOB → E0510, Nil.
///
/// # Safety
/// `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_enum_field(v: AyValue, i: i64) -> AyValue {
    if v.tag != TAG_ENUM {
        set_dyn_error(ERR_TYPE);
        return AyValue::nil();
    }
    let e = v.as_ptr() as *const AyEnum;
    if i < 0 || i >= enum_nfields(e) {
        set_dyn_error(ERR_TYPE);
        return AyValue::nil();
    }
    let f = enum_field_at(e, i);
    ayize_rt_val_retain(f);
    f
}

/// Liberta o conteúdo de um enum (campos, recursivo) e depois o `Vec`.
///
/// # Safety
/// `e` válido.
unsafe fn enum_release_contents(e: *mut AyEnum, work: &mut Vec<*mut u8>) {
    let boxed = Box::from_raw((*e).fields);
    for f in boxed.iter() {
        push_child(work, *f);
    }
}

// O REGISTO de nomes de variantes: `(type_id, variant_id) → nome da variante`. O runtime só
// guarda ids nas células; os nomes (necessários para o `Display` bater com o interpretador) são
// injetados pelo codegen no arranque do `main` via `ayize_rt_enum_register`. Um `Mutex` da `std`
// (sem dependências externas); o registo é só-escrito-uma-vez (no arranque) e depois só-lido.
static ENUM_NAMES: std::sync::Mutex<Vec<(i64, i64, String)>> = std::sync::Mutex::new(Vec::new());

/// Regista o nome de uma variante `(type_id, variant_id)`. Chamado pelo código gerado UMA vez por
/// variante no arranque do `main`, para que `ay_display` possa renderizar `Circle`/`Empty` etc.
/// Idempotente (uma chamada repetida atualiza no lugar). Em AOT, é chamado pelo prólogo do `main`.
///
/// # Safety
/// `name` aponta para `len` bytes UTF-8 válidos (uma string-constante do código gerado).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_enum_register(
    type_id: i64,
    variant_id: i64,
    name: *const u8,
    len: i64,
) {
    let s = if name.is_null() || len <= 0 {
        String::new()
    } else {
        let bytes = std::slice::from_raw_parts(name, len as usize);
        String::from_utf8_lossy(bytes).into_owned()
    };
    let mut reg = ENUM_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = reg.iter_mut().find(|(t, v, _)| *t == type_id && *v == variant_id) {
        slot.2 = s;
    } else {
        reg.push((type_id, variant_id, s));
    }
}

// ── AyTuple ───────────────────────────────────────────────────────────────────────────
// célula `AyTuple` refcontada (`KIND_TUPLE`). Espelha `Value::Tuple(Rc<Vec<Value>>)` do
// interpretador: um tuplo imutável de tamanho fixo com N elementos `AyValue`. Mais simples que
// `AyEnum` (sem `type_id`/`variant_id`): só os elementos, num `Vec<AyValue>` alocado à parte. O
// construtor RETÉM o payload de heap de cada elemento; `release` a 0 liberta-os recursivamente e
// depois a célula. Existe para que tuplos atravessem a ponte C-ABI da stdlib (a marshalling em
// `ayize-rt-std` converte `Value::Tuple` ↔ `AyValue` `TAG_TUPLE`) — ex.: `TcpListener.accept` →
// `(stream, peer)`, `UdpSocket.recv` → `(bytes, from)`.

/// Uma célula de um tuplo: os N elementos (`AyValue`). O `Vec<AyValue>` vive numa alocação à parte
/// (`Box<Vec>`) — handle de tamanho fixo (como `AyEnum`/`AyStruct`).
#[repr(C)]
pub struct AyTuple {
    pub header: AyHeader,
    /// Os elementos do tuplo, cada um um `AyValue` que a célula DETÉM (+1 do payload de heap).
    /// Alocação à parte (`Box<Vec>`).
    elems: *mut Vec<AyValue>,
}

/// Nº de elementos de um tuplo.
///
/// # Safety
/// `t` válido.
unsafe fn tuple_nelems(t: *const AyTuple) -> i64 {
    let elems = &*(*t).elems;
    elems.len() as i64
}

/// O elemento `i` (um `AyValue`) — *borrow*, não retém.
///
/// # Safety
/// `t` válido com `i < nelems`.
unsafe fn tuple_elem_at(t: *const AyTuple, i: i64) -> AyValue {
    let elems = &*(*t).elems;
    elems[i as usize]
}

/// Cria um tuplo vazio (sem elementos ainda) com capacidade `n`. O construtor da ponte acrescenta
/// os elementos a seguir com `ayize_rt_tuple_push`. refcount = 1; é um `AyValue` `TAG_TUPLE` (dono).
///
/// # Safety
/// FFI; sem deref de input não confiável.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_tuple_new(n: i64) -> AyValue {
    let p = alloc(Layout::new::<AyTuple>()) as *mut AyTuple;
    if p.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_TUPLE;
    let cap = if n < 0 { 0 } else { n as usize };
    (*p).elems = Box::into_raw(Box::new(Vec::with_capacity(cap)));
    LIVE.fetch_add(1, Ordering::Relaxed);
    AyValue { tag: TAG_TUPLE, payload: p as usize as i64 }
}

/// Acrescenta um elemento a um tuplo (na ordem). RETÉM o payload de heap do valor (a célula passa a
/// detê-lo). Tag errado → E0510 (defensivo).
///
/// # Safety
/// `t` tem de ser um `AyValue` `TAG_TUPLE` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_tuple_push(t: AyValue, v: AyValue) {
    if t.tag != TAG_TUPLE {
        set_dyn_error(ERR_TYPE);
        return;
    }
    let p = t.as_ptr() as *mut AyTuple;
    ayize_rt_val_retain(v);
    let elems = &mut *(*p).elems;
    elems.push(v);
}

/// O nº de elementos de um `AyValue` tuplo. Tag errado → E0510, devolve -1.
///
/// # Safety
/// `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_tuple_len(v: AyValue) -> i64 {
    if v.tag != TAG_TUPLE {
        set_dyn_error(ERR_TYPE);
        return -1;
    }
    tuple_nelems(v.as_ptr() as *const AyTuple)
}

/// O elemento `i` de um tuplo como `AyValue` (RETÉM — temporário-dono, sobrevive para lá da vida do
/// tuplo; o destructuring liga-o a uma variável). Tag errado / OOB → E0510, Nil. É o caminho do
/// destructuring de um tuplo DINÂMICO que cruzou a ponte (`let (a, b) = listener.accept()`).
///
/// # Safety
/// `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_tuple_get(v: AyValue, i: i64) -> AyValue {
    if v.tag != TAG_TUPLE {
        set_dyn_error(ERR_TYPE);
        return AyValue::nil();
    }
    let t = v.as_ptr() as *const AyTuple;
    if i < 0 || i >= tuple_nelems(t) {
        set_dyn_error(ERR_TYPE);
        return AyValue::nil();
    }
    let e = tuple_elem_at(t, i);
    ayize_rt_val_retain(e);
    e
}

/// Liberta o conteúdo de um tuplo (elementos, recursivo) e depois o `Vec`.
///
/// # Safety
/// `t` válido.
unsafe fn tuple_release_contents(t: *mut AyTuple, work: &mut Vec<*mut u8>) {
    let boxed = Box::from_raw((*t).elems);
    for e in boxed.iter() {
        push_child(work, *e);
    }
}

/// O nome registado da variante `(type_id, variant_id)`; se não houver registo (não devia
/// acontecer com o codegen correto), devolve `Variant#<id>` (defensivo, nunca entra em pânico).
fn enum_variant_name(type_id: i64, variant_id: i64) -> String {
    let reg = ENUM_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    reg.iter()
        .find(|(t, v, _)| *t == type_id && *v == variant_id)
        .map(|(_, _, n)| n.clone())
        .unwrap_or_else(|| format!("Variant#{variant_id}"))
}

// ── Closures (funções anónimas com ambiente capturado) — AEP-0019 Fase 4 ─────────────
//
// Uma `Closure` é um `AyValue` com `tag == TAG_CLOSURE` cujo `payload` é o ponteiro de uma célula
// `AyClosure` refcontada (`KIND_CLOSURE`). Espelha `Value::Closure { params, body, env }` do
// interpretador, mas em forma içada (lambda-lifted): o `body` é uma FUNÇÃO de topo gerada pelo
// codegen (assinatura `fn(env: *AyClosure, args: AyValue...) -> AyValue`), e o `env` é o vector de
// capturas (os valores das variáveis livres no momento da CRIAÇÃO — *snapshot* por valor; ver a
// nota de semântica no AEP). A célula DETÉM cada captura (+1 do payload de heap), libertada por
// `release` recursivamente — disciplina leak-free idêntica a `AyEnum`.

/// Uma célula de closure: o ponteiro da função içada + as capturas (ambiente). O `Vec<AyValue>`
/// vive numa alocação à parte (`Box<Vec>`) — handle de tamanho fixo (como `AyEnum`).
#[repr(C)]
pub struct AyClosure {
    pub header: AyHeader,
    /// O ponteiro da função içada (lambda-lifted). Chamado como
    /// `fn(env: *const AyClosure, args: AyValue...) -> AyValue` pelo código gerado (chamada
    /// indirecta). O runtime guarda-o opaco (`*const ()`); o codegen faz o bitcast para o tipo certo.
    pub fn_ptr: *const (),
    /// As capturas (variáveis livres), cada uma um `AyValue` que a célula DETÉM (+1 do payload de
    /// heap). Alocação à parte (`Box<Vec>`). A ordem é a fixada pela análise de capturas do lowering.
    captures: *mut Vec<AyValue>,
    /// A aridade DECLARADA da lambda (nº de parâmetros), fixada pelo codegen em `ayize_rt_closure_set_arity`.
    /// `-1` = desconhecida (célula construída sem a fixar, ex.: testes do runtime). A ponte usa-a para
    /// rejeitar uma chamada com nº de argumentos errado (E0581) em vez de chamar a ABI errada (UB).
    arity: i64,
    /// O corpo com a convenção das chamadas em cauda (AEP-0059), ou NULL se o programa não a usa. Só o
    /// código gerado o chama; o runtime chama sempre `fn_ptr`.
    body: *const (),
}

/// Cria uma célula de closure com `fn_ptr` e capacidade para `n_captures` capturas (por preencher).
/// O codegen acrescenta cada captura a seguir com `ayize_rt_closure_set_capture` (na ordem da
/// análise). refcount = 1; é um `AyValue` `TAG_CLOSURE` (dono).
///
/// # Safety
/// FFI; `fn_ptr` tem de ser o endereço de uma função içada válida (do código gerado).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_closure_new(fn_ptr: *const (), n_captures: i64) -> AyValue {
    let p = alloc(Layout::new::<AyClosure>()) as *mut AyClosure;
    if p.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_CLOSURE;
    (*p).fn_ptr = fn_ptr;
    let cap = if n_captures < 0 { 0 } else { n_captures as usize };
    (*p).captures = Box::into_raw(Box::new(Vec::with_capacity(cap)));
    (*p).body = std::ptr::null();
    (*p).arity = -1; // desconhecida até o codegen a fixar (ver `ayize_rt_closure_set_arity`)
    LIVE.fetch_add(1, Ordering::Relaxed);
    AyValue { tag: TAG_CLOSURE, payload: p as usize as i64 }
}

/// Fixa a aridade declarada (nº de parâmetros) de uma closure. O codegen chama-a logo após
/// `ayize_rt_closure_new`, com a contagem de parâmetros da lambda içada (sem o `env`). Tag errado →
/// E0510 (defensivo).
///
/// # Safety
/// `v` tem de ser um `AyValue` `TAG_CLOSURE` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_closure_set_arity(v: AyValue, arity: i64) {
    if v.tag != TAG_CLOSURE {
        set_dyn_error(ERR_TYPE);
        return;
    }
    let p = v.as_ptr() as *mut AyClosure;
    (*p).arity = arity;
}

/// A aridade declarada de uma closure (`-1` se desconhecida). A ponte (`ayize-rt-std`) usa-a para
/// validar o nº de argumentos de um callback de HOF antes de invocar (E0581, como o interpretador).
///
/// # Safety
/// `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_closure_arity(v: AyValue) -> i64 {
    if v.tag != TAG_CLOSURE {
        set_dyn_error(ERR_TYPE);
        return -1;
    }
    let p = v.as_ptr() as *const AyClosure;
    (*p).arity
}

/// Acrescenta uma captura ao ambiente de uma closure (na ordem da análise de capturas). RETÉM o
/// payload de heap do valor (a célula passa a detê-lo). Tag errado → E0510 (defensivo).
///
/// # Safety
/// `c` tem de ser um `AyValue` `TAG_CLOSURE` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_closure_set_capture(c: AyValue, v: AyValue) {
    if c.tag != TAG_CLOSURE {
        set_dyn_error(ERR_TYPE);
        return;
    }
    let p = c.as_ptr() as *mut AyClosure;
    ayize_rt_val_retain(v);
    let caps = &mut *(*p).captures;
    caps.push(v);
}

/// O nº de capturas do ambiente de uma closure. Tag errado → E0510, devolve -1. Usado pela ponte
/// (`ayize-rt-std`) para extrair todas as capturas (e marshalá-las → `Value`) ao construir um
/// `NativeClosure` que possa atravessar threads (`parallel.*`).
///
/// # Safety
/// `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_closure_n_captures(v: AyValue) -> i64 {
    if v.tag != TAG_CLOSURE {
        set_dyn_error(ERR_TYPE);
        return -1;
    }
    let c = v.as_ptr() as *const AyClosure;
    let caps = &*(*c).captures;
    caps.len() as i64
}

/// O `fn_ptr` (ponteiro da função içada) de uma closure. Tag errado → E0510, devolve NULL.
///
/// # Safety
/// `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_closure_fn(v: AyValue) -> *const () {
    if v.tag != TAG_CLOSURE {
        set_dyn_error(ERR_TYPE);
        return std::ptr::null();
    }
    let c = v.as_ptr() as *const AyClosure;
    (*c).fn_ptr
}

/// O callback que chama uma closure *estrangeira*, registado pela ponte (ver [`OBJECT_DISPLAY`]).
static FOREIGN_CALL: std::sync::atomic::AtomicPtr<()> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Recebe o `Object` guardado na closure e os argumentos (emprestados); devolve um `AyValue` dono.
pub type ForeignCall = unsafe extern "C" fn(AyValue, *const AyValue, i64) -> AyValue;

/// Regista o [`ForeignCall`].
///
/// # Safety
/// `f` tem de cumprir o contrato de [`ForeignCall`].
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_set_foreign_call(f: ForeignCall) {
    FOREIGN_CALL.store(f as *mut (), Ordering::Relaxed);
}

/// Uma closure cujo código não é do módulo compilado (uma função C do `ffi`): `fn_ptr` nulo e, na
/// única captura, o `Object` que a ponte sabe chamar. RETÉM `obj`.
///
/// # Safety
/// `obj` tem de ser um `AyValue` válido.
pub unsafe fn closure_foreign_new(obj: AyValue) -> AyValue {
    let c = ayize_rt_closure_new(std::ptr::null(), 1);
    ayize_rt_closure_set_capture(c, obj);
    c
}

/// O endereço a chamar directamente para `v(nargs argumentos)`, ou NULL se a chamada tem de passar por
/// [`ayize_rt_closure_call`]: `v` não é uma função, é estrangeira, ou a aridade não bate. Chamar na
/// mesma saltava para NULL, ou lia argumentos que ninguém passou.
///
/// # Safety
/// `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_closure_target(v: AyValue, nargs: i64) -> *const () {
    if v.tag != TAG_CLOSURE {
        return std::ptr::null();
    }
    let c = v.as_ptr() as *const AyClosure;
    if (*c).arity >= 0 && (*c).arity != nargs {
        return std::ptr::null();
    }
    (*c).fn_ptr
}

/// Guarda o corpo que as chamadas em cauda usam (ver `AyClosure::body`).
///
/// # Safety
/// `v` tem de ser um `AyValue` `TAG_CLOSURE` válido, e `body` o corpo da função içada dela.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_closure_set_body(v: AyValue, body: *const ()) {
    if v.tag != TAG_CLOSURE {
        set_dyn_error(ERR_TYPE);
        return;
    }
    (*(v.as_ptr() as *mut AyClosure)).body = body;
}

/// Como [`ayize_rt_closure_target`], mas dá o corpo com a convenção das chamadas em cauda.
///
/// # Safety
/// `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_closure_body(v: AyValue, nargs: i64) -> *const () {
    if ayize_rt_closure_target(v, nargs).is_null() {
        return std::ptr::null();
    }
    (*(v.as_ptr() as *const AyClosure)).body
}

/// A chamada que [`ayize_rt_closure_target`] recusou: chama a função estrangeira, ou acende o erro do
/// interpretador (E0530 não é função, E0581 aridade). Os argumentos vêm por ponteiro porque o LLVM e o
/// Rust não dividem um `AyValue` da mesma maneira quando os registos acabam a meio dele.
///
/// # Safety
/// `args` aponta para `nargs` `AyValue` válidos.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_closure_call(v: AyValue, args: *const AyValue, nargs: i64) -> AyValue {
    if v.tag != TAG_CLOSURE {
        set_dyn_error(530);
        return AyValue::nil();
    }
    let c = v.as_ptr() as *const AyClosure;
    let hook = FOREIGN_CALL.load(Ordering::Relaxed);
    if !(*c).fn_ptr.is_null() || hook.is_null() {
        set_dyn_error(581);
        return AyValue::nil();
    }
    // SAFETY: só `ayize_rt_set_foreign_call` escreve aqui, com este tipo.
    let hook: ForeignCall = std::mem::transmute(hook);
    hook(ayize_rt_closure_capture(v, 0), args, nargs)
}

/// O que o programa mostra quando `main` devolve `v`: `Err` se o programa falhou, `None` se não há nada
/// a imprimir. As mesmas regras do `ayize run`.
///
/// # Safety
/// `v` válido.
pub unsafe fn main_outcome(v: AyValue) -> Result<Option<String>, String> {
    if v.tag == TAG_RESULT && ayize_rt_result_is_ok(v) == 0 {
        return Err(format!("the program exited with an error: {}", ay_display(ayize_rt_result_payload(v))));
    }
    let s = ay_display(v);
    Ok((s != "nil").then_some(s))
}

/// Imprime o resultado de um `main` dinâmico e devolve o código de saída do processo (AOT).
///
/// # Safety
/// `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_main_result(v: AyValue) -> i32 {
    match main_outcome(v) {
        Ok(Some(s)) => write_line(s.as_bytes()),
        Ok(None) => {}
        Err(m) => {
            eprintln!("[E0524] {m}");
            return 1;
        }
    }
    0
}

/// A captura `i` do ambiente de uma closure como `AyValue` — *borrow* (NÃO retém; a célula mantém a
/// sua +1, e a função içada não guarda a captura para lá da sua própria vida). Tag errado / OOB →
/// E0510, Nil. Usada pela função içada para ler as variáveis livres.
///
/// # Safety
/// `v` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_closure_capture(v: AyValue, i: i64) -> AyValue {
    if v.tag != TAG_CLOSURE {
        set_dyn_error(ERR_TYPE);
        return AyValue::nil();
    }
    let c = v.as_ptr() as *const AyClosure;
    let caps = &*(*c).captures;
    if i < 0 || i as usize >= caps.len() {
        set_dyn_error(ERR_TYPE);
        return AyValue::nil();
    }
    caps[i as usize]
}

/// Liberta o conteúdo de uma closure (capturas, recursivo) e depois o `Vec`.
///
/// # Safety
/// `c` válido.
unsafe fn closure_release_contents(c: *mut AyClosure, work: &mut Vec<*mut u8>) {
    let boxed = Box::from_raw((*c).captures);
    for cap in boxed.iter() {
        push_child(work, *cap);
    }
}

// ── Structs com campos de heap/dinâmicos (AEP-0019 Fase 4) ───────────────────────────
//
// Um `Struct` com algum campo NÃO-escalar (string/lista/mapa/conjunto/enum/closure/dinâmico) é um
// `AyValue` com `tag == TAG_STRUCT` cujo `payload` é o ponteiro de uma célula `AyStruct` refcontada
// (`KIND_STRUCT`). Espelha `Value::Struct { type_name, fields: Rc<RefCell<HashMap>> }` do
// interpretador: a célula é PARTILHADA e MUTÁVEL (semântica de referência — `let v = u` partilha a
// célula; `v.f = x` é visto por `u`). Os campos vivem num `Vec<AyValue>` (ordem de DECLARAÇÃO; o
// codegen indexa-os por posição) que a célula DETÉM (+1 do payload de heap de cada um), libertado
// por `release` recursivamente — disciplina leak-free idêntica a `AyEnum`.
//
// Os structs com TODOS os campos escalares continuam no CAMINHO RÁPIDO (agregado numa `alloca`,
// sem refcount) — ver `StructMake`/`StructGet`/`StructSet` no codegen. Esta célula é só para o
// caso geral (campos de heap), em que um agregado por valor não conseguiria reter/libertar.

/// Uma célula de struct: o `type_id` (índice no registo de structs da MIR) + os campos por ordem de
/// declaração, cada um um `AyValue` que a célula DETÉM. O `Vec<AyValue>` vive numa alocação à parte
/// (`Box<Vec>`) — handle de tamanho fixo (como `AyEnum`/`AyClosure`).
#[repr(C)]
pub struct AyStruct {
    pub header: AyHeader,
    /// Índice do struct no registo de structs da MIR (identifica o TIPO, ex.: `User`).
    pub type_id: i64,
    /// Os campos por ordem de DECLARAÇÃO, cada um um `AyValue` que a célula DETÉM (+1 do payload de
    /// heap). Alocação à parte (`Box<Vec>`). O codegen indexa-os por posição (a posição do campo na
    /// declaração do `type`).
    fields: *mut Vec<AyValue>,
}

/// Nº de campos de uma célula de struct.
///
/// # Safety
/// `s` válido.
unsafe fn struct_nfields(s: *const AyStruct) -> i64 {
    let fields = &*(*s).fields;
    fields.len() as i64
}

/// O campo `i` (um `AyValue`) — *borrow*, não retém.
///
/// # Safety
/// `s` válido com `i < nfields`.
unsafe fn struct_field_at(s: *const AyStruct, i: i64) -> AyValue {
    let fields = &*(*s).fields;
    fields[i as usize]
}

/// Cria um valor de struct vazio (sem campos ainda) com `type_id` e capacidade para `nfields`. O
/// codegen acrescenta cada campo a seguir com `ayize_rt_struct_set_field` (na ordem de declaração).
/// refcount = 1; é um `AyValue` `TAG_STRUCT` (dono).
///
/// # Safety
/// FFI; sem deref de input não confiável.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_struct_new(type_id: i64, nfields: i64) -> AyValue {
    let p = alloc(Layout::new::<AyStruct>()) as *mut AyStruct;
    if p.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_STRUCT;
    (*p).type_id = type_id;
    let cap = if nfields < 0 { 0 } else { nfields as usize };
    (*p).fields = Box::into_raw(Box::new(Vec::with_capacity(cap)));
    LIVE.fetch_add(1, Ordering::Relaxed);
    AyValue { tag: TAG_STRUCT, payload: p as usize as i64 }
}

/// Acrescenta um campo ao struct (na ordem de declaração). Usado na CONSTRUÇÃO do literal (depois
/// de `ayize_rt_struct_new`). RETÉM o payload de heap do valor (a célula passa a detê-lo). Tag
/// errado → E0510 (defensivo).
///
/// # Safety
/// `s` tem de ser um `AyValue` `TAG_STRUCT` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_struct_set_field(s: AyValue, v: AyValue) {
    if s.tag != TAG_STRUCT {
        set_dyn_error(ERR_TYPE);
        return;
    }
    let p = s.as_ptr() as *mut AyStruct;
    ayize_rt_val_retain(v);
    let fields = &mut *(*p).fields;
    fields.push(v);
}

/// MUTA o campo `i` de um struct in-place (`s.f = v`) — semântica de referência: todos os aliases
/// vêem a mudança (a célula é partilhada). Liberta o valor ANTIGO (recursivo) e RETÉM o novo, como o
/// `*slot = v` do interpretador a substituir um valor num `Rc<RefCell<HashMap>>`. Tag errado / OOB →
/// E0510 (defensivo).
///
/// # Safety
/// `s` tem de ser um `AyValue` `TAG_STRUCT` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_struct_set_at(s: AyValue, i: i64, v: AyValue) {
    if s.tag != TAG_STRUCT {
        set_dyn_error(ERR_TYPE);
        return;
    }
    let p = s.as_ptr() as *mut AyStruct;
    let fields = &mut *(*p).fields;
    if i < 0 || i as usize >= fields.len() {
        set_dyn_error(ERR_TYPE);
        return;
    }
    ayize_rt_val_retain(v);
    let old = fields[i as usize];
    fields[i as usize] = v;
    ayize_rt_val_release(old);
}

/// O campo `i` de um struct como `AyValue` (RETÉM — o leitor fica dono de uma +1, sobrevive para lá
/// da vida do struct/borrow). Tag errado / OOB → E0510, Nil.
///
/// # Safety
/// `s` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_struct_field(s: AyValue, i: i64) -> AyValue {
    if s.tag != TAG_STRUCT {
        set_dyn_error(ERR_TYPE);
        return AyValue::nil();
    }
    let p = s.as_ptr() as *const AyStruct;
    if i < 0 || i >= struct_nfields(p) {
        set_dyn_error(ERR_TYPE);
        return AyValue::nil();
    }
    let f = struct_field_at(p, i);
    ayize_rt_val_retain(f);
    f
}

/// Liberta o conteúdo de um struct (campos, recursivo) e depois o `Vec`.
///
/// # Safety
/// `s` válido.
unsafe fn struct_release_contents(s: *mut AyStruct, work: &mut Vec<*mut u8>) {
    let boxed = Box::from_raw((*s).fields);
    for f in boxed.iter() {
        push_child(work, *f);
    }
}

// O REGISTO de nomes de structs: `type_id → (nome-do-tipo, [nomes-dos-campos por ordem de
// declaração])`. O runtime só guarda o `type_id` na célula; os nomes (necessários para o `Display`
// bater com o interpretador) são injetados pelo codegen no arranque do `main` via
// `ayize_rt_struct_register`. Um `Mutex` da `std` (sem dependências externas); só-escrito-uma-vez
// (no arranque) e depois só-lido.
static STRUCT_NAMES: std::sync::Mutex<Vec<(i64, String, Vec<String>)>> =
    std::sync::Mutex::new(Vec::new());

/// Regista o nome do tipo e os nomes dos campos (por ordem de declaração) de um struct `type_id`.
/// Chamado pelo código gerado UMA vez por struct no arranque do `main`, para que `ay_display` possa
/// renderizar `User { age: 30, name: "Ana" }`. Idempotente (uma chamada repetida atualiza no lugar).
///
/// `field_names` aponta para `nfields` pares `(ptr, len)` consecutivos (um `[ {*const u8, i64} ]`),
/// cada um descrevendo o nome UTF-8 de um campo. (Um único ponteiro para um array plano evita uma
/// variádica na ABI; o codegen monta o array como uma global.)
///
/// # Safety
/// `type_name` aponta para `type_len` bytes UTF-8 válidos; `field_names` aponta para `nfields`
/// estruturas `{*const u8, i64}` válidas (strings-constantes do código gerado).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_struct_register(
    type_id: i64,
    type_name: *const u8,
    type_len: i64,
    nfields: i64,
    field_names: *const FieldName,
) {
    let tname = read_c_str(type_name, type_len);
    let n = if nfields < 0 { 0 } else { nfields as usize };
    let mut fnames = Vec::with_capacity(n);
    for i in 0..n {
        let fn_entry = &*field_names.add(i);
        fnames.push(read_c_str(fn_entry.ptr, fn_entry.len));
    }
    let mut reg = STRUCT_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = reg.iter_mut().find(|(t, _, _)| *t == type_id) {
        slot.1 = tname;
        slot.2 = fnames;
    } else {
        reg.push((type_id, tname, fnames));
    }
}

/// Um par `(ptr, len)` de um nome de campo, na ABI de `ayize_rt_struct_register`.
#[repr(C)]
pub struct FieldName {
    pub ptr: *const u8,
    pub len: i64,
}

/// Lê uma string-constante `(ptr, len)` do código gerado para uma `String` Rust.
///
/// # Safety
/// `ptr` aponta para `len` bytes UTF-8 válidos (ou `len <= 0`).
unsafe fn read_c_str(ptr: *const u8, len: i64) -> String {
    if ptr.is_null() || len <= 0 {
        String::new()
    } else {
        let bytes = std::slice::from_raw_parts(ptr, len as usize);
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// O nome registado do tipo de struct `type_id`; sem registo, `Struct#<id>` (defensivo).
fn struct_type_name(type_id: i64) -> String {
    let reg = STRUCT_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    reg.iter()
        .find(|(t, _, _)| *t == type_id)
        .map(|(_, n, _)| n.clone())
        .unwrap_or_else(|| format!("Struct#{type_id}"))
}

/// O nome registado do campo `field_idx` (por ordem de declaração) do struct `type_id`; sem
/// registo, `f<idx>` (defensivo).
fn struct_field_name(type_id: i64, field_idx: i64) -> String {
    let reg = STRUCT_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    reg.iter()
        .find(|(t, _, _)| *t == type_id)
        .and_then(|(_, _, fs)| fs.get(field_idx as usize).cloned())
        .unwrap_or_else(|| format!("f{field_idx}"))
}

/// O índice (por ordem de declaração) do campo chamado `name` no struct `type_id`, segundo o registo
/// de nomes (`ayize_rt_struct_register`). `None` se o struct não tem esse campo — o que o chamador
/// traduz no MESMO erro do interpretador (E0541). Espelha o `fields.get(name)` do interpretador.
fn struct_field_index(type_id: i64, name: &str) -> Option<i64> {
    let reg = STRUCT_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    reg.iter()
        .find(|(t, _, _)| *t == type_id)
        .and_then(|(_, _, fs)| fs.iter().position(|f| f == name))
        .map(|i| i as i64)
}

/// Acesso a um campo POR NOME num valor DINÂMICO (`s.f` onde `s` é um `AyValue` — ex.: uma variável
/// capturada numa closure, ou um struct que flui como `Dynamic`). Se `v` é um struct, procura o
/// campo `name` no registo do seu tipo e devolve o `AyValue` do campo, RETIDO (o leitor fica dono de
/// uma +1, sobrevive para lá da vida do struct/borrow — como `ayize_rt_struct_field`). Se `v` não é
/// um struct → E0540; se o campo não existe → E0541 (os MESMOS códigos do interpretador). Espelha o
/// braço `Expr::Field` do interpretador (`eval.rs`).
///
/// `name`/`len` descrevem o nome do campo (string-constante UTF-8 do código gerado).
///
/// # Safety
/// FFI; `name` aponta para `len` bytes UTF-8 válidos (ou `len <= 0`).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_field(v: AyValue, name: *const u8, len: i64) -> AyValue {
    if v.tag != TAG_STRUCT {
        set_dyn_error(ERR_FIELD_ON_NONSTRUCT);
        return AyValue::nil();
    }
    let p = v.as_ptr() as *const AyStruct;
    let fname = read_c_str(name, len);
    match struct_field_index((*p).type_id, &fname) {
        Some(i) if i >= 0 && i < struct_nfields(p) => {
            let f = struct_field_at(p, i);
            ayize_rt_val_retain(f);
            f
        }
        _ => {
            set_dyn_error(ERR_NO_FIELD);
            AyValue::nil()
        }
    }
}

/// Atribuição a um campo POR NOME num valor DINÂMICO (`s.f = newval` onde `s` é um `AyValue`).
/// Semântica de referência: muta a célula partilhada in-place (todos os aliases vêem a mudança).
/// Liberta o valor ANTIGO (recursivo) e RETÉM o novo, como o `*slot = v` do interpretador. Se `s`
/// não é struct → E0540; campo inexistente → E0541 (os MESMOS códigos do interpretador). É um efeito
/// (não devolve valor).
///
/// # Safety
/// FFI; `name` aponta para `len` bytes UTF-8 válidos (ou `len <= 0`).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_dyn_set_field(
    s: AyValue,
    name: *const u8,
    len: i64,
    newval: AyValue,
) {
    if s.tag != TAG_STRUCT {
        set_dyn_error(ERR_FIELD_ON_NONSTRUCT);
        return;
    }
    let p = s.as_ptr() as *mut AyStruct;
    let fname = read_c_str(name, len);
    match struct_field_index((*p).type_id, &fname) {
        Some(i) if i >= 0 && (i as usize) < (*(*p).fields).len() => {
            ayize_rt_val_retain(newval);
            let fields = &mut *(*p).fields;
            let old = fields[i as usize];
            fields[i as usize] = newval;
            ayize_rt_val_release(old);
        }
        _ => set_dyn_error(ERR_NO_FIELD),
    }
}

// ── Result (Ok/Err) como AyValue de primeira classe (AEP-0019 Fase 4) ────────────────
//
// Um `Result` é um `AyValue` com `tag == TAG_RESULT` cujo `payload` é o ponteiro de uma célula
// `AyResult` refcontada (`KIND_RESULT`). Espelha `Value::Result(bool, Rc<Value>)`: o construtor
// RETÉM nada do payload escalar, mas RETÉM o payload de heap (Str/List/Result aninhado) — a
// célula passa a deter a sua própria referência (libertada por `release`). Isto mantém a
// disciplina leak-free e permite Result a viver em listas / fluir como `Dynamic`.

/// Cria um `AyValue` Result (`Ok` se `is_ok != 0`, senão `Err`) que detém `payload`. RETÉM o
/// payload de heap (a célula passa a deter +1). refcount da célula = 1.
unsafe fn make_result(is_ok: bool, payload: AyValue) -> AyValue {
    let layout = Layout::new::<AyResult>();
    let p = alloc(layout) as *mut AyResult;
    if p.is_null() {
        std::process::abort();
    }
    (*p).header.refcount = 1;
    (*p).header.kind = KIND_RESULT;
    (*p).is_ok = i64::from(is_ok);
    // A célula DETÉM o payload: retém o seu heap (no-op para escalares/Nil).
    ayize_rt_val_retain(payload);
    (*p).payload = payload;
    LIVE.fetch_add(1, Ordering::Relaxed);
    AyValue { tag: TAG_RESULT, payload: p as usize as i64 }
}

/// `Ok(v)` — constrói um Result `Ok` que detém `v`. Espelha `Value::Result(true, Rc::new(v))`.
///
/// # Safety
/// O payload de heap de `v` (se houver) tem de ser válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_result_ok(v: AyValue) -> AyValue {
    make_result(true, v)
}

/// `Err(e)` — constrói um Result `Err` que detém `e`. Espelha `Value::Result(false, Rc::new(e))`.
///
/// # Safety
/// O payload de heap de `e` (se houver) tem de ser válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_result_err(v: AyValue) -> AyValue {
    make_result(false, v)
}

/// `r.is_ok()` → `i8` (1 = `Ok`, 0 = `Err`). Tag errado (não-Result) → E0510, devolve 0.
///
/// # Safety
/// Se `v` for um Result, o seu payload tem de ser uma célula `AyResult` válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_result_is_ok(v: AyValue) -> i8 {
    if v.tag != TAG_RESULT {
        set_dyn_error(ERR_TYPE);
        return 0;
    }
    let r = v.as_ptr() as *const AyResult;
    i8::from((*r).is_ok != 0)
}

/// O `AyValue` interior de um Result (`v` em `Ok(v)`/`Err(v)`). NÃO retém (é um *borrow*; o
/// chamador retém se precisar de o guardar para lá da vida do Result). Tag errado → E0510, Nil.
///
/// # Safety
/// Se `v` for um Result, o seu payload tem de ser uma célula `AyResult` válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_result_payload(v: AyValue) -> AyValue {
    if v.tag != TAG_RESULT {
        set_dyn_error(ERR_TYPE);
        return AyValue::nil();
    }
    let r = v.as_ptr() as *const AyResult;
    (*r).payload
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
    if obj.is_null() || !dec_ref(obj) {
        return; // caminho comum: ainda há referências — sem alocar nada.
    }
    // Chegou a 0: liberta ITERATIVAMENTE com uma lista de trabalho explícita. Os filhos (elementos,
    // campos, capturas, chaves/valores) não são libertados por recursão — são empurrados para `work`
    // e decrementados um a um no laço. Uma lista aninhada a 10⁶ níveis já não esgota a pilha nativa
    // (antes: `release` → `*_release_contents` → `val_release` → `release` … recursivo; auditoria LOW).
    let mut work: Vec<*mut u8> = Vec::new();
    free_object(obj, &mut work);
    while let Some(o) = work.pop() {
        if !o.is_null() && dec_ref(o) {
            free_object(o, &mut work);
        }
    }
}

/// Decrementa o refcount de `obj`; `true` se chegou a 0 (o chamador tem de o libertar).
///
/// # Safety
/// `obj` tem de apontar para um objecto com cabeçalho válido.
unsafe fn dec_ref(obj: *mut u8) -> bool {
    let h = obj as *mut AyHeader;
    (*h).refcount -= 1;
    (*h).refcount <= 0
}

/// Empurra o payload de heap de `v` (se o tiver) para a lista de trabalho do `release` — o
/// equivalente iterativo de `ayize_rt_val_release(v)`.
fn push_child(work: &mut Vec<*mut u8>, v: AyValue) {
    if tag_is_heap(v.tag) {
        work.push(v.as_ptr());
    }
}

/// Liberta a célula `obj` (refcount já a 0): empurra os filhos de heap para `work` e devolve a
/// memória da célula. NUNCA recursiva (ver `ayize_rt_release`). O `drop_fn` de um `Object` pode
/// re-entrar em `ayize_rt_release` (ex.: largar uma closure nativa) — seguro, cada chamada tem a sua
/// própria lista de trabalho.
///
/// # Safety
/// `obj` tem de apontar para um objecto válido com refcount 0, que mais ninguém referencia.
unsafe fn free_object(obj: *mut u8, work: &mut Vec<*mut u8>) {
    let h = obj as *mut AyHeader;
    {
        match (*h).kind {
            KIND_DYNLIST => {
                // Lista DINÂMICA: liberta PRIMEIRO os payloads de heap de cada elemento
                // (Str/List que os AyValue detinham), depois o buffer e o handle. Sem o
                // release recursivo, os elementos de heap vazariam.
                let l = obj as *mut AyList;
                dyn_list_release_elems(l, work);
                dealloc((*l).buf as *mut u8, buf_layout((*l).cap as usize));
                dealloc(obj, Layout::new::<AyList>());
            }
            KIND_LIST => {
                // Liberta PRIMEIRO o buffer (alocação separada de `cap` slots), depois o
                // handle (tamanho fixo). Sem isto, o buffer vazaria.
                let l = obj as *mut AyList;
                dealloc((*l).buf as *mut u8, buf_layout((*l).cap as usize));
                dealloc(obj, Layout::new::<AyList>());
            }
            KIND_RESULT => {
                // Célula Result: liberta PRIMEIRO o `AyValue` interior (recursivo — solta o
                // Str/List/Result que o `Ok`/`Err` detinha), depois a célula. Sem o release
                // recursivo, o payload de heap interior vazaria.
                let r = obj as *mut AyResult;
                push_child(work, (*r).payload);
                dealloc(obj, Layout::new::<AyResult>());
            }
            KIND_MAP => {
                // Mapa: liberta PRIMEIRO as chaves (AyStr) + os valores (recursivo) e o Vec,
                // depois o handle. Sem isto, as chaves/valores de heap vazariam.
                let m = obj as *mut AyMap;
                map_release_contents(m, work);
                dealloc(obj, Layout::new::<AyMap>());
            }
            KIND_SET => {
                // Conjunto: liberta PRIMEIRO os elementos (recursivo) + o Vec, depois o handle.
                let s = obj as *mut AySet;
                set_release_contents(s, work);
                dealloc(obj, Layout::new::<AySet>());
            }
            KIND_ENUM => {
                // Enum: liberta PRIMEIRO os campos do payload (recursivo) + o Vec, depois a célula.
                let e = obj as *mut AyEnum;
                enum_release_contents(e, work);
                dealloc(obj, Layout::new::<AyEnum>());
            }
            KIND_CLOSURE => {
                // Closure: liberta PRIMEIRO as capturas do ambiente (recursivo — solta o Str/List/…
                // que cada captura detinha) + o Vec, depois a célula. Sem isto, as capturas de heap
                // vazariam. O `fn_ptr` é código estático (içado), nada a libertar.
                let c = obj as *mut AyClosure;
                closure_release_contents(c, work);
                dealloc(obj, Layout::new::<AyClosure>());
            }
            KIND_STRUCT => {
                // Struct: liberta PRIMEIRO os campos (recursivo — solta o Str/List/… que cada campo
                // detinha) + o Vec, depois a célula. Sem isto, os campos de heap vazariam.
                let s = obj as *mut AyStruct;
                struct_release_contents(s, work);
                dealloc(obj, Layout::new::<AyStruct>());
            }
            KIND_OBJECT => {
                // Object (handle opaco): chama o `drop_fn(payload)` UMA vez (ele solta o objecto do
                // interpretador — um dono `Rc` — reconstruindo e largando o `Box<Value>`), depois
                // liberta a célula. Esta é a ÚLTIMA referência (refcount 0), por isso o objecto é
                // solto exactamente uma vez (sem double-free; sem leak — o `Rc` é largado).
                let o = obj as *mut AyObject;
                ((*o).drop_fn)((*o).payload);
                dealloc(obj, Layout::new::<AyObject>());
            }
            KIND_TUPLE => {
                // Tuplo: liberta PRIMEIRO os elementos (recursivo) + o Vec, depois a célula.
                let t = obj as *mut AyTuple;
                tuple_release_contents(t, work);
                dealloc(obj, Layout::new::<AyTuple>());
            }
            // KIND_STR (e qualquer outro, defensivamente): reconstrói a partir do `len`.
            _ => {
                let s = obj as *mut AyStr;
                dealloc(obj, str_layout((*s).len));
            }
        }
        LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Depois de um erro de runtime pendente, um `print` NÃO escreve nada (nem conta como efeito):
/// o interpretador pára no erro, por isso nada do que viria depois pode aparecer — em especial o
/// valor-substituto (`0`/`nil`) de uma operação que falhou. Mesma regra que a ponte da stdlib.
fn print_suppressed() -> bool {
    ayize_rt_error_pending() != 0
}

/// Escreve uma linha no stdout; se não conseguir, termina o programa.
///
/// PORQUÊ: ignorar a falha deixava `./prog | head -1` a correr até ao fim para ninguém (para sempre, num
/// ciclo infinito), e o `println!` dava um «internal runtime error». O mesmo comportamento que o
/// `output_failure` do CLI: silêncio e 141 se o leitor fechou a saída, a causa e 1 no resto.
fn write_line(bytes: &[u8]) {
    let mut out = std::io::stdout().lock();
    if let Err(e) = out.write_all(bytes).and_then(|()| out.write_all(b"\n")) {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            std::process::exit(141);
        }
        let _ = writeln!(std::io::stderr(), "cannot write to stdout: {e}");
        std::process::exit(1);
    }
}

/// `print(s)` para uma string: escreve os bytes + `\n` no stdout (igual ao `println!`
/// do interpretador). NÃO consome a referência (o codegen liberta `s` à parte).
///
/// # Safety
/// `s` tem de apontar para uma `AyStr` válida.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_print_str(s: *const AyStr) {
    if print_suppressed() {
        return;
    }
    ayize_rt_note_effect();
    let bytes = std::slice::from_raw_parts(str_bytes_ptr(s), (*s).len);
    write_line(bytes);
}

/// `print(i)` — inteiro (Display = `to_string`, com `\n`).
#[no_mangle]
pub extern "C" fn ayize_rt_print_int(i: i64) {
    if print_suppressed() {
        return;
    }
    ayize_rt_note_effect();
    write_line(i.to_string().as_bytes());
}

/// `print(x)` — float. Formatação IDÊNTICA ao `Display` do interpretador
/// (`ayize-interp/src/value.rs::display`): floats com valor inteiro mostram `.0`
/// (ex.: `2.0`); o resto usa a forma curta de round-trip do Rust (`{}`). Isto corrige
/// também a divergência do `%g` do AOT da Fase 3 para o caminho do `print`.
#[no_mangle]
pub extern "C" fn ayize_rt_print_float(x: f64) {
    if print_suppressed() {
        return;
    }
    ayize_rt_note_effect();
    if x.is_finite() && x.fract() == 0.0 {
        write_line(format!("{x:.1}").as_bytes());
    } else {
        write_line(x.to_string().as_bytes());
    }
}

/// `print(b)` — booleano (`true`/`false`, com `\n`). Recebe-se como `i8` (0/1).
#[no_mangle]
pub extern "C" fn ayize_rt_print_bool(b: i8) {
    if print_suppressed() {
        return;
    }
    ayize_rt_note_effect();
    write_line(if b != 0 { b"true" } else { b"false" });
}

/// Aborta o programa com um erro de runtime. Só o AOT a chama: o binário nativo não tem o
/// interpretador para reportar o código exacto, por isso escreve para o stderr e sai != 0 —
/// fazendo o programa FALHAR de forma observável, como o interpretador.
///
/// `code` é o código `E05xx` DINÂMICO capturado (`ayize_rt_dyn_error()`), ou `0` se a falha veio
/// do flag de aritmética/índice VERIFICADO (overflow / div-por-zero / índice fora de limites). O
/// caminho `code > 0` imprime `[E05xx]` — o código EXACTO que o runtime já tinha em mãos (antes
/// deitava-se fora e imprimia-se uma enumeração de 3 causas que podiam ser todas falsas: um erro de
/// aridade/tipo/rede surgia como "overflow"). Para evitar deriva do catálogo (que vive no
/// `ayize-stdlib`, fora deste crate sem dependências), NÃO se duplica a mensagem aqui: aponta-se ao
/// `ayize run` e a `docs/ERRORS.md` para o texto autoritativo. Ver AEP-0019 §erros.
/// Mensagem do pânico interno no AOT (LE-006, B6). Igual em espírito ao E0500 do driver.
pub const PANIC_MSG: &str =
    "runtime error [E0500]: internal runtime error (this is a bug; please report). \
     Run with `ayize run` to see whether the interpreter reports it as a regular error.";

/// Fronteira de pânico do executável AOT (LE-006, ponto 3). Chamada pela `main` C gerada,
/// antes de qualquer código `.az`.
///
/// PORQUÊ: as ~135 funções `extern "C"` do runtime são chamadas a partir de código LLVM. Um
/// pânico de Rust não pode desenrolar através dessa fronteira: o processo abortava com SIGABRT
/// (exit 134) e a mensagem interna do Rust. O hook corre ANTES do desenrolar, imprime um erro
/// com código e sai com 1, como o interpretador (`[E0500] internal … error`). `catch_unwind`
/// em cada função seria mais caro no caminho quente e não acrescenta nada: o AOT é
/// single-threaded e não há nada a recuperar depois de um bug do runtime.
#[no_mangle]
pub extern "C" fn ayize_rt_init() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::panic::set_hook(Box::new(|_| {
            eprintln!("{PANIC_MSG}");
            std::process::exit(1);
        }));
        // Endereço de um local desta frame: a `main` C chama-nos logo no início, por isso
        // está a poucos bytes da base da pilha da thread principal.
        let marker = 0u8;
        let base = std::ptr::addr_of!(marker) as u64;
        AYIZE_RT_STACK_FLOOR.store(stack_floor(base), Ordering::Relaxed);
    });
}

/// Fim (endereço mais baixo) da pilha da thread principal, para a guarda de recursão do AOT
/// (LE-006, B3). O prólogo de cada função gerada calcula `frameaddress(0) - FLOOR` e chama
/// [`ayize_rt_stack_overflow`] se o resultado (sem sinal) for menor do que
/// [`STACK_GUARD_ZONE`]: a frame está no último MiB da pilha principal. Fica a 0 (guarda
/// desligada) até `ayize_rt_init` correr: o JIT não o chama nem emite a verificação.
///
/// PORQUÊ uma ZONA e não um limite (`sp < limite`): o código compilado também corre noutras
/// threads (as closures do `parallel.map` correm nos workers). As pilhas dessas threads estão
/// noutra parte do espaço de endereços (em Linux, abaixo da principal), e um `sp < limite`
/// disparava aí um E0522 falso. Só uma frame da pilha principal cai na zona.
///
/// PORQUÊ assim (e não um contador de profundidade): é o que o Go faz no prólogo, uma `load`, uma
/// subtracção e uma comparação por chamada, sem incremento/decremento, e protege a pilha real.
/// Limite conhecido: uma frame maior do que a zona (1 MiB) salta-a e chega ao fim da pilha; as
/// frames do AOT são pequenas.
#[no_mangle]
pub static AYIZE_RT_STACK_FLOOR: AtomicU64 = AtomicU64::new(0);

/// Tamanho da zona de guarda no fim da pilha principal. Também é a folga para o código que corre
/// DEPOIS da última verificação (o runtime, a ponte da stdlib, o `eprintln!` do erro). O
/// compilador usa esta constante na verificação que emite.
pub const STACK_GUARD_ZONE: u64 = 1 << 20;

/// Fim da pilha principal a partir da base e do `RLIMIT_STACK`; 0 (guarda desligada) se o
/// tamanho for desconhecido ou pequeno de mais para a zona.
fn stack_floor(base: u64) -> u64 {
    let size = main_stack_size();
    if size < 4 * STACK_GUARD_ZONE {
        return 0;
    }
    base.saturating_sub(size)
}

/// Tamanho da pilha da thread principal (`RLIMIT_STACK`). Sem limite ou desconhecido: 8 MiB,
/// o valor por omissão em Linux e macOS (conservador: a guarda dispara mais cedo, nunca tarde).
#[cfg(unix)]
fn main_stack_size() -> u64 {
    #[repr(C)]
    struct Rlimit {
        cur: u64,
        max: u64,
    }
    extern "C" {
        fn getrlimit(resource: i32, rlim: *mut Rlimit) -> i32;
    }
    const RLIMIT_STACK: i32 = 3; // igual em Linux e macOS
    const DEFAULT: u64 = 8 << 20;
    let mut r = Rlimit { cur: 0, max: 0 };
    // SAFETY: `getrlimit` só escreve na struct que lhe passamos, com o layout C de `rlimit`
    // (dois `rlim_t` de 64 bits em Linux e macOS de 64 bits).
    let ok = unsafe { getrlimit(RLIMIT_STACK, &mut r) } == 0;
    if !ok || r.cur == 0 || r.cur == u64::MAX || r.cur > (1 << 40) {
        DEFAULT
    } else {
        r.cur
    }
}

#[cfg(not(unix))]
fn main_stack_size() -> u64 {
    0 // sem informação fiável: `stack_limit_below` dá 0 e a guarda fica desligada
}

/// Chamada pelo prólogo gerado quando a pilha passa o limite: o mesmo código que o
/// interpretador (E0522), exit 1, em vez de SIGSEGV.
#[no_mangle]
pub extern "C" fn ayize_rt_stack_overflow() -> ! {
    eprintln!(
        "runtime error [E0522]: recursion too deep: the native stack limit was reached. \
         Run with `ayize run` for the traceback (the interpreter stops at depth 10000)."
    );
    std::process::exit(1);
}

#[no_mangle]
pub extern "C" fn ayize_rt_abort_error(code: i64) -> ! {
    if code > 0 {
        eprintln!(
            "runtime error [E{code:04}]: a runtime check failed. Run with `ayize run` for the \
             exact message and traceback (see docs/ERRORS.md for E{code:04})."
        );
    } else {
        eprintln!(
            "runtime error: a checked arithmetic or indexing operation failed (integer overflow, \
             division by zero, or out-of-range index). Run with `ayize run` for the exact location."
        );
    }
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// LE-006 (B6): um pânico depois de `ayize_rt_init` sai com `[E0500]` e exit 1, nunca
    /// SIGABRT nem a mensagem interna do Rust. Corre num processo filho (o próprio binário de
    /// testes, filtrado para `panic_boundary_child`), porque o hook termina o processo.
    #[test]
    fn panic_boundary_e0500_exit_1() {
        let exe = std::env::current_exe().expect("test exe");
        let out = std::process::Command::new(exe)
            .args(["--exact", "tests::panic_boundary_child", "--nocapture", "--test-threads=1"])
            .env("AYIZE_RT_PANIC_CHILD", "1")
            .output()
            .expect("run child");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "exit (não SIGABRT): {:?}\n{stderr}", out.status);
        assert!(stderr.contains("[E0500]"), "stderr: {stderr}");
        assert!(!stderr.contains("panicked at"), "vazou a mensagem interna: {stderr}");
    }

    /// Filho de `panic_boundary_e0500_exit_1`; sem a variável de ambiente não faz nada.
    #[test]
    fn panic_boundary_child() {
        if std::env::var_os("AYIZE_RT_PANIC_CHILD").is_none() {
            return;
        }
        ayize_rt_init();
        // Simula um bug do runtime atrás da fronteira `extern "C"`.
        extern "C" fn bug() {
            panic!("bug simulado no runtime");
        }
        bug();
    }

    /// Mutex que SERIALIZA os testes de leak. O contador `LIVE` é global ao processo; os
    /// testes de leak lêem `base`/`after` à volta de um bloco que aloca/liberta. Como o
    /// `cargo test` corre testes em paralelo por omissão, dois testes de leak a alocar ao
    /// mesmo tempo enviesariam a leitura um do outro — este lock impede-o.
    static LEAK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Serializa os testes que tocam o estado GLOBAL ao processo — o flag `DYN_ERROR` e o
    /// contador `LIVE`. O `cargo test` corre em paralelo; sem isto, um teste que limpa o flag
    /// e afirma o seu valor podia observar o erro de um teste irmão. Tranca o MESMO mutex dos
    /// testes de leak e limpa o flag ao entrar, dando a cada teste um ponto de partida
    /// determinista. NÃO usar em testes que já chamam `assert_leak_free` (re-entrância no mutex
    /// → deadlock). Não altera o runtime — só isolamento de testes (#[cfg(test)]).
    fn lock_state() -> std::sync::MutexGuard<'static, ()> {
        let g = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ayize_rt_dyn_error_clear();
        g
    }

    /// Executa `body` (um padrão alloc/release balanceado) algumas vezes sob o `LEAK_LOCK` e
    /// afirma que o contador de objectos vivos regressa à linha de base — leak-free. Mede o
    /// DELTA (after − base) e fica com o MÍNIMO: outros testes (não-leak) que alocam em paralelo
    /// só conseguem INFLAR transitoriamente uma leitura (cada um é, ele próprio, net 0), nunca
    /// ESCONDER uma fuga real (que é determinística, com mínimo > 0). Converge para 0 sem fuga.
    fn assert_leak_free(mut body: impl FnMut()) {
        let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ayize_rt_dyn_error_clear(); // ponto de partida determinista (estado global partilhado)
        let mut best = i64::MAX;
        for _ in 0..5 {
            let base = ayize_rt_live_count();
            body();
            best = best.min(ayize_rt_live_count() - base);
            if best <= 0 {
                break;
            }
        }
        // Uma fuga real é DETERMINISTA → `best > 0`. Um `best` negativo é só ruído de testes
        // irmãos a libertar objectos em paralelo (o `LIVE` é global; só nós trancamos o LEAK_LOCK)
        // — `<= 0` apanha fugas sem flake (mesma convenção dos leak tests de `ayize-rt-std`).
        assert!(best <= 0, "live count must return to baseline — no leaks (best={best})");
    }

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
        assert_leak_free(|| {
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
        });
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
    fn list_push_cresce_e_duplica_cap() {
        unsafe {
            // lista vazia: cap arranca em 1.
            let l = ayize_rt_list_new(0, 0);
            assert_eq!(ayize_rt_list_len(l), 0);
            assert_eq!((*l).cap, 1);
            // 1.º push cabe (len 0 < cap 1); cap fica 1.
            ayize_rt_list_push_raw(l, 10);
            assert_eq!(ayize_rt_list_len(l), 1);
            assert_eq!((*l).cap, 1);
            // 2.º push: len 1 == cap 1 → duplica para 2.
            ayize_rt_list_push_raw(l, 20);
            assert_eq!(ayize_rt_list_len(l), 2);
            assert_eq!((*l).cap, 2);
            // 3.º push: len 2 == cap 2 → duplica para 4.
            ayize_rt_list_push_raw(l, 30);
            assert_eq!(ayize_rt_list_len(l), 3);
            assert_eq!((*l).cap, 4);
            // get/set depois do crescimento lêem os valores certos (buffer realocado).
            assert_eq!(ayize_rt_list_get_raw(l, 0), 10);
            assert_eq!(ayize_rt_list_get_raw(l, 1), 20);
            assert_eq!(ayize_rt_list_get_raw(l, 2), 30);
            ayize_rt_list_set_raw(l, 1, 99);
            assert_eq!(ayize_rt_list_get_raw(l, 1), 99);
            ayize_rt_release(l as *mut u8);
        }
    }

    #[test]
    fn list_push_a_partir_de_literal_preserva_elementos() {
        unsafe {
            // como o codegen: list_new(2) + set_raw + push.
            let l = ayize_rt_list_new(2, 0);
            ayize_rt_list_set_raw(l, 0, 1);
            ayize_rt_list_set_raw(l, 1, 2);
            assert_eq!((*l).cap, 2);
            // push: len 2 == cap 2 → realloc para 4; os 2 elementos antigos sobrevivem.
            ayize_rt_list_push_raw(l, 3);
            assert_eq!(ayize_rt_list_len(l), 3);
            assert_eq!(ayize_rt_list_get_raw(l, 0), 1);
            assert_eq!(ayize_rt_list_get_raw(l, 1), 2);
            assert_eq!(ayize_rt_list_get_raw(l, 2), 3);
            ayize_rt_release(l as *mut u8);
        }
    }

    #[test]
    fn list_push_muitos_elementos() {
        unsafe {
            let l = ayize_rt_list_new(0, 0);
            for i in 0..1000 {
                ayize_rt_list_push_raw(l, i);
            }
            assert_eq!(ayize_rt_list_len(l), 1000);
            let mut sum = 0i64;
            for i in 0..1000 {
                sum += ayize_rt_list_get_raw(l, i);
            }
            assert_eq!(sum, (0..1000).sum());
            ayize_rt_release(l as *mut u8);
        }
    }

    #[test]
    fn list_push_liberta_buffer_antigo_no_realloc() {
        // O realloc do crescimento NÃO pode vazar o buffer antigo: um laço que cria uma
        // lista e empurra muitos elementos (forçando vários reallocs) tem de regressar à
        // linha de base do contador de objectos vivos (o handle+buffer contam como 1).
        assert_leak_free(|| {
            for _ in 0..2_000 {
                unsafe {
                    let l = ayize_rt_list_new(0, 0);
                    for i in 0..64 {
                        ayize_rt_list_push_raw(l, i); // força ~6 reallocs por lista
                    }
                    ayize_rt_release(l as *mut u8);
                }
            }
        });
    }

    #[test]
    fn list_live_count_regressa_a_base() {
        assert_leak_free(|| {
            for _ in 0..50_000 {
                unsafe {
                    let l = ayize_rt_list_new(4, 0);
                    ayize_rt_list_set_raw(l, 0, 1);
                    ayize_rt_list_set_raw(l, 3, 4);
                    ayize_rt_release(l as *mut u8);
                }
            }
        });
    }

    // ── AyValue: box/unbox, dyn ops, refcount (AEP-0019 Fase 4) ──────────────────────

    #[test]
    fn box_unbox_roundtrip_escalares() {
        let _g = lock_state();
        assert_eq!(ayize_rt_unbox_int(ayize_rt_box_int(42)), 42);
        assert_eq!(ayize_rt_unbox_int(ayize_rt_box_int(-7)), -7);
        assert_eq!(ayize_rt_unbox_float(ayize_rt_box_float(3.5)), 3.5);
        assert_eq!(ayize_rt_unbox_bool(ayize_rt_box_bool(1)), 1);
        assert_eq!(ayize_rt_unbox_bool(ayize_rt_box_bool(0)), 0);
        assert_eq!(ayize_rt_val_tag(ayize_rt_box_nil()), TAG_NIL);
        assert_eq!(ayize_rt_val_tag(ayize_rt_box_int(1)), TAG_INT);
        // unbox_float coage int→float (como o interpretador).
        assert_eq!(ayize_rt_unbox_float(ayize_rt_box_int(4)), 4.0);
    }

    #[test]
    fn box_unbox_str_retem_e_liberta() {
        let _g = lock_state();
        unsafe {
            let s = mk("hi");
            assert_eq!((*s).header.refcount, 1);
            let v = ayize_rt_box_str(s); // retém → 2
            assert_eq!((*s).header.refcount, 2);
            assert_eq!(ayize_rt_val_tag(v), TAG_STR);
            let back = ayize_rt_unbox_str(v); // borrow (sem retain)
            assert_eq!(read(back), "hi");
            ayize_rt_val_release(v); // → 1
            assert_eq!((*s).header.refcount, 1);
            ayize_rt_release(s as *mut u8); // → 0, liberta
        }
    }

    #[test]
    fn unbox_tag_errado_acende_erro() {
        let _g = lock_state();
        ayize_rt_dyn_error_clear();
        let _ = ayize_rt_unbox_int(ayize_rt_box_bool(1));
        assert_eq!(ayize_rt_dyn_error(), ERR_TYPE);
        ayize_rt_dyn_error_clear();
    }

    #[test]
    fn dyn_add_int_e_coercao() {
        let _g = lock_state();
        ayize_rt_dyn_error_clear();
        unsafe {
            let r = ayize_rt_dyn_add(ayize_rt_box_int(2), ayize_rt_box_int(3));
            assert_eq!(ayize_rt_unbox_int(r), 5);
            // int + float → float (coerção, como apply_binop).
            let r = ayize_rt_dyn_add(ayize_rt_box_int(1), ayize_rt_box_float(0.5));
            assert_eq!(r.tag, TAG_FLOAT);
            assert_eq!(ayize_rt_unbox_float(r), 1.5);
        }
        assert_eq!(ayize_rt_dyn_error(), 0);
    }

    #[test]
    fn dyn_div_por_zero_acende_e0501() {
        let _g = lock_state();
        ayize_rt_dyn_error_clear();
        unsafe {
            let _ = ayize_rt_dyn_div(ayize_rt_box_int(10), ayize_rt_box_int(0));
        }
        assert_eq!(ayize_rt_dyn_error(), ERR_DIV0);
        ayize_rt_dyn_error_clear();
    }

    #[test]
    fn dyn_overflow_acende_e0521() {
        let _g = lock_state();
        ayize_rt_dyn_error_clear();
        unsafe {
            let _ = ayize_rt_dyn_add(ayize_rt_box_int(i64::MAX), ayize_rt_box_int(1));
        }
        assert_eq!(ayize_rt_dyn_error(), ERR_OVERFLOW);
        ayize_rt_dyn_error_clear();
    }

    #[test]
    fn dyn_type_error_acende_e0510() {
        let _g = lock_state();
        ayize_rt_dyn_error_clear();
        unsafe {
            // string + int → E0510 (tipos incompatíveis para `+`).
            let s = mk("a");
            let v = ayize_rt_box_str(s);
            let _ = ayize_rt_dyn_add(v, ayize_rt_box_int(1));
            ayize_rt_val_release(v);
            ayize_rt_release(s as *mut u8);
        }
        assert_eq!(ayize_rt_dyn_error(), ERR_TYPE);
        ayize_rt_dyn_error_clear();
    }

    #[test]
    fn dyn_str_concat() {
        let _g = lock_state();
        ayize_rt_dyn_error_clear();
        unsafe {
            let a = mk("foo");
            let b = mk("bar");
            let va = ayize_rt_box_str(a);
            let vb = ayize_rt_box_str(b);
            let r = ayize_rt_dyn_add(va, vb);
            assert_eq!(r.tag, TAG_STR);
            assert_eq!(read(ayize_rt_unbox_str(r)), "foobar");
            ayize_rt_val_release(r);
            ayize_rt_val_release(va);
            ayize_rt_val_release(vb);
            ayize_rt_release(a as *mut u8);
            ayize_rt_release(b as *mut u8);
        }
        assert_eq!(ayize_rt_dyn_error(), 0);
    }

    #[test]
    fn dyn_eq_estrutural() {
        let _g = lock_state();
        unsafe {
            assert_eq!(ayize_rt_dyn_eq(ayize_rt_box_int(3), ayize_rt_box_int(3)), 1);
            // tipos diferentes ⇒ não iguais (NÃO erro).
            ayize_rt_dyn_error_clear();
            assert_eq!(ayize_rt_dyn_eq(ayize_rt_box_int(3), ayize_rt_box_bool(1)), 0);
            assert_eq!(ayize_rt_dyn_error(), 0);
            // int == float coage.
            assert_eq!(ayize_rt_dyn_eq(ayize_rt_box_int(2), ayize_rt_box_float(2.0)), 1);
            assert_eq!(ayize_rt_dyn_ne(ayize_rt_box_int(1), ayize_rt_box_int(2)), 1);
        }
    }

    #[test]
    fn dyn_truthy_so_bool() {
        let _g = lock_state();
        unsafe {
            assert_eq!(ayize_rt_dyn_truthy(ayize_rt_box_bool(1)), 1);
            assert_eq!(ayize_rt_dyn_truthy(ayize_rt_box_bool(0)), 0);
            ayize_rt_dyn_error_clear();
            let _ = ayize_rt_dyn_truthy(ayize_rt_box_int(1));
            assert_eq!(ayize_rt_dyn_error(), ERR_TYPE); // int não é condição (E0505/E0510)
            ayize_rt_dyn_error_clear();
        }
    }

    #[test]
    fn dyn_to_str_display() {
        unsafe {
            let s = ayize_rt_dyn_to_str(ayize_rt_box_int(7));
            assert_eq!(read(s), "7");
            ayize_rt_release(s as *mut u8);
            let s = ayize_rt_dyn_to_str(ayize_rt_box_float(2.0));
            assert_eq!(read(s), "2.0");
            ayize_rt_release(s as *mut u8);
            let s = ayize_rt_dyn_to_str(ayize_rt_box_bool(1));
            assert_eq!(read(s), "true");
            ayize_rt_release(s as *mut u8);
            let s = ayize_rt_dyn_to_str(ayize_rt_box_nil());
            assert_eq!(read(s), "nil");
            ayize_rt_release(s as *mut u8);
        }
    }

    #[test]
    fn dyn_list_heterogenea_e_display() {
        let _g = lock_state();
        unsafe {
            // [1, "two", true] — uma lista dinâmica.
            let two = mk("two");
            let l = ayize_rt_dyn_list_new(3);
            ayize_rt_dyn_list_init(l, 0, ayize_rt_box_int(1));
            let vstr = ayize_rt_box_str(two);
            ayize_rt_dyn_list_init(l, 1, vstr);
            ayize_rt_dyn_list_init(l, 2, ayize_rt_box_bool(1));
            ayize_rt_val_release(vstr); // o init reteve; largamos a nossa
            ayize_rt_release(two as *mut u8); // largamos a string original (a lista detém)

            assert_eq!(ayize_rt_dyn_list_len(l), 3);
            let e0 = ayize_rt_dyn_list_get(l, 0);
            assert_eq!(ayize_rt_unbox_int(e0), 1);
            let e1 = ayize_rt_dyn_list_get(l, 1);
            assert_eq!(read(ayize_rt_unbox_str(e1)), "two");

            let lv = AyValue { tag: TAG_LIST, payload: l as usize as i64 };
            let s = ayize_rt_dyn_to_str(lv);
            assert_eq!(read(s), "[1, two, true]");
            ayize_rt_release(s as *mut u8);

            ayize_rt_release(l as *mut u8); // liberta a lista (e o "two" interno)
        }
    }

    #[test]
    fn dyn_list_push_e_set() {
        let _g = lock_state();
        unsafe {
            let l = ayize_rt_dyn_list_new(1);
            ayize_rt_dyn_list_init(l, 0, ayize_rt_box_int(10));
            ayize_rt_dyn_list_push(l, ayize_rt_box_int(20));
            assert_eq!(ayize_rt_dyn_list_len(l), 2);
            assert_eq!(ayize_rt_unbox_int(ayize_rt_dyn_list_get(l, 1)), 20);
            ayize_rt_dyn_list_set(l, 0, ayize_rt_box_int(99));
            assert_eq!(ayize_rt_unbox_int(ayize_rt_dyn_list_get(l, 0)), 99);
            ayize_rt_release(l as *mut u8);
        }
    }

    /// AEP-0025 f2: `pop` remove+devolve o último, muta `len`, e devolve `Nil` se vazia. A posse
    /// do elemento transfere para o chamador (que o larga) — sem double-free nem leak.
    #[test]
    fn dyn_list_pop() {
        let _g = lock_state();
        unsafe {
            let l = ayize_rt_dyn_list_new(0);
            ayize_rt_dyn_list_push(l, ayize_rt_box_int(7));
            ayize_rt_dyn_list_push(l, ayize_rt_box_int(8));
            assert_eq!(ayize_rt_dyn_list_len(l), 2);
            let last = ayize_rt_dyn_list_pop(l); // posse transferida ao chamador
            assert_eq!(ayize_rt_unbox_int(last), 8);
            assert_eq!(ayize_rt_dyn_list_len(l), 1, "pop encurta a lista");
            ayize_rt_val_release(last); // o chamador detém o +1 → larga-o
            let only = ayize_rt_dyn_list_pop(l);
            assert_eq!(ayize_rt_unbox_int(only), 7);
            ayize_rt_val_release(only);
            assert_eq!(ayize_rt_dyn_list_len(l), 0);
            let empty = ayize_rt_dyn_list_pop(l); // lista vazia → Nil
            assert_eq!(empty.tag, TAG_NIL);
            ayize_rt_release(l as *mut u8);
        }
    }

    /// pop de elementos de HEAP (strings) é leak-free: a posse transfere para o chamador, que larga.
    #[test]
    fn dyn_list_pop_leakfree() {
        assert_leak_free(|| {
            for _ in 0..10_000 {
                unsafe {
                    let l = ayize_rt_dyn_list_new(0);
                    let s = mk("y");
                    let v = ayize_rt_box_str(s);
                    ayize_rt_dyn_list_push(l, v);
                    ayize_rt_val_release(v);
                    ayize_rt_release(s as *mut u8);
                    let popped = ayize_rt_dyn_list_pop(l); // a string sai da lista para o chamador
                    ayize_rt_val_release(popped); // largada → sem leak
                    ayize_rt_release(l as *mut u8);
                }
            }
        });
    }

    #[test]
    fn dyn_list_leakfree() {
        assert_leak_free(|| {
            for _ in 0..10_000 {
                unsafe {
                    let s = mk("x");
                    let l = ayize_rt_dyn_list_new(2);
                    ayize_rt_dyn_list_init(l, 0, ayize_rt_box_int(1));
                    let v = ayize_rt_box_str(s);
                    ayize_rt_dyn_list_init(l, 1, v);
                    ayize_rt_val_release(v);
                    ayize_rt_release(s as *mut u8);
                    ayize_rt_dyn_list_push(l, ayize_rt_box_nil());
                    ayize_rt_release(l as *mut u8);
                }
            }
        });
    }

    // ── Result (Ok/Err) como AyValue de primeira classe (AEP-0019 Fase 4) ────────────

    #[test]
    fn result_ok_err_is_ok_e_payload() {
        let _g = lock_state();
        unsafe {
            let ok = ayize_rt_result_ok(ayize_rt_box_int(5));
            assert_eq!(ok.tag, TAG_RESULT);
            assert_eq!(ayize_rt_result_is_ok(ok), 1);
            assert_eq!(ayize_rt_unbox_int(ayize_rt_result_payload(ok)), 5);
            ayize_rt_val_release(ok);

            let err = ayize_rt_result_err(ayize_rt_box_int(7));
            assert_eq!(ayize_rt_result_is_ok(err), 0);
            assert_eq!(ayize_rt_unbox_int(ayize_rt_result_payload(err)), 7);
            ayize_rt_val_release(err);
        }
    }

    #[test]
    fn result_display_ok_err() {
        unsafe {
            // Ok(5) / Err(div by zero) — idêntico a value::display do interpretador.
            let ok = ayize_rt_result_ok(ayize_rt_box_int(5));
            let s = ayize_rt_dyn_to_str(ok);
            assert_eq!(read(s), "Ok(5)");
            ayize_rt_release(s as *mut u8);
            ayize_rt_val_release(ok);

            let msg = mk("div by zero");
            let vmsg = ayize_rt_box_str(msg);
            let err = ayize_rt_result_err(vmsg);
            ayize_rt_val_release(vmsg);
            ayize_rt_release(msg as *mut u8);
            let s = ayize_rt_dyn_to_str(err);
            assert_eq!(read(s), "Err(div by zero)");
            ayize_rt_release(s as *mut u8);
            ayize_rt_val_release(err);
        }
    }

    #[test]
    fn result_is_ok_tag_errado_acende_erro() {
        let _g = lock_state();
        ayize_rt_dyn_error_clear();
        unsafe {
            let _ = ayize_rt_result_is_ok(ayize_rt_box_int(1));
        }
        assert_eq!(ayize_rt_dyn_error(), ERR_TYPE);
        ayize_rt_dyn_error_clear();
    }

    #[test]
    fn result_nested_e_em_lista() {
        unsafe {
            // Ok(Err("x")) — Result aninhado: display recursivo + release recursivo.
            let inner = mk("x");
            let vinner = ayize_rt_box_str(inner);
            let err = ayize_rt_result_err(vinner);
            ayize_rt_val_release(vinner);
            ayize_rt_release(inner as *mut u8);
            let ok = ayize_rt_result_ok(err);
            ayize_rt_val_release(err); // o `ok` reteve
            let s = ayize_rt_dyn_to_str(ok);
            assert_eq!(read(s), "Ok(Err(x))");
            ayize_rt_release(s as *mut u8);

            // um Result vive numa lista dinâmica.
            let l = ayize_rt_dyn_list_new(1);
            ayize_rt_dyn_list_init(l, 0, ok);
            ayize_rt_val_release(ok);
            let s = ayize_rt_dyn_to_str(AyValue { tag: TAG_LIST, payload: l as usize as i64 });
            assert_eq!(read(s), "[Ok(Err(x))]");
            ayize_rt_release(s as *mut u8);
            ayize_rt_release(l as *mut u8);
        }
    }

    #[test]
    fn result_leakfree() {
        assert_leak_free(|| {
            for _ in 0..50_000 {
                unsafe {
                    // Ok com payload de string + Err com payload de string + um `?`-style unwrap.
                    let s = mk("payload");
                    let vs = ayize_rt_box_str(s);
                    let ok = ayize_rt_result_ok(vs);
                    ayize_rt_val_release(vs);
                    ayize_rt_release(s as *mut u8);
                    // unwrap (borrow do interior) — não retém.
                    let _inner = ayize_rt_result_payload(ok);
                    ayize_rt_val_release(ok);

                    let e = mk("boom");
                    let ve = ayize_rt_box_str(e);
                    let err = ayize_rt_result_err(ve);
                    ayize_rt_val_release(ve);
                    ayize_rt_release(e as *mut u8);
                    ayize_rt_val_release(err);
                }
            }
        });
    }

    // ── Enums (tipos-soma) como AyValue de primeira classe (AEP-0019 Fase 4) ─────────

    /// Regista as variantes do enum `Shape { Circle(float), Rect(float, float), Empty }` para os
    /// testes de Display (type_id 0; Circle=0, Rect=1, Empty=2). Idempotente.
    fn register_shape() {
        unsafe {
            ayize_rt_enum_register(0, 0, "Circle".as_ptr(), 6);
            ayize_rt_enum_register(0, 1, "Rect".as_ptr(), 4);
            ayize_rt_enum_register(0, 2, "Empty".as_ptr(), 5);
        }
    }

    #[test]
    fn enum_new_variant_e_field() {
        let _g = lock_state();
        unsafe {
            // Circle(2.0): type_id 0, variant 0, 1 campo.
            let c = ayize_rt_enum_new(0, 0, 1);
            assert_eq!(c.tag, TAG_ENUM);
            ayize_rt_enum_set_field(c, ayize_rt_box_float(2.0));
            assert_eq!(ayize_rt_enum_variant(c), 0);
            assert_eq!(ayize_rt_enum_type(c), 0);
            assert_eq!(ayize_rt_unbox_float(ayize_rt_enum_field(c, 0)), 2.0);
            ayize_rt_val_release(c);

            // Empty: nulária (0 campos).
            let e = ayize_rt_enum_new(0, 2, 0);
            assert_eq!(ayize_rt_enum_variant(e), 2);
            ayize_rt_val_release(e);
        }
    }

    #[test]
    fn enum_display_bate_interpretador() {
        register_shape();
        unsafe {
            // Circle(2.0)
            let c = ayize_rt_enum_new(0, 0, 1);
            ayize_rt_enum_set_field(c, ayize_rt_box_float(2.0));
            let s = ayize_rt_dyn_to_str(c);
            assert_eq!(read(s), "Circle(2.0)");
            ayize_rt_release(s as *mut u8);
            ayize_rt_val_release(c);

            // Rect(3.0, 4.0) — multi-campo
            let r = ayize_rt_enum_new(0, 1, 2);
            ayize_rt_enum_set_field(r, ayize_rt_box_float(3.0));
            ayize_rt_enum_set_field(r, ayize_rt_box_float(4.0));
            let s = ayize_rt_dyn_to_str(r);
            assert_eq!(read(s), "Rect(3.0, 4.0)");
            ayize_rt_release(s as *mut u8);
            ayize_rt_val_release(r);

            // Empty — nulária mostra só o nome.
            let e = ayize_rt_enum_new(0, 2, 0);
            let s = ayize_rt_dyn_to_str(e);
            assert_eq!(read(s), "Empty");
            ayize_rt_release(s as *mut u8);
            ayize_rt_val_release(e);
        }
    }

    #[test]
    fn enum_eq_estrutural() {
        let _g = lock_state();
        unsafe {
            let mk_circle = |r: f64| {
                let c = ayize_rt_enum_new(0, 0, 1);
                ayize_rt_enum_set_field(c, ayize_rt_box_float(r));
                c
            };
            let a = mk_circle(2.0);
            let b = mk_circle(2.0);
            let c = mk_circle(3.0);
            assert_eq!(ayize_rt_dyn_eq(a, b), 1);
            assert_eq!(ayize_rt_dyn_eq(a, c), 0);
            // variante diferente (mesmo type) ⇒ não igual.
            let empty = ayize_rt_enum_new(0, 2, 0);
            assert_eq!(ayize_rt_dyn_eq(a, empty), 0);
            // enum vs não-enum ⇒ não igual (sem erro).
            ayize_rt_dyn_error_clear();
            assert_eq!(ayize_rt_dyn_eq(a, ayize_rt_box_int(2)), 0);
            assert_eq!(ayize_rt_dyn_error(), 0);
            ayize_rt_val_release(a);
            ayize_rt_val_release(b);
            ayize_rt_val_release(c);
            ayize_rt_val_release(empty);
        }
    }

    #[test]
    fn enum_field_tag_errado_acende_erro() {
        let _g = lock_state();
        ayize_rt_dyn_error_clear();
        unsafe {
            assert_eq!(ayize_rt_enum_variant(ayize_rt_box_int(1)), -1);
        }
        assert_eq!(ayize_rt_dyn_error(), ERR_TYPE);
        ayize_rt_dyn_error_clear();
    }

    #[test]
    fn enum_em_lista_e_release_recursivo() {
        register_shape();
        unsafe {
            // Circle("name") — payload de heap (string) → release recursivo tem de o soltar.
            let nm = mk("hi");
            let vnm = ayize_rt_box_str(nm);
            let c = ayize_rt_enum_new(0, 0, 1);
            ayize_rt_enum_set_field(c, vnm);
            ayize_rt_val_release(vnm);
            ayize_rt_release(nm as *mut u8);

            let l = ayize_rt_dyn_list_new(1);
            ayize_rt_dyn_list_init(l, 0, c);
            ayize_rt_val_release(c);
            let s = ayize_rt_dyn_to_str(AyValue { tag: TAG_LIST, payload: l as usize as i64 });
            assert_eq!(read(s), "[Circle(hi)]");
            ayize_rt_release(s as *mut u8);
            ayize_rt_release(l as *mut u8);
        }
    }

    #[test]
    fn enum_leakfree() {
        assert_leak_free(|| {
            for _ in 0..50_000 {
                unsafe {
                    // Circle(<string>) + Rect(<list>, <int>) — payloads de heap, release recursivo.
                    let s = mk("p");
                    let vs = ayize_rt_box_str(s);
                    let c = ayize_rt_enum_new(0, 0, 1);
                    ayize_rt_enum_set_field(c, vs);
                    ayize_rt_val_release(vs);
                    ayize_rt_release(s as *mut u8);
                    // borrow de um campo (não retém o enum) e leitura (retém o campo).
                    let f = ayize_rt_enum_field(c, 0);
                    ayize_rt_val_release(f);
                    ayize_rt_val_release(c);

                    let lst = ayize_rt_dyn_list_new(1);
                    ayize_rt_dyn_list_init(lst, 0, ayize_rt_box_int(1));
                    let vlst = AyValue { tag: TAG_LIST, payload: lst as usize as i64 };
                    let r = ayize_rt_enum_new(0, 1, 2);
                    ayize_rt_enum_set_field(r, vlst);
                    ayize_rt_enum_set_field(r, ayize_rt_box_int(9));
                    ayize_rt_release(lst as *mut u8); // o enum reteve o list
                    ayize_rt_val_release(r);
                }
            }
        });
    }

    // ── Tuplos (AEP-0022 — TAG_TUPLE) ───────────────────────────────────────────────

    #[test]
    fn tuple_new_push_get_len_display() {
        let _g = lock_state();
        unsafe {
            // (7, "hi", [1]) — escalar + string de heap + lista aninhada.
            let s = mk("hi");
            let vs = ayize_rt_box_str(s);
            ayize_rt_release(s as *mut u8);
            let lst = ayize_rt_dyn_list_new(1);
            ayize_rt_dyn_list_init(lst, 0, ayize_rt_box_int(1));
            let vlst = AyValue { tag: TAG_LIST, payload: lst as usize as i64 };

            let t = ayize_rt_tuple_new(3);
            ayize_rt_tuple_push(t, ayize_rt_box_int(7));
            ayize_rt_tuple_push(t, vs);
            ayize_rt_tuple_push(t, vlst);
            ayize_rt_val_release(vs);
            ayize_rt_release(lst as *mut u8);

            assert_eq!(ayize_rt_tuple_len(t), 3);
            // get RETÉM o elemento (temporário-dono) — libertado a seguir.
            let e0 = ayize_rt_tuple_get(t, 0);
            assert_eq!(e0.tag, TAG_INT);
            assert_eq!(e0.payload, 7);
            ayize_rt_val_release(e0);
            // display idêntico ao interpretador.
            let d = ayize_rt_dyn_to_str(t);
            assert_eq!(read(d), "(7, hi, [1])");
            ayize_rt_release(d as *mut u8);
            ayize_rt_val_release(t);
        }
    }

    #[test]
    fn tuple_eq_estrutural() {
        let _g = lock_state();
        unsafe {
            let mk_pair = |a: i64, b: i64| {
                let t = ayize_rt_tuple_new(2);
                ayize_rt_tuple_push(t, ayize_rt_box_int(a));
                ayize_rt_tuple_push(t, ayize_rt_box_int(b));
                t
            };
            let a = mk_pair(1, 2);
            let b = mk_pair(1, 2);
            let c = mk_pair(1, 3);
            assert_eq!(ayize_rt_dyn_eq(a, b), 1);
            assert_eq!(ayize_rt_dyn_eq(a, c), 0);
            // aridade diferente ⇒ não igual.
            let one = ayize_rt_tuple_new(1);
            ayize_rt_tuple_push(one, ayize_rt_box_int(1));
            assert_eq!(ayize_rt_dyn_eq(a, one), 0);
            ayize_rt_val_release(a);
            ayize_rt_val_release(b);
            ayize_rt_val_release(c);
            ayize_rt_val_release(one);
        }
    }

    #[test]
    fn tuple_get_tag_errado_acende_erro() {
        let _g = lock_state();
        ayize_rt_dyn_error_clear();
        unsafe {
            // get sobre não-tuplo → Nil + flag de erro.
            let r = ayize_rt_tuple_get(ayize_rt_box_int(1), 0);
            assert_eq!(r.tag, TAG_NIL);
        }
        assert_eq!(ayize_rt_dyn_error(), ERR_TYPE);
        ayize_rt_dyn_error_clear();
    }

    #[test]
    fn tuple_leakfree() {
        assert_leak_free(|| {
            for _ in 0..50_000 {
                unsafe {
                    let s = mk("p");
                    let vs = ayize_rt_box_str(s);
                    ayize_rt_release(s as *mut u8);
                    let lst = ayize_rt_dyn_list_new(1);
                    ayize_rt_dyn_list_init(lst, 0, ayize_rt_box_int(1));
                    let vlst = AyValue { tag: TAG_LIST, payload: lst as usize as i64 };
                    let t = ayize_rt_tuple_new(3);
                    ayize_rt_tuple_push(t, ayize_rt_box_int(7));
                    ayize_rt_tuple_push(t, vs);
                    ayize_rt_tuple_push(t, vlst);
                    ayize_rt_val_release(vs);
                    ayize_rt_release(lst as *mut u8);
                    // borrow + leitura (retém o elemento) + release.
                    let e = ayize_rt_tuple_get(t, 1);
                    ayize_rt_val_release(e);
                    ayize_rt_val_release(t);
                }
            }
        });
    }

    // ── Structs com campos de heap/dinâmicos (AEP-0019 Fase 4) ──────────────────────

    /// Regista o struct `User { name: string, age: int }` (type_id 1; campo 0 = name, 1 = age).
    /// Idempotente.
    fn register_user() {
        unsafe {
            let nm = "name";
            let ag = "age";
            let fields = [
                FieldName { ptr: nm.as_ptr(), len: nm.len() as i64 },
                FieldName { ptr: ag.as_ptr(), len: ag.len() as i64 },
            ];
            ayize_rt_struct_register(1, "User".as_ptr(), 4, 2, fields.as_ptr());
        }
    }

    #[test]
    fn struct_new_field_e_get() {
        let _g = lock_state();
        unsafe {
            let nm = mk("Ana");
            let vn = ayize_rt_box_str(nm);
            let s = ayize_rt_struct_new(1, 2);
            assert_eq!(s.tag, TAG_STRUCT);
            ayize_rt_struct_set_field(s, vn); // campo 0 = name
            ayize_rt_struct_set_field(s, ayize_rt_box_int(30)); // campo 1 = age
            ayize_rt_val_release(vn);
            ayize_rt_release(nm as *mut u8);

            // get retém → liberta-se à parte.
            let f0 = ayize_rt_struct_field(s, 0);
            assert_eq!(read(ayize_rt_unbox_str(f0)), "Ana");
            ayize_rt_val_release(f0);
            assert_eq!(ayize_rt_unbox_int(ayize_rt_struct_field(s, 1)), 30);
            ayize_rt_val_release(s);
        }
    }

    #[test]
    fn struct_display_bate_interpretador() {
        register_user();
        unsafe {
            let nm = mk("Ana");
            let vn = ayize_rt_box_str(nm);
            let s = ayize_rt_struct_new(1, 2);
            ayize_rt_struct_set_field(s, vn);
            ayize_rt_struct_set_field(s, ayize_rt_box_int(30));
            ayize_rt_val_release(vn);
            ayize_rt_release(nm as *mut u8);
            // campos por ordem ALFABÉTICA do nome: age antes de name. As strings nos campos
            // mostram-se SEM aspas (o `Display` do interpretador para um campo string usa o
            // `display` recursivo, que devolve o texto cru — igual a um elemento de lista).
            let d = ayize_rt_dyn_to_str(s);
            assert_eq!(read(d), "User { age: 30, name: Ana }");
            ayize_rt_release(d as *mut u8);
            ayize_rt_val_release(s);
        }
    }

    #[test]
    fn struct_set_at_muta_e_release_recursivo() {
        let _g = lock_state();
        register_user();
        unsafe {
            let nm = mk("Ana");
            let vn = ayize_rt_box_str(nm);
            let s = ayize_rt_struct_new(1, 2);
            ayize_rt_struct_set_field(s, vn);
            ayize_rt_struct_set_field(s, ayize_rt_box_int(30));
            ayize_rt_val_release(vn);
            ayize_rt_release(nm as *mut u8);

            // muta age 30 → 31 (escalar).
            ayize_rt_struct_set_at(s, 1, ayize_rt_box_int(31));
            assert_eq!(ayize_rt_unbox_int(ayize_rt_struct_field(s, 1)), 31);

            // muta name "Ana" → "Bia" (heap: o antigo tem de ser libertado, o novo retido).
            let bm = mk("Bia");
            let vb = ayize_rt_box_str(bm);
            ayize_rt_struct_set_at(s, 0, vb);
            ayize_rt_val_release(vb);
            ayize_rt_release(bm as *mut u8);
            let f0 = ayize_rt_struct_field(s, 0);
            assert_eq!(read(ayize_rt_unbox_str(f0)), "Bia");
            ayize_rt_val_release(f0);
            ayize_rt_val_release(s);
        }
    }

    #[test]
    fn struct_eq_estrutural() {
        let _g = lock_state();
        unsafe {
            let mk_user = |name: &str, age: i64| {
                let nm = mk(name);
                let vn = ayize_rt_box_str(nm);
                let s = ayize_rt_struct_new(1, 2);
                ayize_rt_struct_set_field(s, vn);
                ayize_rt_struct_set_field(s, ayize_rt_box_int(age));
                ayize_rt_val_release(vn);
                ayize_rt_release(nm as *mut u8);
                s
            };
            let a = mk_user("Ana", 30);
            let b = mk_user("Ana", 30);
            let c = mk_user("Ana", 31);
            assert_eq!(ayize_rt_dyn_eq(a, b), 1);
            assert_eq!(ayize_rt_dyn_eq(a, c), 0);
            // tipo diferente nunca é igual (não é erro).
            assert_eq!(ayize_rt_dyn_eq(a, ayize_rt_box_int(1)), 0);
            assert_eq!(ayize_rt_dyn_error(), 0);
            ayize_rt_val_release(a);
            ayize_rt_val_release(b);
            ayize_rt_val_release(c);
        }
    }

    #[test]
    fn struct_field_tag_errado_acende_erro() {
        let _g = lock_state();
        ayize_rt_dyn_error_clear();
        unsafe {
            assert_eq!(ayize_rt_struct_field(ayize_rt_box_int(1), 0).tag, TAG_NIL);
        }
        assert_eq!(ayize_rt_dyn_error(), ERR_TYPE);
        ayize_rt_dyn_error_clear();
    }

    /// `s.f` por NOME num valor dinâmico devolve o campo (retido), igual a `ayize_rt_struct_field`
    /// por índice (campo 0 = name, 1 = age, por ordem de declaração).
    #[test]
    fn dyn_field_por_nome() {
        let _g = lock_state();
        register_user();
        unsafe {
            let nm = mk("Ana");
            let vn = ayize_rt_box_str(nm);
            let s = ayize_rt_struct_new(1, 2);
            ayize_rt_struct_set_field(s, vn);
            ayize_rt_struct_set_field(s, ayize_rt_box_int(30));
            ayize_rt_val_release(vn);
            ayize_rt_release(nm as *mut u8);
            ayize_rt_dyn_error_clear();

            // campo string `name`.
            let nf = "name";
            let f0 = ayize_rt_dyn_field(s, nf.as_ptr(), nf.len() as i64);
            assert_eq!(read(ayize_rt_unbox_str(f0)), "Ana");
            ayize_rt_val_release(f0);
            // campo int `age`.
            let af = "age";
            let f1 = ayize_rt_dyn_field(s, af.as_ptr(), af.len() as i64);
            assert_eq!(ayize_rt_unbox_int(f1), 30);
            assert_eq!(ayize_rt_dyn_error(), 0);
            ayize_rt_val_release(s);
        }
    }

    /// `s.f` num campo INEXISTENTE → E0541; `x.f` num NÃO-struct → E0540 (mesmos códigos do interp).
    #[test]
    fn dyn_field_erros() {
        let _g = lock_state();
        register_user();
        unsafe {
            let s = ayize_rt_struct_new(1, 2);
            ayize_rt_struct_set_field(s, ayize_rt_box_int(1));
            ayize_rt_struct_set_field(s, ayize_rt_box_int(30));

            // campo inexistente → E0541, devolve nil.
            ayize_rt_dyn_error_clear();
            let bad = "weight";
            let r = ayize_rt_dyn_field(s, bad.as_ptr(), bad.len() as i64);
            assert_eq!(r.tag, TAG_NIL);
            assert_eq!(ayize_rt_dyn_error(), ERR_NO_FIELD);
            ayize_rt_val_release(s);

            // acesso a campo num não-struct → E0540.
            ayize_rt_dyn_error_clear();
            let nf = "age";
            let r2 = ayize_rt_dyn_field(ayize_rt_box_int(7), nf.as_ptr(), nf.len() as i64);
            assert_eq!(r2.tag, TAG_NIL);
            assert_eq!(ayize_rt_dyn_error(), ERR_FIELD_ON_NONSTRUCT);
            ayize_rt_dyn_error_clear();
        }
    }

    /// `s.f = v` por NOME num valor dinâmico muta in-place (release do antigo, retain do novo).
    #[test]
    fn dyn_set_field_por_nome() {
        let _g = lock_state();
        register_user();
        unsafe {
            let nm = mk("Ana");
            let vn = ayize_rt_box_str(nm);
            let s = ayize_rt_struct_new(1, 2);
            ayize_rt_struct_set_field(s, vn);
            ayize_rt_struct_set_field(s, ayize_rt_box_int(30));
            ayize_rt_val_release(vn);
            ayize_rt_release(nm as *mut u8);
            ayize_rt_dyn_error_clear();

            // muta age 30 → 31.
            let af = "age";
            ayize_rt_dyn_set_field(s, af.as_ptr(), af.len() as i64, ayize_rt_box_int(31));
            let f1 = ayize_rt_dyn_field(s, af.as_ptr(), af.len() as i64);
            assert_eq!(ayize_rt_unbox_int(f1), 31);

            // muta name "Ana" → "Bia" (heap: antigo libertado, novo retido).
            let bm = mk("Bia");
            let vb = ayize_rt_box_str(bm);
            let nf = "name";
            ayize_rt_dyn_set_field(s, nf.as_ptr(), nf.len() as i64, vb);
            ayize_rt_val_release(vb);
            ayize_rt_release(bm as *mut u8);
            let f0 = ayize_rt_dyn_field(s, nf.as_ptr(), nf.len() as i64);
            assert_eq!(read(ayize_rt_unbox_str(f0)), "Bia");
            ayize_rt_val_release(f0);

            // campo inexistente → E0541; não-struct → E0540.
            ayize_rt_dyn_error_clear();
            let bad = "weight";
            ayize_rt_dyn_set_field(s, bad.as_ptr(), bad.len() as i64, ayize_rt_box_int(0));
            assert_eq!(ayize_rt_dyn_error(), ERR_NO_FIELD);
            ayize_rt_dyn_error_clear();
            ayize_rt_dyn_set_field(ayize_rt_box_int(1), nf.as_ptr(), nf.len() as i64, ayize_rt_box_int(0));
            assert_eq!(ayize_rt_dyn_error(), ERR_FIELD_ON_NONSTRUCT);
            ayize_rt_dyn_error_clear();
            ayize_rt_val_release(s);
        }
    }

    /// Sem fugas: criar structs, ler/escrever campos POR NOME (dyn), libertar, em ciclo.
    #[test]
    fn dyn_field_leakfree() {
        register_user();
        assert_leak_free(|| {
            for _ in 0..50_000 {
                unsafe {
                    let nm = mk("Ana");
                    let vn = ayize_rt_box_str(nm);
                    let s = ayize_rt_struct_new(1, 2);
                    ayize_rt_struct_set_field(s, vn);
                    ayize_rt_struct_set_field(s, ayize_rt_box_int(30));
                    ayize_rt_val_release(vn);
                    ayize_rt_release(nm as *mut u8);

                    // ler campo de heap por nome (retém → liberta).
                    let nf = "name";
                    let f = ayize_rt_dyn_field(s, nf.as_ptr(), nf.len() as i64);
                    ayize_rt_val_release(f);

                    // escrever um campo de heap por nome (release do antigo, retain do novo).
                    let bm = mk("Bia");
                    let vb = ayize_rt_box_str(bm);
                    ayize_rt_dyn_set_field(s, nf.as_ptr(), nf.len() as i64, vb);
                    ayize_rt_val_release(vb);
                    ayize_rt_release(bm as *mut u8);

                    ayize_rt_val_release(s);
                }
            }
        });
    }

    #[test]
    fn struct_leakfree() {
        assert_leak_free(|| {
            for _ in 0..50_000 {
                unsafe {
                    // User { name: <string>, age: <int> } — campo de heap → release recursivo.
                    let nm = mk("Ana");
                    let vn = ayize_rt_box_str(nm);
                    let s = ayize_rt_struct_new(1, 2);
                    ayize_rt_struct_set_field(s, vn);
                    ayize_rt_struct_set_field(s, ayize_rt_box_int(30));
                    ayize_rt_val_release(vn);
                    ayize_rt_release(nm as *mut u8);

                    // mutação de um campo de heap (release do antigo + retain do novo).
                    let bm = mk("Bia");
                    let vb = ayize_rt_box_str(bm);
                    ayize_rt_struct_set_at(s, 0, vb);
                    ayize_rt_val_release(vb);
                    ayize_rt_release(bm as *mut u8);

                    // borrow + leitura de um campo (retém o campo).
                    let f = ayize_rt_struct_field(s, 0);
                    ayize_rt_val_release(f);

                    // struct com um campo de lista, dentro de outra lista (release recursivo aninhado).
                    let lst = ayize_rt_dyn_list_new(1);
                    ayize_rt_dyn_list_init(lst, 0, ayize_rt_box_int(7));
                    let vlst = AyValue { tag: TAG_LIST, payload: lst as usize as i64 };
                    let s2 = ayize_rt_struct_new(1, 2);
                    ayize_rt_struct_set_field(s2, vlst);
                    ayize_rt_struct_set_field(s2, ayize_rt_box_int(0));
                    ayize_rt_release(lst as *mut u8); // o struct reteve a lista
                    ayize_rt_val_release(s2);

                    ayize_rt_val_release(s);
                }
            }
        });
    }

    #[test]
    fn val_retain_release_escalar_e_noop() {
        // escalares/Nil não têm heap → retain/release são no-ops seguros (não tocam num
        // ponteiro nem entram em pânico). O efeito no contador LIVE é coberto pelo teste
        // serializado `dyn_list_leakfree` (aqui não lemos LIVE — corre em paralelo com os
        // outros testes, que o inflam transitoriamente).
        // SAFETY: escalares/Nil não carregam ponteiro (o `unsafe` só cobre tags de heap).
        unsafe {
            ayize_rt_val_retain(ayize_rt_box_int(1));
            ayize_rt_val_release(ayize_rt_box_int(1));
            ayize_rt_val_retain(ayize_rt_box_nil());
            ayize_rt_val_release(ayize_rt_box_nil());
        }
    }

    /// REGRESSÃO (auditoria LOW): libertar uma estrutura aninhada a ~10⁶ níveis NÃO pode esgotar a
    /// pilha. Antes, `release` → `*_release_contents` → `val_release` → `release` era recursivo (um
    /// frame por nível → stack overflow muito antes de 10⁶). Corre numa thread com pilha PEQUENA
    /// (256 KiB) para que uma regressão para recursão falhe de forma determinista. Cobre listas
    /// dinâmicas, Result, tuplos e mapas encadeados.
    #[test]
    fn release_de_estrutura_profunda_e_iterativo() {
        const DEPTH: usize = 1_000_000;
        let _g = lock_state();
        let base = ayize_rt_live_count();
        let h = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(|| unsafe {
                // v = [[[...[1]...]]] alternando lista / Ok(…) / tuplo / mapa {"k": …}.
                let mut v = ayize_rt_box_int(1);
                for i in 0..DEPTH {
                    let next = match i % 4 {
                        0 => {
                            let l = ayize_rt_dyn_list_new(1);
                            ayize_rt_dyn_list_init(l, 0, v);
                            let b = ayize_rt_box_list(l);
                            ayize_rt_release(l.cast());
                            b
                        }
                        1 => ayize_rt_result_ok(v),
                        2 => {
                            let t = ayize_rt_tuple_new(1);
                            ayize_rt_tuple_push(t, v);
                            t
                        }
                        _ => {
                            let m = ayize_rt_map_new();
                            let k = mk("k");
                            ayize_rt_map_insert(m, k, v);
                            ayize_rt_release(k.cast());
                            let b = ayize_rt_box_map(m);
                            ayize_rt_release(m.cast());
                            b
                        }
                    };
                    ayize_rt_val_release(v); // o contentor detém agora o filho
                    v = next;
                }
                ayize_rt_val_release(v); // liberta 10⁶ níveis — iterativamente
            })
            .expect("spawn");
        h.join().expect("release de 10^6 níveis não pode esgotar a pilha");
        assert_eq!(ayize_rt_live_count(), base, "tudo libertado (leak-free)");
    }

    // ── Mapas e conjuntos (AEP-0019 Fase 4) ─────────────────────────────────────────

    #[test]
    fn map_insertion_order_e_get() {
        let _g = lock_state();
        unsafe {
            let m = ayize_rt_map_new();
            let a = mk("a");
            let b = mk("b");
            ayize_rt_map_insert(m, a, ayize_rt_box_int(1));
            ayize_rt_map_insert(m, b, ayize_rt_box_int(2));
            ayize_rt_release(a as *mut u8);
            ayize_rt_release(b as *mut u8);
            assert_eq!(ayize_rt_map_len(m), 2);
            // ordem de inserção: chave 0 = "a", chave 1 = "b".
            assert_eq!(read(map_key_at(m, 0)), "a");
            assert_eq!(read(map_key_at(m, 1)), "b");
            // get
            let ka = mk("a");
            let v = ayize_rt_map_get(m, ka);
            assert_eq!(ayize_rt_unbox_int(v), 1);
            ayize_rt_val_release(v);
            ayize_rt_release(ka as *mut u8);
            // Display
            let lv = AyValue { tag: TAG_MAP, payload: m as usize as i64 };
            let s = ayize_rt_dyn_to_str(lv);
            assert_eq!(read(s), "{a: 1, b: 2}");
            ayize_rt_release(s as *mut u8);
            ayize_rt_release(m as *mut u8);
        }
    }

    #[test]
    fn map_update_in_place_mantem_posicao() {
        let _g = lock_state();
        unsafe {
            let m = ayize_rt_map_new();
            let a = mk("a");
            let b = mk("b");
            ayize_rt_map_insert(m, a, ayize_rt_box_int(1));
            ayize_rt_map_insert(m, b, ayize_rt_box_int(2));
            // reescreve "a" → 99: mantém a posição 0.
            ayize_rt_map_insert(m, a, ayize_rt_box_int(99));
            assert_eq!(ayize_rt_map_len(m), 2);
            assert_eq!(read(map_key_at(m, 0)), "a");
            assert_eq!(ayize_rt_unbox_int(map_val_at(m, 0)), 99);
            assert_eq!(read(map_key_at(m, 1)), "b");
            ayize_rt_release(a as *mut u8);
            ayize_rt_release(b as *mut u8);
            ayize_rt_release(m as *mut u8);
        }
    }

    #[test]
    fn map_get_missing_acende_e0553() {
        let _g = lock_state();
        unsafe {
            ayize_rt_dyn_error_clear();
            let m = ayize_rt_map_new();
            let k = mk("nope");
            let v = ayize_rt_map_get(m, k);
            assert_eq!(v.tag, TAG_NIL);
            assert_eq!(ayize_rt_dyn_error(), ERR_KEY);
            ayize_rt_dyn_error_clear();
            ayize_rt_release(k as *mut u8);
            ayize_rt_release(m as *mut u8);
        }
    }

    #[test]
    fn map_contains_e_remove() {
        let _g = lock_state();
        unsafe {
            let m = ayize_rt_map_new();
            let a = mk("a");
            ayize_rt_map_insert(m, a, ayize_rt_box_int(1));
            assert_eq!(ayize_rt_map_contains(m, a), 1);
            let v = ayize_rt_map_remove(m, a);
            assert_eq!(ayize_rt_unbox_int(v), 1);
            ayize_rt_val_release(v);
            assert_eq!(ayize_rt_map_contains(m, a), 0);
            assert_eq!(ayize_rt_map_len(m), 0);
            ayize_rt_release(a as *mut u8);
            ayize_rt_release(m as *mut u8);
        }
    }

    #[test]
    fn set_dedup_e_order() {
        let _g = lock_state();
        unsafe {
            // set{3, 1, 3, 2} → [3, 1, 2]
            let s = ayize_rt_set_new();
            assert_eq!(ayize_rt_set_add(s, ayize_rt_box_int(3)), 1);
            assert_eq!(ayize_rt_set_add(s, ayize_rt_box_int(1)), 1);
            assert_eq!(ayize_rt_set_add(s, ayize_rt_box_int(3)), 0); // duplicado
            assert_eq!(ayize_rt_set_add(s, ayize_rt_box_int(2)), 1);
            assert_eq!(ayize_rt_set_len(s), 3);
            assert_eq!(ayize_rt_unbox_int(set_elem_at(s, 0)), 3);
            assert_eq!(ayize_rt_unbox_int(set_elem_at(s, 1)), 1);
            assert_eq!(ayize_rt_unbox_int(set_elem_at(s, 2)), 2);
            assert_eq!(ayize_rt_set_contains(s, ayize_rt_box_int(1)), 1);
            assert_eq!(ayize_rt_set_contains(s, ayize_rt_box_int(9)), 0);
            let lv = AyValue { tag: TAG_SET, payload: s as usize as i64 };
            let d = ayize_rt_dyn_to_str(lv);
            assert_eq!(read(d), "set{3, 1, 2}");
            ayize_rt_release(d as *mut u8);
            ayize_rt_release(s as *mut u8);
        }
    }

    #[test]
    fn set_union_inter_diff() {
        let _g = lock_state();
        unsafe {
            let a = ayize_rt_set_new();
            ayize_rt_set_add(a, ayize_rt_box_int(1));
            ayize_rt_set_add(a, ayize_rt_box_int(2));
            ayize_rt_set_add(a, ayize_rt_box_int(3));
            let b = ayize_rt_set_new();
            ayize_rt_set_add(b, ayize_rt_box_int(2));
            ayize_rt_set_add(b, ayize_rt_box_int(3));
            ayize_rt_set_add(b, ayize_rt_box_int(4));
            // union → {1,2,3,4}
            let u = ayize_rt_set_union(a, b);
            assert_eq!(ayize_rt_set_len(u), 4);
            // inter → {2,3} (ordem de a)
            let i = ayize_rt_set_inter(a, b);
            assert_eq!(ayize_rt_set_len(i), 2);
            assert_eq!(ayize_rt_unbox_int(set_elem_at(i, 0)), 2);
            assert_eq!(ayize_rt_unbox_int(set_elem_at(i, 1)), 3);
            // diff → {1}
            let d = ayize_rt_set_diff(a, b);
            assert_eq!(ayize_rt_set_len(d), 1);
            assert_eq!(ayize_rt_unbox_int(set_elem_at(d, 0)), 1);
            ayize_rt_release(u as *mut u8);
            ayize_rt_release(i as *mut u8);
            ayize_rt_release(d as *mut u8);
            ayize_rt_release(a as *mut u8);
            ayize_rt_release(b as *mut u8);
        }
    }

    #[test]
    fn map_of_lists_release_recursivo() {
        // mapa de listas dinâmicas: o release tem de soltar os valores (listas) sem vazar.
        assert_leak_free(|| {
            for _ in 0..10_000 {
                unsafe {
                    let m = ayize_rt_map_new();
                    let k = mk("xs");
                    let l = ayize_rt_dyn_list_new(2);
                    ayize_rt_dyn_list_init(l, 0, ayize_rt_box_int(1));
                    ayize_rt_dyn_list_init(l, 1, ayize_rt_box_int(2));
                    let vl = ayize_rt_box_list(l);
                    ayize_rt_map_insert(m, k, vl);
                    ayize_rt_val_release(vl);
                    ayize_rt_release(l as *mut u8);
                    ayize_rt_release(k as *mut u8);
                    ayize_rt_release(m as *mut u8);
                }
            }
        });
    }

    #[test]
    fn set_of_strings_release_recursivo() {
        assert_leak_free(|| {
            for _ in 0..10_000 {
                unsafe {
                    let s = ayize_rt_set_new();
                    let a = mk("alpha");
                    let va = ayize_rt_box_str(a);
                    ayize_rt_set_add(s, va);
                    ayize_rt_val_release(va);
                    ayize_rt_release(a as *mut u8);
                    let b = mk("beta");
                    let vb = ayize_rt_box_str(b);
                    ayize_rt_set_add(s, vb);
                    ayize_rt_val_release(vb);
                    ayize_rt_release(b as *mut u8);
                    ayize_rt_release(s as *mut u8);
                }
            }
        });
    }

    #[test]
    fn map_leakfree() {
        assert_leak_free(|| {
            for _ in 0..20_000 {
                unsafe {
                    let m = ayize_rt_map_new();
                    let a = mk("a");
                    let b = mk("b");
                    ayize_rt_map_insert(m, a, ayize_rt_box_int(1));
                    ayize_rt_map_insert(m, b, ayize_rt_box_int(2));
                    ayize_rt_map_insert(m, a, ayize_rt_box_int(3)); // update-in-place
                    ayize_rt_release(a as *mut u8);
                    ayize_rt_release(b as *mut u8);
                    ayize_rt_release(m as *mut u8);
                }
            }
        });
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

    // ── Closures ─────────────────────────────────────────────────────────────────────
    // Uma função içada de exemplo: `fn(x) => x + n`, com `n` capturado no slot 0.
    // Assinatura da ABI das closures: `fn(env: *const AyClosure, AyValue...) -> AyValue`.
    unsafe extern "C" fn lifted_add_n(env: *const (), x: AyValue) -> AyValue {
        let c = AyValue { tag: TAG_CLOSURE, payload: env as usize as i64 };
        let n = ayize_rt_closure_capture(c, 0);
        ayize_rt_dyn_add(x, n)
    }

    #[test]
    fn closure_chamada_indirecta_basica() {
        let _g = lock_state();
        unsafe {
            // let n = 10; let add = fn(x) => x + n; add(5) == 15
            let clo = ayize_rt_closure_new(lifted_add_n as *const (), 1);
            ayize_rt_closure_set_capture(clo, ayize_rt_box_int(10));
            let f = ayize_rt_closure_fn(clo);
            assert!(!f.is_null());
            let fp: unsafe extern "C" fn(*const (), AyValue) -> AyValue = std::mem::transmute(f);
            let env = clo.as_ptr() as *const ();
            let r = fp(env, ayize_rt_box_int(5));
            assert_eq!(ayize_rt_unbox_int(r), 15);
            ayize_rt_val_release(clo);
        }
    }

    #[test]
    fn closure_display_e_fn() {
        unsafe {
            let clo = ayize_rt_closure_new(lifted_add_n as *const (), 0);
            let s = ayize_rt_dyn_to_str(clo);
            assert_eq!(read(s), "<fn>"); // bate `value::display` do interpretador
            ayize_rt_release(s as *mut u8);
            ayize_rt_val_release(clo);
        }
    }

    #[test]
    fn closure_captura_capture_oob_acende_erro() {
        let _g = lock_state();
        ayize_rt_dyn_error_clear();
        unsafe {
            let clo = ayize_rt_closure_new(lifted_add_n as *const (), 0);
            let v = ayize_rt_closure_capture(clo, 0); // sem capturas → OOB
            assert_eq!(v.tag, TAG_NIL);
            ayize_rt_val_release(clo);
        }
        assert_eq!(ayize_rt_dyn_error(), ERR_TYPE);
        ayize_rt_dyn_error_clear();
        // tag errado também acende.
        unsafe {
            assert!(ayize_rt_closure_fn(ayize_rt_box_int(1)).is_null());
        }
        assert_eq!(ayize_rt_dyn_error(), ERR_TYPE);
        ayize_rt_dyn_error_clear();
    }

    #[test]
    fn closure_leakfree_captura_heap() {
        assert_leak_free(|| {
            for _ in 0..50_000 {
                unsafe {
                    // Uma closure que captura uma STRING e uma LISTA (payloads de heap) → o
                    // release recursivo da célula tem de soltar ambas, sem fuga nem double-free.
                    let s = mk("captured");
                    let vs = ayize_rt_box_str(s);
                    let lst = ayize_rt_dyn_list_new(1);
                    ayize_rt_dyn_list_init(lst, 0, ayize_rt_box_int(7));
                    let vlst = AyValue { tag: TAG_LIST, payload: lst as usize as i64 };

                    let clo = ayize_rt_closure_new(lifted_add_n as *const (), 2);
                    ayize_rt_closure_set_capture(clo, vs);
                    ayize_rt_closure_set_capture(clo, vlst);
                    // As referências originais já não são necessárias (a closure reteve as suas).
                    ayize_rt_val_release(vs);
                    ayize_rt_release(s as *mut u8);
                    ayize_rt_release(lst as *mut u8);

                    // borrow de uma captura (não retém a closure nem a captura).
                    let _c0 = ayize_rt_closure_capture(clo, 0);
                    // a closure também vive numa lista (alias) e é libertada via release recursivo.
                    let holder = ayize_rt_dyn_list_new(1);
                    ayize_rt_dyn_list_init(holder, 0, clo);
                    ayize_rt_val_release(clo);
                    ayize_rt_release(holder as *mut u8);
                }
            }
        });
    }

    // ── REGRESSÃO (auditoria C1): índices inválidos em listas NUNCA tocam na memória ─────────
    // Antes, o código gerado "corrigia" um índice OOB para 0 e o runtime não verificava nada:
    // numa lista dinâmica vazia (1 slot de 8 bytes) `xs[k] = v` escrevia 8 bytes fora do buffer e
    // libertava um "antigo" lido de memória não inicializada; depois de `pop`, o slot 0 ainda
    // guardava o valor devolvido → `xs[k] = v` libertava-o (use-after-free / double-free).

    /// Box de uma string nova (+1, dono).
    unsafe fn sval(x: &str) -> AyValue {
        let p = mk(x);
        let v = ayize_rt_box_str(p);
        ayize_rt_release(p as *mut u8);
        v
    }

    #[test]
    fn dyn_list_vazia_tem_capacidade_para_um_elemento_inicializado() {
        let _g = lock_state();
        unsafe {
            let l = ayize_rt_dyn_list_new(0);
            assert!((*l).cap >= 2, "um AyValue ocupa 2 slots");
            assert_eq!(*(*l).buf, TAG_NIL);
            ayize_rt_release(l as *mut u8);
        }
    }

    #[test]
    fn dyn_list_get_oob_nao_le_memoria() {
        let _g = lock_state();
        unsafe {
            let l = ayize_rt_dyn_list_new(0);
            for i in [0, 1, 5, -1, i64::MIN, i64::MAX] {
                ayize_rt_dyn_error_clear();
                let v = ayize_rt_dyn_list_get(l, i);
                assert_eq!(v.tag, TAG_NIL);
                assert_eq!(ayize_rt_dyn_error(), ERR_INDEX);
            }
            ayize_rt_dyn_error_clear();
            ayize_rt_release(l as *mut u8);
        }
    }

    #[test]
    fn dyn_list_set_oob_nao_escreve_nem_liberta() {
        assert_leak_free(|| unsafe {
            // lista vazia: nada é escrito; o valor passado continua só do chamador.
            let l = ayize_rt_dyn_list_new(0);
            let v = sval("x");
            ayize_rt_dyn_list_set(l, 3, v);
            assert_eq!(ayize_rt_dyn_error(), ERR_INDEX);
            assert_eq!((*(v.as_ptr() as *const AyHeader)).refcount, 1);
            ayize_rt_dyn_error_clear();
            // lista com elementos: `xs[99] = 777` NÃO corrompe xs[0].
            ayize_rt_dyn_list_push(l, ayize_rt_box_int(1));
            ayize_rt_dyn_list_set(l, 99, ayize_rt_box_int(777));
            assert_eq!(ayize_rt_dyn_error(), ERR_INDEX);
            assert_eq!(ayize_rt_dyn_list_get(l, 0).payload, 1);
            ayize_rt_dyn_error_clear();
            ayize_rt_val_release(v);
            ayize_rt_release(l as *mut u8);
        });
    }

    #[test]
    fn dyn_list_pop_depois_set_oob_nao_liberta_o_valor_devolvido() {
        assert_leak_free(|| unsafe {
            let l = ayize_rt_dyn_list_new(1);
            let a = sval("secret-token");
            ayize_rt_dyn_list_init(l, 0, a);
            ayize_rt_val_release(a);
            let p = ayize_rt_dyn_list_pop(l); // o chamador detém +1
            assert_eq!(*(*l).buf, TAG_NIL, "pop apaga o slot");
            let y = sval("y");
            ayize_rt_dyn_list_set(l, 5, y); // OOB → recusado
            assert_eq!(ayize_rt_dyn_error(), ERR_INDEX);
            assert_eq!((*(p.as_ptr() as *const AyHeader)).refcount, 1, "p continua vivo");
            assert_eq!(ay_display(p), "secret-token");
            ayize_rt_dyn_error_clear();
            ayize_rt_val_release(y);
            ayize_rt_val_release(p);
            ayize_rt_release(l as *mut u8);
        });
    }

    #[test]
    fn scalar_list_raw_oob_nao_toca_memoria() {
        let _g = lock_state();
        unsafe {
            let l = ayize_rt_list_new(0, 0);
            assert_eq!(ayize_rt_list_get_raw(l, 0), 0);
            assert_eq!(ayize_rt_dyn_error(), ERR_INDEX);
            ayize_rt_dyn_error_clear();
            let l2 = ayize_rt_list_new(1, 0);
            ayize_rt_list_set_raw(l2, 0, 7);
            ayize_rt_list_set_raw(l2, 1, 9); // OOB → não escreve
            assert_eq!(ayize_rt_dyn_error(), ERR_INDEX);
            assert_eq!(ayize_rt_list_get_raw(l2, 0), 7);
            ayize_rt_dyn_error_clear();
            ayize_rt_release(l.cast());
            ayize_rt_release(l2.cast());
        }
    }

    #[test]
    fn print_depois_de_erro_nao_escreve_nem_conta() {
        ayize_rt_effects_reset();
        ayize_rt_dyn_error_clear();
        ayize_rt_print_int(1);
        assert_eq!(ayize_rt_effects(), 1);
        ayize_rt_note_checked_flag(1); // um overflow pendente
        ayize_rt_print_int(2);
        ayize_rt_print_bool(1);
        assert_eq!(ayize_rt_effects(), 1, "um print depois do erro não pode correr");
        ayize_rt_dyn_error_clear();
        ayize_rt_effects_reset();
    }

    #[test]
    fn effects_conta_prints_e_reinicia() {
        // auditoria H1: o JIT só re-executa no interpretador se nenhum efeito correu.
        let _g = lock_state();
        ayize_rt_effects_reset();
        assert_eq!(ayize_rt_effects(), 0);
        ayize_rt_print_int(1);
        ayize_rt_print_bool(1);
        assert_eq!(ayize_rt_effects(), 2);
        ayize_rt_effects_reset();
        assert_eq!(ayize_rt_effects(), 0);
    }

    #[test]
    fn error_pending_cobre_flag_dinamico_e_verificado() {
        let _g = lock_state();
        assert_eq!(ayize_rt_error_pending(), 0);
        ayize_rt_note_checked_flag(0);
        assert_eq!(ayize_rt_error_pending(), 0);
        ayize_rt_note_checked_flag(1);
        assert_eq!(ayize_rt_error_pending(), 1);
        assert_eq!(ayize_rt_dyn_error(), 0, "não altera o código E05xx");
        ayize_rt_dyn_error_clear();
        assert_eq!(ayize_rt_error_pending(), 0);
        ayize_rt_set_dyn_error(521);
        assert_eq!(ayize_rt_error_pending(), 1);
        ayize_rt_dyn_error_clear();
    }
}
