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
//! do valor-puro) acende E0598 (handles de objecto = Fase 2) e devolve `Nil`. O lowering evita
//! isto à partida pela *allow-list* de funções valor-puro (ver `ayize-compiler`).

use ayize_interp::value::Value;
use ayize_rt::{
    ayize_rt_box_bool, ayize_rt_box_float, ayize_rt_box_int, ayize_rt_box_list, ayize_rt_box_map,
    ayize_rt_box_nil, ayize_rt_box_set, ayize_rt_box_str, ayize_rt_dyn_list_get,
    ayize_rt_dyn_list_init, ayize_rt_dyn_list_len, ayize_rt_dyn_list_new, ayize_rt_map_insert,
    ayize_rt_map_key_at, ayize_rt_map_len, ayize_rt_map_new, ayize_rt_map_val_at,
    ayize_rt_object_new, ayize_rt_object_payload, ayize_rt_result_err, ayize_rt_result_is_ok,
    ayize_rt_result_ok, ayize_rt_result_payload, ayize_rt_set_add, ayize_rt_set_elem_at,
    ayize_rt_set_len, ayize_rt_set_new, ayize_rt_set_dyn_error, ayize_rt_set_object_display,
    ayize_rt_str_bytes, ayize_rt_str_from, ayize_rt_str_len, ayize_rt_val_release, AyStr, AyValue,
    KIND_DYNLIST, TAG_BOOL, TAG_FLOAT, TAG_INT, TAG_LIST, TAG_MAP, TAG_NIL, TAG_OBJECT, TAG_RESULT,
    TAG_SET, TAG_STR,
};
use std::cell::RefCell;
use std::rc::Rc;

/// Código de erro genérico de tipo/op inválido (E0510), alinhado com `ayize-interp/src/codes.rs`
/// e `ayize-rt`. Usado quando a fronteira encontra um valor que não consegue marshallar.
const ERR_TYPE: i64 = 510;
/// `E0598` — handle de objecto (Tensor/Var/Gpt/Frame/…) ou outro valor não-valor-puro a cruzar a
/// fronteira nativa, ainda não suportado (AEP-0022 Fase 2). A ponte acende-o e devolve Nil; a
/// *allow-list* do lowering evita-o à partida, por isso é um caminho defensivo.
const ERR_OBJECT_UNSUPPORTED: i64 = 598;

/// Extrai o código numérico `E05xx` de uma mensagem de erro da stdlib (que começa por `E05xx:`),
/// para reportá-lo via o flag global. Se a mensagem não tiver o prefixo, devolve `ERR_TYPE`.
fn code_of(msg: &str) -> i64 {
    // formato típico: "E0533: <mensagem>" (ver `crate::codes::err`).
    let bytes = msg.as_bytes();
    if bytes.len() >= 5 && bytes[0] == b'E' {
        if let Ok(n) = msg[1..5].parse::<i64>() {
            return n;
        }
    }
    ERR_TYPE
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
extern "C" fn object_drop(payload: *mut ()) {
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
extern "C" fn object_display(v: AyValue) -> *mut AyStr {
    if v.tag != TAG_OBJECT {
        return std::ptr::null_mut();
    }
    // SAFETY: o payload da célula é um `Box<Value>` vivo; lê-se por referência (não se consome).
    unsafe {
        let p = ayize_rt_object_payload(v) as *const Value;
        if p.is_null() {
            return std::ptr::null_mut();
        }
        let s = ayize_interp::value::display(&*p);
        ayize_rt_str_from(s.as_ptr(), s.len())
    }
}

/// Regista os callbacks da ponte no `ayize-rt` (o `Display` de Objects). Idempotente; chamado pelo
/// código gerado UMA vez no arranque do `main` (antes de correr o corpo), via `ayize_rt_std_init`.
///
/// # Safety
/// FFI; chamado uma vez no arranque.
#[no_mangle]
pub unsafe extern "C" fn ayize_rt_std_init() {
    ayize_rt_set_object_display(object_display);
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
            Ok(Value::List(Rc::new(RefCell::new(out))))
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
            Ok(Value::Map(Rc::new(RefCell::new(out))))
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
            Ok(Value::Set(Rc::new(RefCell::new(out))))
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
        // Enum/Struct/Closure e qualquer outro tag → fora do valor-puro/objecto (Fase 3).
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
        Value::Object { .. } => {
            let boxed: Box<Value> = Box::new(v.clone());
            let payload = Box::into_raw(boxed) as *mut ();
            ayize_rt_object_new(payload, object_drop)
        }
        // Tuple/Struct/Enum/Closure/Module/… → fora do valor-puro/objecto (Fase 3).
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

/// **Chamada de função de módulo:** `module.func(args...)` — ex.: `math.sqrt(x)`, `json.parse(s)`.
///
/// Resolve o módulo + a função pelo MESMO despacho do interpretador (`load_module(module)` +
/// `items.get(func)` → o `NativeFn`), marshala cada `AyValue` arg → `Value`, chama-o e marshala o
/// `Value` resultado → `AyValue`. `Err` da stdlib → flag de erro + Nil. Um arg fora do valor-puro
/// (Object/…) → flag E0598 + Nil. Devolve um `AyValue` que o chamador DETÉM (libertado por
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
    let mname = read_c_str(module, mlen);
    let fname = read_c_str(func, flen);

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
/// …) é Fase 2 → a ponte acende E0598 e devolve Nil. Os métodos sobre tipos de valor (Str/List/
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
    let _mname = read_c_str(name, nlen);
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
    // FASE 1: só receptores `Object` chegam aqui pela stdlib — e esses são Fase 2.
    if let Value::Object { type_name, data } = &recv_val {
        match ayize_interp::modules::call_method(type_name, _mname, data, &argv) {
            Some(r) => return finish(r),
            None => {
                ayize_rt_set_dyn_error(ERR_TYPE); // método inexistente (E0542 no interp)
                return ayize_rt_box_nil();
            }
        }
    }
    // Receptor de valor sem método via call_method (lowering trata-os nativamente) → defensivo.
    ayize_rt_set_dyn_error(ERR_OBJECT_UNSUPPORTED);
    ayize_rt_box_nil()
}

#[cfg(test)]
mod tests;
