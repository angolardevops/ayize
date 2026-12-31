//! Ponte de marshalling C-ABI stdlib → backend nativo da Ayize (AEP-0022, Fase 1).
//!
//! Uma ponte GENÉRICA e única destrava toda a stdlib de VALOR-PURO de uma vez: encaminha
//! qualquer chamada `module.func(args)` / `recv.method(args)` pelo MESMO despacho que o
//! interpretador usa (`ayize_interp::modules::load_module` / `call_method`). O trabalho real
//! (parse de JSON, `sqrt`, `sha256`, …) já está feito e testado em `ayize-stdlib`; a ponte só
//! marshala os valores na fronteira `AyValue ↔ Value`.
//!
//! ## ABI partilhada com `ayize-rt`
//!
//! A ponte depende do crate `ayize-rt` (o runtime nativo) e reutiliza, byte-a-byte, o seu
//! `#[repr(C)] AyValue { tag, payload }`, os tags `TAG_*`, os construtores `ayize_rt_box_*`/
//! `ayize_rt_*_new` e o flag de erro global (`ayize_rt_set_dyn_error`). Não há re-declaração de
//! ABI — usamos os tipos/funções públicos do `ayize-rt`, por isso os dois crates concordam por
//! construção.
//!
//! ## Erros
//!
//! Um `Err(code_msg)` da stdlib (a string embute o código `E05xx`) acende o MESMO flag de erro
//! que o resto do runtime (`ayize_rt_set_dyn_error`) e a ponte devolve `Nil`. Depois: o JIT lê o
//! flag e cai no interpretador (que reporta o código/mensagem exactos); o AOT aborta. Um
//! `AyValue` que NÃO se consegue marshallar nesta fase (Object/Closure/Enum/Struct/Tuple — fora
//! do valor-puro) acende E0539 (handles de objecto = Fase 2) e devolve `Nil`. O lowering evita
//! isto à partida pela *allow-list* de funções valor-puro (ver `ayize-compiler`).

use ayize_interp::bytes::Bytes;
use ayize_interp::value::{set_native_dispatch, NativeCell, NativeClosure, NativeValue, Value};
use ayize_parser::ast::BinOp;
use ayize_rt::{
    ayize_rt_box_bool, ayize_rt_box_float, ayize_rt_box_int, ayize_rt_box_list, ayize_rt_box_map,
    ayize_rt_box_nil, ayize_rt_box_set, ayize_rt_box_str, ayize_rt_closure_arity,
    ayize_rt_closure_capture, ayize_rt_closure_fn, ayize_rt_closure_n_captures, ayize_rt_closure_new,
    ayize_rt_closure_set_capture,
    ayize_rt_dyn_error_clear, ayize_rt_dyn_list_get, ayize_rt_dyn_list_init, ayize_rt_dyn_list_len,
    ayize_rt_dyn_list_new, ayize_rt_map_insert, ayize_rt_map_key_at, ayize_rt_map_len,
    ayize_rt_map_new, ayize_rt_map_val_at, ayize_rt_object_new, ayize_rt_object_payload,
    ayize_rt_result_err, ayize_rt_result_is_ok, ayize_rt_result_ok, ayize_rt_result_payload,
    ayize_rt_set_add, ayize_rt_set_dyn_error, ayize_rt_set_elem_at, ayize_rt_set_len,
    ayize_rt_set_new, ayize_rt_set_object_binop, ayize_rt_set_object_display, ayize_rt_str_bytes, ayize_rt_str_from,
    ayize_rt_str_len, ayize_rt_tuple_get, ayize_rt_tuple_len, ayize_rt_tuple_new,
    ayize_rt_tuple_push, ayize_rt_val_release, ayize_rt_val_retain, AyObject, AyStr, AyValue, KIND_DYNLIST,
    OBJ_EQ, OBJ_ORDER,
    TAG_BOOL, TAG_CLOSURE, TAG_FLOAT, TAG_INT, TAG_LIST, TAG_MAP, TAG_NIL, TAG_OBJECT, TAG_RESULT,
    TAG_SET, TAG_STR, TAG_TUPLE,
};
use std::cell::{Cell, RefCell};

/// Carimbo de ABI deste build da ponte (auditoria M2) — cobre as fontes deste crate, do
/// `ayize-interp` e do `ayize-stdlib` (que a staticlib embute) e as features. O AOT exige-o (e o
/// [`ayize_rt::ABI_STAMP`]) dentro da `libayize_rt_std.a` antes de a ligar.
pub const ABI_STAMP: &str = concat!(
    "AYIZE_RT_STD_ABI_STAMP/v1/ayize-rt-std/",
    env!("CARGO_PKG_VERSION"),
    "/",
    env!("AYIZE_RT_STD_SRC_HASH"),
    "\0"
);

/// Os bytes de [`ABI_STAMP`] embutidos na staticlib (ver `ayize_rt::AYIZE_RT_ABI_STAMP`).
#[no_mangle]
#[used]
pub static AYIZE_RT_STD_ABI_STAMP: [u8; ABI_STAMP.len()] = ayize_rt::stamp_bytes(ABI_STAMP);
use std::rc::Rc;

/// Código de erro genérico de tipo/op inválido (E0510), alinhado com `ayize-interp/src/codes.rs`
/// e `ayize-rt`. Usado quando a fronteira encontra um valor que não consegue marshallar.
const ERR_TYPE: i64 = 510;
/// Índice ou fatia fora dos limites (E0502).
const ERR_INDEX: i64 = 502;
/// `E0539` — handle de objecto (Tensor/Var/Gpt/Frame/…) ou outro valor não-valor-puro a cruzar a
/// fronteira nativa, ainda não suportado (AEP-0022 Fase 2). A ponte acende-o e devolve Nil; a
/// *allow-list* do lowering evita-o à partida, por isso é um caminho defensivo. (Era 598 — que
/// COLIDIA com "regex: backreferences not supported"; agora tem código próprio — painel Guido.)
const ERR_OBJECT_UNSUPPORTED: i64 = 539;

/// Extrai o código numérico `E05xx` de uma mensagem de erro da stdlib (que começa por `E05xx:` ou `[E05xx]`),
/// para reportá-lo via o flag global. Se a mensagem não tiver o prefixo, devolve `ERR_TYPE`.
fn code_of(msg: &str) -> i64 {
    // "E0533: <mensagem>" (ver `crate::codes::err`), ou "[E0533] <mensagem>" quando o erro passou pelo
    // avaliador (`dispatch_builtin_method`, `dispatch_binop`).
    let code = msg.strip_prefix('[').unwrap_or(msg).strip_prefix('E');
    code.and_then(|c| c.get(..4)).and_then(|c| c.parse().ok()).unwrap_or(ERR_TYPE)
}

// ── Marshalling de handles OPACOS (`Value::Object ↔ AyValue::Object`) — AEP-0022 Fase 2 ─────
//
// ## Modelo de tempo de vida
// Um `AyValue::Object` é uma célula `AyObject` refcontada do `ayize-rt` cujo ponteiro opaco é um
// `Box<Value>` (um `Value::Object` cujo `Rc` interior é UM dono partilhado do objecto do
// interpretador). Construir o Object (`value_to_ayvalue` de um `Value::Object`) faz `Box::into_raw`
// de um CLONE do `Value` (que `Rc::clone`a o `data` interior) e cria a célula com `drop_fn =
// object_drop`. Marshallar de volta (`ayize_rt_object_payload` → `&Value`) CLONA o `Value::Object`
// (outra `Rc::clone`) para entregar ao despacho do interpretador — sem mover/consumir a célula.
// `retain`/`release` da célula (feitos pelo codegen ao aliasar/largar o `AyValue`) só mexem no
// refcount da CÉLULA; o `object_drop` corre UMA vez (refcount 0) e larga o `Box<Value>` → solta
// exactamente um dono `Rc`. Aliasar o `AyValue::Object` partilha a MESMA célula → o MESMO objecto
// (igual ao `Rc::clone` do interpretador); sem use-after-free, sem double-free, sem leak.

/// O `drop_fn` da célula `AyObject`: reconstrói o `Box<Value>` a partir do ponteiro opaco e larga-o
/// (soltando um dono `Rc` do objecto do interpretador). Chamado UMA vez pelo `ayize_rt_release`
/// quando a célula chega a refcount 0.
///
/// # Safety
/// `payload` tem de ser um `Box<Value>` tornado cru por `value_to_ayvalue` (via `Box::into_raw`),
/// largado no máximo uma vez (garantido pelo refcount da célula).
unsafe extern "C" fn object_drop(payload: *mut ()) {
    if payload.is_null() {
        return;
    }
    // SAFETY: `payload` veio de `Box::into_raw(Box<Value>)`; reconstruir e largar uma vez.
    unsafe {
        drop(Box::from_raw(payload as *mut Value));
    }
}

/// `Display` de um `AyValue::Object` para o `ay_display` do `ayize-rt` (registado no arranque via
/// `ayize_rt_set_object_display`). Lê o `&Value` da célula e devolve `value::display` numa `AyStr`
/// (+1, que o chamador larga). Espelha `print(<object>)` do interpretador (`<Tensor>`, etc.).
///
/// # Safety
/// `v` tem de ser um `AyValue::Object` válido (a célula guarda um `Box<Value>`).
unsafe extern "C" fn object_display(v: AyValue, nested: bool) -> *mut AyStr {
    if v.tag != TAG_OBJECT {
        return std::ptr::null_mut();
    }
    // SAFETY: o payload da célula é um `Box<Value>` vivo; lê-se por referência (não se consome).
    unsafe {
        let p = ayize_rt_object_payload(v) as *const Value;
        if p.is_null() {
            return std::ptr::null_mut();
        }
        let s = if nested { ayize_interp::value::display_nested(&*p) } else { ayize_interp::value::display(&*p) };
        ayize_rt_str_from(s.as_ptr(), s.len())
    }
}

/// Um operador binário com um `Object` (`b1 == b2`, `b1 + b2`, `tensor * 2`): o `apply_binop` do
/// interpretador. `op` segue os códigos de `ayize_rt::OBJ_EQ`.
///
/// # Safety
/// `a` e `b` têm de ser `AyValue` válidos (emprestados).
unsafe extern "C" fn object_binop(op: i64, a: AyValue, b: AyValue) -> AyValue {
    const ARITH: [BinOp; 6] = [BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::Div, BinOp::Mod, BinOp::Pow];
    const ORDER: [BinOp; 4] = [BinOp::Lt, BinOp::Le, BinOp::Gt, BinOp::Ge];
    let binop = match op {
        OBJ_EQ => Some(&BinOp::Eq),
        n if n >= OBJ_ORDER => ORDER.get((n - OBJ_ORDER) as usize),
        n => usize::try_from(n).ok().and_then(|n| ARITH.get(n)),
    };
    let (Some(binop), Ok(l), Ok(r)) = (binop, ayvalue_to_value(a), ayvalue_to_value(b)) else {
        ayize_rt_set_dyn_error(ERR_TYPE);
        return ayize_rt_box_nil();
    };
    finish(ayize_interp::eval::dispatch_binop(binop, l, r))
}

// ── `bytes` (AEP-0041 F4) ───────────────────────────────────────────────────────────────────
//
// Um `bytes` nativo é a mesma célula `AyObject` dos handles opacos, com um `Value::Bytes` dentro:
// atravessa a ponte sem copiar o buffer, e uma fatia continua a partilhá-lo. O tamanho, o índice e a
// fatia têm uma função cada, para um ciclo sobre os bytes não passar pelo despacho por nome.

/// O `Bytes` de uma célula. `None` se for nula ou de outro tipo.
///
/// # Safety
/// `o` tem de ser nulo ou uma `AyObject` viva criada por esta ponte.
unsafe fn bytes_ref<'a>(o: *const AyObject) -> Option<&'a Bytes> {
    match (o.as_ref()?.payload as *const Value).as_ref()? {
        Value::Bytes(b) => Some(b),
        _ => None,
    }
}

/// Uma célula nova (+1) com este `bytes`.
unsafe fn new_bytes(b: Bytes) -> *mut AyObject {
    value_to_ayvalue(&Value::Bytes(b)).payload as usize as *mut AyObject
}

/// O literal `b"..."`: copia `len` bytes para uma célula nova (+1).
///
/// # Safety
/// `ptr` aponta para `len` bytes (ou `len <= 0`).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_bytes_from(ptr: *const u8, len: i64) -> *mut AyObject {
    let data = if len > 0 { std::slice::from_raw_parts(ptr, len as usize) } else { &[] };
    new_bytes(Bytes::new(data.to_vec()))
}

/// Desembrulha um `bytes` (emprestado, como `ayize_rt_unbox_str`). Outro valor → E0510 e um `bytes`
/// vazio.
///
/// # Safety
/// `v` tem de ser um `AyValue` válido.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_unbox_bytes(v: AyValue) -> *mut AyObject {
    if v.tag == TAG_OBJECT {
        let o = v.payload as usize as *mut AyObject;
        if bytes_ref(o).is_some() {
            return o;
        }
    }
    ayize_rt_set_dyn_error(ERR_TYPE);
    new_bytes(Bytes::new(Vec::new()))
}

/// `b.len()`.
///
/// # Safety
/// Ver [`bytes_ref`].
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_bytes_len(o: *const AyObject) -> i64 {
    bytes_ref(o).map_or(0, |b| b.len() as i64)
}

/// `b[i]`: negativos contam do fim; E0502 fora dos limites.
///
/// # Safety
/// Ver [`bytes_ref`].
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_bytes_get(o: *const AyObject, i: i64) -> i64 {
    let at = bytes_ref(o).and_then(|b| {
        let i = if i < 0 { i.checked_add(b.len() as i64)? } else { i };
        b.get(usize::try_from(i).ok()?)
    });
    match at {
        Some(x) => i64::from(*x),
        None => {
            ayize_rt_set_dyn_error(ERR_INDEX);
            0
        }
    }
}

/// `b[a..c]` / `b[a..=c]`: uma fatia (+1) que partilha o buffer; E0502 fora dos limites.
///
/// # Safety
/// Ver [`bytes_ref`].
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_bytes_slice(o: *const AyObject, a: i64, c: i64, inclusive: i8) -> *mut AyObject {
    let r = match bytes_ref(o) {
        Some(b) => ayize_interp::bytes::index_range(b, a, c, inclusive != 0),
        None => Err(code_msg(ERR_TYPE, "not bytes")),
    };
    match r {
        Ok(v) => value_to_ayvalue(&v).payload as usize as *mut AyObject,
        Err(msg) => {
            ayize_rt_set_dyn_error(code_of(&msg));
            new_bytes(Bytes::new(Vec::new()))
        }
    }
}

/// Regista os callbacks da ponte no `ayize-rt` (o `Display` e os operadores de Objects). Idempotente; chamado pelo
/// código gerado UMA vez no arranque do `main` (antes de correr o corpo), via `ayize_rt_std_init`.
///
/// # Safety
/// FFI; chamado uma vez no arranque.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_std_init() {
    ayize_rt_set_object_display(object_display);
    ayize_rt_set_object_binop(object_binop);
    ayize_rt::ayize_rt_set_foreign_call(foreign_call);
}

/// Fixa as bibliotecas nativas que este executável pode carregar (AEP-0037): as do projecto no momento
/// do `ayize build --native`, separadas por NUL. Os caminhos relativos contam a partir da pasta do
/// executável, como no `ayize build`. Quem não chamar isto fica sem nenhuma.
///
/// # Safety
/// `ptr` aponta para `len` bytes (ou `len <= 0`).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_std_ffi_allow(ptr: *const u8, len: i64) {
    let allow = read_c_str(ptr, len).split('\0').filter(|s| !s.is_empty()).map(str::to_string).collect();
    let base = std::env::current_exe().ok().and_then(|p| p.parent().map(Into::into)).unwrap_or_default();
    ayize_ffi::policy::set(ayize_ffi::policy::Policy { base, allow, needs: Vec::new(), bundled: true });
}

/// Chama uma `Value::NativeClosure` que saiu da stdlib (uma função C de `lib.fn`). As regras são as de
/// [`ayize_rt_method`]: nada corre depois de um erro, e conta como efeito.
///
/// # Safety
/// `obj` é o `Object` criado em [`value_to_ayvalue`]; `args` aponta para `nargs` `AyValue` válidos.
unsafe extern "C" fn foreign_call(obj: AyValue, args: *const AyValue, nargs: i64) -> AyValue {
    if effects_blocked() {
        return ayize_rt_box_nil();
    }
    ayize_rt::ayize_rt_note_effect();
    let _cells = CellsScope::enter(false);
    let (Ok(Value::NativeClosure(f)), Ok(argv)) = (ayvalue_to_value(obj), marshal_args(args, nargs)) else {
        ayize_rt_set_dyn_error(ERR_OBJECT_UNSUPPORTED);
        return ayize_rt_box_nil();
    };
    finish((f.thunk)(&argv))
}

// ── Structs e enums nos métodos das colecções ───────────────────────────────────────────────
//
// `xs.map(make)` corre no interpretador, mas o struct que `make` devolve é uma célula nativa. Não se
// copia para um `Value::Struct`: a cópia deixava de ser o mesmo struct (`a.x = 9` tem de se ver em
// `ps[0].x`). Vai a própria célula, opaca, e volta a sair igual.
//
// Só nos métodos das colecções, das strings e do `Result`, que guardam os elementos, os entregam à função
// ou os comparam. Uma função de módulo (`json.encode`) lê os campos, e o `parallel` muda de thread: aí
// continua o E0539.

thread_local! {
    static CELLS: Cell<bool> = const { Cell::new(false) };
}

/// Diz se os structs e enums passam, até ao fim do bloco. Uma chamada feita por um callback tem o seu.
struct CellsScope(bool);

impl CellsScope {
    fn enter(allowed: bool) -> Self {
        Self(CELLS.replace(allowed))
    }
}

impl Drop for CellsScope {
    fn drop(&mut self) {
        CELLS.set(self.0);
    }
}

/// Uma célula nativa retida (+1) enquanto o `Value` existir.
struct HeldCell(AyValue);

impl Drop for HeldCell {
    fn drop(&mut self) {
        // SAFETY: a célula foi retida em `hold_cell`, e larga-se uma vez.
        unsafe { ayize_rt_val_release(self.0) };
    }
}

impl NativeValue for HeldCell {
    fn same(&self, other: &dyn NativeValue) -> bool {
        // O mesmo struct é igual a si próprio sem lhe ver os campos, como no interpretador.
        // SAFETY: as duas células estão retidas.
        other.as_any().downcast_ref::<HeldCell>().is_some_and(|o| {
            (self.0.tag, self.0.payload) == (o.0.tag, o.0.payload) || unsafe { ayize_rt::ayize_rt_dyn_eq(self.0, o.0) != 0 }
        })
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// # Safety
/// `v` tem de ser um `AyValue` struct ou enum válido.
unsafe fn hold_cell(v: AyValue) -> Value {
    ayize_rt_val_retain(v);
    let name = if v.tag == ayize_rt::TAG_ENUM { "enum" } else { "struct" };
    Value::Object { type_name: Rc::new(name.into()), data: Rc::new(NativeCell(Box::new(HeldCell(v)))) }
}

/// A célula nativa que o objecto guarda, se for uma.
fn held_cell(data: &dyn std::any::Any) -> Option<AyValue> {
    Some(data.downcast_ref::<NativeCell>()?.0.as_any().downcast_ref::<HeldCell>()?.0)
}

// ── O trampolim de closures (AyValue::Closure ↔ Value::NativeClosure) — AEP-0022 Fase 3 ─────
//
// Uma função da stdlib de ordem superior (a lista `map`/`filter`/`reduce`/`find`/`sort_by`/
// `flat_map`, ou `retry.run`) é Rust interpretado que chama o callback pela máquina do
// interpretador (`eval::call`). O callback que cruza a fronteira é uma `AyClosure` NATIVA (um
// `fn_ptr` içado + um ambiente capturado), NÃO uma `Value::Closure` com corpo AST. O trampolim
// embrulha-a num `Value::NativeClosure` cujo thunk, ao ser chamado pelo interpretador com `Value`
// args, (1) marshala os args `Value → AyValue` (cada um +1, que o callee içado consome no `Ret`),
// (2) chama `fn_ptr(env, args…)` (a ABI do AEP-0019: `fn(env: *const (), AyValue…) -> AyValue`),
// (3) marshala o `AyValue` resultado (+1, dono) de volta para `Value` e larga-o. A célula
// `AyClosure` é RETIDA enquanto o `Value::NativeClosure` viver, e largada quando ele cai (o thunk
// é movido para um `NativeClosureGuard` que a liberta no `Drop`) — sem fuga, sem use-after-free.
//
// SEGURANÇA DE THREADS: o ambiente da `AyClosure` é uma célula com refcount NÃO-atómico (i64), por
// isso este trampolim só é seguro chamado na MESMA thread (callbacks SÍNCRONOS: lista HOFs, retry).
// `parallel.map`/`parallel.go` correm o callback em threads-worker → o `to_send` do interpretador
// recusa um `Value::NativeClosure` (não-`Send`) com erro explícito, mantendo o `parallel.*` em
// fallback honesto (o JIT re-corre no interpretador). Ver `ayize-interp/src/parallel.rs`.

/// Guarda da célula `AyClosure` retida pelo trampolim: liberta a +1 quando o `Value::NativeClosure`
/// (e portanto o thunk boxado) cai. UMA célula partilhada por um `Value::NativeClosure`; o `Rc` do
/// `NativeClosure` garante que o `Drop` corre uma só vez.
struct NativeClosureGuard {
    closure: AyValue,
}

impl Drop for NativeClosureGuard {
    fn drop(&mut self) {
        // `closure` é um `AyValue` Closure retido em `ayvalue_to_native_closure`; largá-lo uma vez
        // (governado pelo `Rc` do `NativeClosure`) equilibra exactamente o `retain`.
        // SAFETY: `closure` é uma célula `AyClosure` viva que este guarda reteve (+1) e larga uma vez.
        unsafe { ayize_rt_val_release(self.closure) };
    }
}

/// Marshala um `AyValue` Closure (nativo) → um `Value::NativeClosure` chamável pelo interpretador.
/// RETÉM a célula da closure (+1) para a manter viva durante toda a vida do `Value`; o thunk lê o
/// `fn_ptr`+env e chama-os por arity (1 ou 2 args), marshalando na fronteira. A `arity` é a do
/// chamador (validada em `eval::call`); chama-se sempre com esse nº de args.
///
/// # Safety
/// `clo` tem de ser um `AyValue` `TAG_CLOSURE` válido.
unsafe fn ayvalue_to_native_closure(clo: AyValue) -> Value {
    // Uma função que veio da stdlib volta a ser o valor que era.
    if ayize_rt_closure_fn(clo).is_null() {
        return ayvalue_to_value(ayize_rt_closure_capture(clo, 0)).unwrap_or(Value::Nil);
    }
    // Garante o despachador nativo registado (para `from_send` reconstruir numa worker thread).
    set_native_dispatch(native_dispatch);

    // Retém a célula: o trampolim detém uma referência enquanto o `Value::NativeClosure` viver.
    ayize_rt_val_retain(clo);
    let guard = NativeClosureGuard { closure: clo };
    let fn_ptr_raw = ayize_rt_closure_fn(clo);
    // O ambiente é o ponteiro da própria célula `AyClosure` (o payload do AyValue Closure) — a
    // função içada reembrulha-o num AyValue Closure para ler as capturas (ver `ClosureCall` codegen).
    let env = clo.payload as usize as *const ();
    // A aridade DECLARADA da lambda (`-1` se a célula não a fixou). Um HOF que chame o callback com nº
    // de argumentos diferente tem de FALHAR LIMPO (E0581, como o interpretador) — nunca chamar a ABI
    // errada (lê um parâmetro não passado → UB / null-deref). Ver `ayize_rt_closure_set_arity`.
    let arity = ayize_rt_closure_arity(clo);

    let thunk = move |args: &[Value]| -> Result<Value, String> {
        // O `guard` é movido para dentro do thunk → a célula vive enquanto o thunk viver.
        let _hold = &guard;
        if arity >= 0 && args.len() as i64 != arity {
            return Err(code_msg(
                581,
                &format!("`<lambda>` expects {arity} argument(s), got {}", args.len()),
            ));
        }
        // SAFETY: a fronteira é toda FFI sobre ponteiros válidos (a célula está retida).
        unsafe { invoke_native_closure(fn_ptr_raw, env, args) }
    };

    // Snapshot SEND-SAFE (para `parallel.*`): extrai o `fn_ptr` (endereço, `Send`) + as capturas
    // marshaladas para `Value` (deep-copyáveis por `to_send`). Cada worker recebe uma CÓPIA das
    // capturas e reconstrói o ambiente nativo THREAD-LOCAL via `native_dispatch` (por-chamada) —
    // nunca partilha a célula de refcount NÃO-atómico. Se ALGUMA captura não marshalar (ex.: um
    // Object não-`Send`), marca-se NÃO-snapshotável (`fn_ptr=0`) → `to_send` recusa → fallback.
    let n = ayize_rt_closure_n_captures(clo);
    let mut captures: Vec<Value> = Vec::with_capacity(n.max(0) as usize);
    let mut snapshotable = n >= 0;
    let _cells = CellsScope::enter(false); // uma célula nativa não muda de thread
    for i in 0..n {
        let cap = ayize_rt_closure_capture(clo, i); // *borrow* (não retém)
        match ayvalue_to_value(cap) {
            Ok(v) => captures.push(v),
            Err(_) => {
                snapshotable = false;
                break;
            }
        }
    }
    let (fn_ptr, captures) = if snapshotable {
        (fn_ptr_raw as usize, captures)
    } else {
        (0usize, Vec::new())
    };

    Value::NativeClosure(Rc::new(NativeClosure { thunk: Box::new(thunk), fn_ptr, captures, arity, held: None }))
}

/// O despachador nativo (instalado em `ayize-interp` via `set_native_dispatch`). Reconstrói um
/// ambiente `AyClosure` THREAD-LOCAL a partir das `captures` (uma cópia fresca por chamada, nunca
/// partilhada entre threads), chama a função içada `fn_ptr` com `args`, e marshala o resultado. É o
/// caminho de chamada de um `NativeClosure` RECONSTRUÍDO numa worker (`from_send`) — seguro porque
/// cada worker tem a sua cópia das capturas e o env nativo é local à chamada (refcount não-atómico
/// nunca atravessa threads).
fn native_dispatch(fn_ptr: usize, captures: &[Value], args: &[Value]) -> Result<Value, String> {
    if fn_ptr == 0 {
        return Err(code_msg(ERR_TYPE, "native callback has a null function pointer"));
    }
    unsafe {
        let clo = ayize_rt_closure_new(fn_ptr as *const (), captures.len() as i64);
        for c in captures {
            let cv = value_to_ayvalue(c);
            ayize_rt_closure_set_capture(clo, cv); // retém a captura (+1)
            ayize_rt_val_release(cv); // larga a +1 temporária → a célula fica dona
        }
        let env = clo.payload as usize as *const ();
        let r = invoke_native_closure(fn_ptr as *const (), env, args);
        ayize_rt_val_release(clo); // larga a célula reconstruída (a sua +1 do `new`)
        r
    }
}

/// Invoca o `fn_ptr` nativo (`fn(env, AyValue…) -> AyValue`) com os `args` já marshalados (+1 cada,
/// consumidos pelo callee no `Ret`), e marshala o resultado de volta. Suporta arity 1 e 2 (as únicas
/// das HOFs de lista + retry: `map`/`filter`/`find`/`sort_by`/`flat_map` = 1; `reduce` = 2). Um
/// `Err` do callback (flag de erro nativo aceso) propaga-se como `Err(String)` para o interpretador.
///
/// # Safety
/// `fn_ptr` é uma função içada válida com a ABI das closures; `env` é a célula `AyClosure` viva.
unsafe fn invoke_native_closure(
    fn_ptr: *const (),
    env: *const (),
    args: &[Value],
) -> Result<Value, String> {
    if fn_ptr.is_null() {
        return Err(code_msg(ERR_TYPE, "native callback has a null function pointer"));
    }
    // Marshala cada arg `Value → AyValue` (+1, dono); o callee içado consome a +1 no seu `Ret`.
    let mut av: Vec<AyValue> = Vec::with_capacity(args.len());
    for a in args {
        av.push(value_to_ayvalue(a));
    }
    // Limpa o flag de erro antes de chamar, para distinguir um erro DO CALLBACK do estado anterior.
    // Mas PRESERVA um erro PRÉ-EXISTENTE (`prior`): no AOT a execução continua após um erro (o flag
    // só é verificado no fim), por isso um HOF que corra DEPOIS de uma chamada de ponte falhada não
    // pode apagar esse erro em silêncio — senão o programa terminaria com exit 0 (painel: honestidade).
    let prior = ayize_rt::ayize_rt_dyn_error();
    ayize_rt_dyn_error_clear();
    let result = match av.len() {
        0 => {
            let f: unsafe extern "C" fn(*const ()) -> AyValue = std::mem::transmute(fn_ptr);
            f(env)
        }
        1 => {
            let f: unsafe extern "C" fn(*const (), AyValue) -> AyValue = std::mem::transmute(fn_ptr);
            f(env, av[0])
        }
        2 => {
            let f: unsafe extern "C" fn(*const (), AyValue, AyValue) -> AyValue =
                std::mem::transmute(fn_ptr);
            f(env, av[0], av[1])
        }
        n => {
            // Liberta as +1 marshaladas (não foram consumidas por nenhum callee).
            for v in &av {
                ayize_rt_val_release(*v);
            }
            return Err(code_msg(ERR_TYPE, &format!("native callback arity {n} unsupported")));
        }
    };
    // Se o callback acendeu o flag de erro (ex.: overflow, `?` sobre Err), propaga-o.
    let code = ayize_rt::ayize_rt_dyn_error();
    if code != 0 {
        ayize_rt_dyn_error_clear();
        // não perde um erro anterior (do AOT) por reportar o do callback.
        if prior != 0 {
            ayize_rt_set_dyn_error(prior);
        }
        ayize_rt_val_release(result);
        return Err(code_msg(code, "error inside native callback"));
    }
    // O callback correu sem erro próprio → restaura qualquer erro PRÉ-EXISTENTE para não o engolir.
    if prior != 0 {
        ayize_rt_set_dyn_error(prior);
    }
    // Marshala o resultado (+1, dono) de volta para `Value` e larga a +1.
    let out = match ayvalue_to_value(result) {
        Ok(v) => Ok(v),
        Err(c) => Err(code_msg(c, "native callback returned a non-marshalable value")),
    };
    ayize_rt_val_release(result);
    out
}

/// Formata uma mensagem de erro com o prefixo do código (`E05xx: …`) para o interpretador a
/// reconverter via `code_of` se voltar a cruzar a fronteira.
fn code_msg(code: i64, msg: &str) -> String {
    format!("E{code:04}: {msg}")
}

/// Lê os bytes UTF-8 de uma `AyStr` (ponteiro do payload de um `AyValue` Str) para uma `String`.
///
/// # Safety
/// `s` tem de apontar para uma `AyStr` válida.
unsafe fn read_ay_str(s: *const AyStr) -> String {
    let len = ayize_rt_str_len(s) as usize;
    if len == 0 {
        return String::new();
    }
    let bytes = std::slice::from_raw_parts(ayize_rt_str_bytes(s), len);
    String::from_utf8_lossy(bytes).into_owned()
}

/// Marshala um `AyValue` (nativo) → `Value` (do interpretador), recursivamente para colecções.
/// `Err(code)` se o valor estiver fora do conjunto valor-puro (Object/Closure/Enum/Struct/lista
/// escalar não-*tagged*) — o chamador acende o flag de erro e devolve Nil.
///
/// # Safety
/// Os payloads de heap (`Str`/`List`/`Map`/`Set`/`Result`) têm de apontar para objectos válidos.
unsafe fn ayvalue_to_value(v: AyValue) -> Result<Value, i64> {
    match v.tag {
        TAG_INT => Ok(Value::Int(v.payload)),
        TAG_FLOAT => Ok(Value::Float(f64::from_bits(v.payload as u64))),
        TAG_BOOL => Ok(Value::Bool(v.payload != 0)),
        TAG_NIL => Ok(Value::Nil),
        TAG_STR => {
            let s = v.payload as usize as *const AyStr;
            Ok(Value::Str(Rc::new(read_ay_str(s))))
        }
        TAG_LIST => {
            let l = v.payload as usize as *mut ayize_rt::AyList;
            // Só listas DINÂMICAS (`KIND_DYNLIST`, elementos *tagged*) se conseguem marshallar — uma
            // lista escalar crua não guarda o tipo do elemento por-slot (o lowering converte-a numa
            // dinâmica antes de a passar; ver `ayize_rt_scalar_list_to_dyn`).
            if (*(l as *const ayize_rt::AyHeader)).kind != KIND_DYNLIST {
                return Err(ERR_TYPE);
            }
            let n = ayize_rt_dyn_list_len(l);
            let mut out = Vec::with_capacity(n as usize);
            for i in 0..n {
                out.push(ayvalue_to_value(ayize_rt_dyn_list_get(l, i))?);
            }
            Ok(Value::list(out))
        }
        TAG_MAP => {
            let m = v.payload as usize as *const ayize_rt::AyMap;
            let n = ayize_rt_map_len(m);
            let mut out = Vec::with_capacity(n as usize);
            for i in 0..n {
                let k = ayize_rt_map_key_at(m, i); // Str (RETIDO — libertado a seguir)
                let key = if k.tag == TAG_STR {
                    read_ay_str(k.payload as usize as *const AyStr)
                } else {
                    String::new()
                };
                ayize_rt_val_release(k);
                let val = ayvalue_to_value(ayize_rt_map_val_at(m, i))?;
                out.push((key, val));
            }
            Ok(Value::Map(Rc::new(RefCell::new(out.into()))))
        }
        TAG_SET => {
            let s = v.payload as usize as *const ayize_rt::AySet;
            let n = ayize_rt_set_len(s);
            let mut out = Vec::with_capacity(n as usize);
            for i in 0..n {
                let e = ayize_rt_set_elem_at(s, i); // RETIDO — libertado a seguir
                let val = ayvalue_to_value(e);
                ayize_rt_val_release(e);
                out.push(val?);
            }
            Ok(Value::Set(Rc::new(RefCell::new(out.into()))))
        }
        TAG_RESULT => {
            let is_ok = ayize_rt_result_is_ok(v) != 0;
            let payload = ayize_rt_result_payload(v); // *borrow*
            let inner = ayvalue_to_value(payload)?;
            Ok(Value::Result(is_ok, Rc::new(inner)))
        }
        // Object (handle opaco: Tensor/Var/Frame/… — AEP-0022 Fase 2): a célula guarda um
        // `Box<Value>` (um `Value::Object`); CLONA-mo-lo (`Rc::clone` do `data` interior) para o
        // entregar ao despacho do interpretador, SEM consumir a célula (que continua dona).
        TAG_OBJECT => {
            let p = ayize_rt_object_payload(v) as *const Value;
            if p.is_null() {
                return Err(ERR_TYPE);
            }
            Ok((*p).clone())
        }
        // Closure nativa (callback do backend compilado, AEP-0022 Fase 3): embrulha-a num
        // `Value::NativeClosure` (trampolim) — chamável pela stdlib interpretada (`map`/`reduce`/
        // `retry`). RETÉM a célula (vive enquanto o `Value` viver).
        TAG_CLOSURE => Ok(ayvalue_to_native_closure(v)),
        // Tuplo (AEP-0022 — TAG_TUPLE): reconstrói `Value::Tuple` elemento-a-elemento (recursivo).
        // Caminho dos métodos da stdlib que devolvem tuplos (`TcpListener.accept`→`(stream, peer)`,
        // `UdpSocket.recv`→`(bytes, from)`) e do destructuring `let (a, b) = ...` sobre o resultado.
        TAG_TUPLE => {
            let n = ayize_rt_tuple_len(v);
            let mut out = Vec::with_capacity(n.max(0) as usize);
            for i in 0..n {
                let e = ayize_rt_tuple_get(v, i); // RETIDO — libertado a seguir
                let val = ayvalue_to_value(e);
                ayize_rt_val_release(e);
                out.push(val?);
            }
            Ok(Value::Tuple(Rc::new(out)))
        }
        ayize_rt::TAG_STRUCT | ayize_rt::TAG_ENUM if CELLS.get() => Ok(hold_cell(v)),
        // Um struct ou enum fora dos métodos das colecções, e qualquer outro tag.
        _ => Err(ERR_OBJECT_UNSUPPORTED),
    }
}

/// Marshala um `Value` (do interpretador) → `AyValue` (nativo). O resultado é um `AyValue` que o
/// chamador DETÉM (+1 do payload de heap) — libertado por `ayize_rt_val_release`. Para um valor
/// fora do conjunto valor-puro (Object/Closure/Module/…) acende o flag de erro e devolve Nil.
///
/// # Safety
/// FFI / chama construtores `ayize_rt_*` que alocam.
unsafe fn value_to_ayvalue(v: &Value) -> AyValue {
    match v {
        Value::Int(n) => ayize_rt_box_int(*n),
        Value::Float(x) => ayize_rt_box_float(*x),
        Value::Bool(b) => ayize_rt_box_bool(i8::from(*b)),
        Value::Nil => ayize_rt_box_nil(),
        Value::Str(s) => {
            let raw = ayize_rt_str_from(s.as_ptr(), s.len());
            let av = ayize_rt_box_str(raw); // retém (+1)
            ayize_rt_release_obj(raw as *mut u8); // larga a +1 do `str_from` → o AyValue fica +1
            av
        }
        Value::List(xs) => {
            let borrow = xs.borrow();
            let l = ayize_rt_dyn_list_new(borrow.len() as i64);
            for (i, e) in borrow.iter().enumerate() {
                let ev = value_to_ayvalue(e);
                ayize_rt_dyn_list_init(l, i as i64, ev); // retém o elemento (+1)
                ayize_rt_val_release(ev); // larga a +1 do temporário → a lista fica dona
            }
            let av = ayize_rt_box_list(l);
            ayize_rt_release_obj(l as *mut u8);
            av
        }
        Value::Map(pairs) => {
            let borrow = pairs.borrow();
            let m = ayize_rt_map_new();
            for (k, val) in borrow.iter() {
                let key = ayize_rt_str_from(k.as_ptr(), k.len());
                let vv = value_to_ayvalue(val);
                ayize_rt_map_insert(m, key, vv); // retém chave + valor
                ayize_rt_release_obj(key as *mut u8); // larga a +1 da chave temporária
                ayize_rt_val_release(vv); // larga a +1 do valor temporário
            }
            let av = ayize_rt_box_map(m);
            ayize_rt_release_obj(m as *mut u8);
            av
        }
        Value::Set(elems) => {
            let borrow = elems.borrow();
            let s = ayize_rt_set_new();
            for e in borrow.iter() {
                let ev = value_to_ayvalue(e);
                ayize_rt_set_add(s, ev); // retém o elemento (+1)
                ayize_rt_val_release(ev); // larga a +1 do temporário
            }
            let av = ayize_rt_box_set(s);
            ayize_rt_release_obj(s as *mut u8);
            av
        }
        Value::Result(is_ok, inner) => {
            let iv = value_to_ayvalue(inner);
            let av = if *is_ok {
                ayize_rt_result_ok(iv) // retém o interior (+1)
            } else {
                ayize_rt_result_err(iv)
            };
            ayize_rt_val_release(iv); // larga a +1 do interior temporário
            av
        }
        // Object (handle opaco: Tensor/Var/Frame/… — AEP-0022 Fase 2): boxa um CLONE do
        // `Value::Object` (que `Rc::clone`a o `data` interior, dando UM dono partilhado) atrás de um
        // ponteiro opaco numa célula `AyObject` com `drop_fn = object_drop`. O `AyValue` resultante
        // detém a célula (+1); aliasá-lo partilha o MESMO objecto; `release` a 0 larga o `Box<Value>`.
        // Um `bytes` vai na mesma célula: o clone partilha o buffer (`Arc`).
        Value::Object { .. } | Value::Bytes(_) => {
            if let Value::Object { data, .. } = v {
                if let Some(cell) = held_cell(data.as_ref()) {
                    ayize_rt_val_retain(cell);
                    return cell;
                }
            }
            let boxed: Box<Value> = Box::new(v.clone());
            let payload = Box::into_raw(boxed) as *mut ();
            ayize_rt_object_new(payload, object_drop)
        }
        // Uma função que a stdlib devolve (`lib.fn` do `ffi`): uma closure nativa que a guarda numa
        // célula `AyObject` e a chama por `foreign_call`.
        Value::NativeClosure(_) => {
            let obj = ayize_rt_object_new(Box::into_raw(Box::new(v.clone())) as *mut (), object_drop);
            let c = ayize_rt::closure_foreign_new(obj);
            ayize_rt_val_release(obj); // a closure ficou dona
            c
        }
        // Tuplo (AEP-0022 — TAG_TUPLE): constrói uma célula `AyTuple` elemento-a-elemento (recursivo).
        // `ayize_rt_tuple_new` devolve já o `AyValue` dono (refcount 1); cada `push` retém o elemento,
        // por isso libertamos o temporário a seguir (o tuplo fica dono) — disciplina igual à `List`.
        Value::Tuple(xs) => {
            let t = ayize_rt_tuple_new(xs.len() as i64);
            for e in xs.iter() {
                let ev = value_to_ayvalue(e);
                ayize_rt_tuple_push(t, ev); // retém o elemento (+1)
                ayize_rt_val_release(ev); // larga a +1 do temporário → o tuplo fica dono
            }
            t
        }
        // Struct/Enum/Closure/Module/… → fora do valor-puro/objecto/tuplo (fallback honesto).
        _ => {
            ayize_rt_set_dyn_error(ERR_OBJECT_UNSUPPORTED);
            ayize_rt_box_nil()
        }
    }
}

/// `ayize_rt_release` reexposto com um nome local (o símbolo público do `ayize-rt` é `unsafe`).
///
/// # Safety
/// `obj` tem de apontar para um objecto refcontado válido (ou ser nulo → no-op).
unsafe fn ayize_rt_release_obj(obj: *mut u8) {
    ayize_rt::ayize_rt_release(obj);
}

/// Lê uma string-constante `(ptr, len)` do código gerado para um `&str`.
///
/// # Safety
/// `ptr` aponta para `len` bytes UTF-8 válidos (ou `len <= 0`).
unsafe fn read_c_str<'a>(ptr: *const u8, len: i64) -> &'a str {
    if ptr.is_null() || len <= 0 {
        return "";
    }
    let bytes = std::slice::from_raw_parts(ptr, len as usize);
    std::str::from_utf8(bytes).unwrap_or("")
}

/// Marshala os `nargs` argumentos nativos para um `Vec<Value>` do interpretador.
///
/// # Safety
/// `args` aponta para `nargs` `AyValue` válidos.
unsafe fn marshal_args(args: *const AyValue, nargs: i64) -> Result<Vec<Value>, i64> {
    let n = if nargs < 0 { 0 } else { nargs as usize };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(ayvalue_to_value(*args.add(i))?);
    }
    Ok(out)
}

/// Converte o `Result<Value, String>` devolvido pela stdlib num `AyValue`: em `Ok(v)` marshala
/// `v`; em `Err(msg)` acende o flag de erro com o código `E05xx` da mensagem e devolve Nil.
///
/// # Safety
/// FFI.
unsafe fn finish(r: Result<Value, String>) -> AyValue {
    match r {
        Ok(v) => value_to_ayvalue(&v),
        Err(msg) => {
            ayize_rt_set_dyn_error(code_of(&msg));
            ayize_rt_box_nil()
        }
    }
}

/// `true` se já há um erro de runtime pendente (ver `ayize_rt::ayize_rt_error_pending`): o flag
/// dinâmico, ou o flag de operações verificadas que o código gerado copia para o runtime antes de
/// cada chamada à ponte (`ayize_rt_note_checked_flag`).
fn effects_blocked() -> bool {
    ayize_rt::ayize_rt_error_pending() != 0
}

/// **Chamada de função de módulo:** `module.func(args...)` — ex.: `math.sqrt(x)`, `json.parse(s)`.
///
/// Resolve o módulo + a função pelo MESMO despacho do interpretador (`load_module(module)` +
/// `items.get(func)` → o `NativeFn`), marshala cada `AyValue` arg → `Value`, chama-o e marshala o
/// `Value` resultado → `AyValue`. `Err` da stdlib → flag de erro + Nil. Um arg fora do valor-puro
/// (Object/…) → flag E0539 + Nil. Devolve um `AyValue` que o chamador DETÉM (libertado por
/// `ayize_rt_val_release`).
///
/// # Safety
/// `module`/`func` apontam para strings-constantes UTF-8 (`mlen`/`flen` bytes); `args` para
/// `nargs` `AyValue` válidos. Chamada pelo código gerado (JIT/AOT).
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_call(
    module: *const u8,
    mlen: i64,
    func: *const u8,
    flen: i64,
    args: *const AyValue,
    nargs: i64,
) -> AyValue {
    // Auditoria C2: depois de um erro de runtime (overflow/div0/índice OOB/erro dinâmico), NENHUMA
    // função da stdlib corre — o interpretador teria parado no erro; executar um efeito (fs/os/http/
    // sql) aqui seria agir com valores errados. Devolve Nil sem tocar no flag (o erro original fica).
    if effects_blocked() {
        return ayize_rt_box_nil();
    }
    // Pode ter efeitos (fs/os/http/sql/print): o JIT não pode re-executar depois disto.
    ayize_rt::ayize_rt_note_effect();
    let mname = read_c_str(module, mlen);
    let fname = read_c_str(func, flen);
    let _cells = CellsScope::enter(false);

    let argv = match marshal_args(args, nargs) {
        Ok(a) => a,
        Err(code) => {
            ayize_rt_set_dyn_error(code);
            return ayize_rt_box_nil();
        }
    };

    // Despacho REUTILIZADO — exactamente como `eval.rs`: `load_module` → `items.get` → chama.
    let module_val = match ayize_interp::modules::load_module(mname) {
        Some(m) => m,
        None => {
            ayize_rt_set_dyn_error(ERR_TYPE); // módulo desconhecido (a allow-list não devia permitir)
            return ayize_rt_box_nil();
        }
    };
    let Value::Module { items, .. } = &module_val else {
        ayize_rt_set_dyn_error(ERR_TYPE);
        return ayize_rt_box_nil();
    };
    let result = match items.get(fname) {
        Some(Value::NativeFn(nf)) => nf(&argv),
        Some(Value::Native(nf)) => Ok(nf(&argv)),
        _ => {
            ayize_rt_set_dyn_error(ERR_TYPE); // membro inexistente / não-chamável
            return ayize_rt_box_nil();
        }
    };
    finish(result)
}

/// **Chamada de método de objecto opaco:** `recv.method(args...)` — ex.: `dt.millis()`.
///
/// FASE 1 só suporta receptores de VALOR-PURO (sem `Object`). Um receptor `Object` (Tensor/Frame/
/// …) é Fase 2 → a ponte acende E0539 e devolve Nil. Os métodos sobre tipos de valor (Str/List/
/// Map/Set) já são tratados pelo lowering como instruções nativas dedicadas, por isso esta função
/// existe principalmente para fechar a ABI (e o caminho Fase 2). Reutiliza `call_method` quando o
/// receptor é, de facto, um `Object`.
///
/// # Safety
/// `name` aponta para `nlen` bytes UTF-8; `args` para `nargs` `AyValue` válidos.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_method(
    recv: AyValue,
    name: *const u8,
    nlen: i64,
    args: *const AyValue,
    nargs: i64,
) -> AyValue {
    // Auditoria C2: idem `ayize_rt_call` — nenhum método (efeitoso ou não) corre depois de um erro.
    if effects_blocked() {
        return ayize_rt_box_nil();
    }
    ayize_rt::ayize_rt_note_effect(); // idem `ayize_rt_call`
    let _mname = read_c_str(name, nlen);
    let _cells = CellsScope::enter(recv.tag != TAG_OBJECT);
    let recv_val = match ayvalue_to_value(recv) {
        Ok(v) => v,
        Err(code) => {
            ayize_rt_set_dyn_error(code);
            return ayize_rt_box_nil();
        }
    };
    let argv = match marshal_args(args, nargs) {
        Ok(a) => a,
        Err(code) => {
            ayize_rt_set_dyn_error(code);
            return ayize_rt_box_nil();
        }
    };
    // Handle OPACO (Tensor/Var/Frame/… — Fase 2): despacha por `call_method`.
    if let Value::Object { type_name, data } = &recv_val {
        match ayize_interp::modules::call_method(type_name, _mname, data, &argv) {
            Some(r) => return finish(r),
            None => {
                ayize_rt_set_dyn_error(ERR_TYPE); // método inexistente (E0542 no interp)
                return ayize_rt_box_nil();
            }
        }
    }
    // Métodos built-in de ordem superior sobre COLECÇÕES (lista/conjunto/mapa) — AEP-0022 Fase 3:
    //   `xs.map(f)` / `xs.filter(f)` / `xs.reduce(f, init)` / `xs.find(f)` / `xs.sort_by(f)` /
    //   `xs.flat_map(f)` / `xs.position(f)` …
    // O callback `f` chegou nos `argv` como um `Value::NativeClosure` (trampolim). Despachamos pelo
    // MESMO `builtin_method` do interpretador (`dispatch_builtin_method`), que corre a lógica de
    // `map`/`filter`/… chamando o callback por elemento — equivalência por construção.
    // Inclui `Value::Str` (AEP-0019 Fase 1: métodos de string no backend compilado — upper/lower/
    // len/trim/split/contains/… — pela MESMA `dispatch_builtin_method` → `str_method` do interp).
    // E `Value::Result` (AEP-0060): `r.map(f)`/`and_then`/`map_err`.
    if matches!(
        recv_val,
        Value::List(_) | Value::Set(_) | Value::Map(_) | Value::Str(_) | Value::Bytes(_) | Value::Result(..)
    ) {
        return finish(ayize_interp::eval::dispatch_builtin_method(&recv_val, _mname, &argv));
    }
    // Um valor sem métodos (um número): o código do interpretador.
    ayize_rt_set_dyn_error(543);
    ayize_rt_box_nil()
}

#[cfg(test)]
mod tests;
