//! Testes da ponte de marshalling (AEP-0022 Fase 1): round-trip `AyValue ↔ Value`, algumas
//! chamadas reais (`math.sqrt`, `json.parse`/`to_string`, `stats.mean`, `encoding.base64_*`,
//! `hash.sha256_hex`) e leak-freeness (o `live_count` regressa à linha de base).

use super::*;
use ayize_rt::{ayize_rt_dyn_error, ayize_rt_dyn_error_clear, ayize_rt_live_count, ayize_rt_val_tag};

/// Chama `module.func` pela ponte com `argv` (cada um já um `AyValue`). Limpa o flag de erro
/// antes; o chamador é dono do resultado (liberta-o).
unsafe fn call(module: &str, func: &str, argv: &[AyValue]) -> AyValue {
    ayize_rt_dyn_error_clear();
    ayize_rt_call(
        module.as_ptr(),
        module.len() as i64,
        func.as_ptr(),
        func.len() as i64,
        argv.as_ptr(),
        argv.len() as i64,
    )
}

#[test]
fn marshal_scalar_roundtrip() {
    unsafe {
        for v in [
            ayize_rt_box_int(42),
            ayize_rt_box_float(3.5),
            ayize_rt_box_bool(1),
            ayize_rt_box_nil(),
        ] {
            let val = ayvalue_to_value(v).unwrap();
            let back = value_to_ayvalue(&val);
            assert_eq!(ayize_rt_val_tag(back), ayize_rt_val_tag(v));
            ayize_rt_val_release(back);
            ayize_rt_val_release(v);
        }
    }
}

#[test]
fn marshal_str_roundtrip() {
    unsafe {
        let raw = ayize_rt_str_from("hello".as_ptr(), 5);
        let v = ayize_rt_box_str(raw);
        ayize_rt::ayize_rt_release(raw as *mut u8);
        let val = ayvalue_to_value(v).unwrap();
        match &val {
            Value::Str(s) => assert_eq!(&***s, "hello"),
            _ => panic!("expected Str"),
        }
        let back = value_to_ayvalue(&val);
        let back_val = ayvalue_to_value(back).unwrap();
        assert!(matches!(back_val, Value::Str(ref s) if &***s == "hello"));
        ayize_rt_val_release(v);
        ayize_rt_val_release(back);
    }
}

#[test]
fn marshal_list_and_map_roundtrip() {
    unsafe {
        // Value::List([1, 2.5, "x"]) → AyValue → Value
        let val = Value::list(vec![
            Value::Int(1),
            Value::Float(2.5),
            Value::Str(Rc::new("x".to_string())),
        ]);
        let av = value_to_ayvalue(&val);
        let back = ayvalue_to_value(av).unwrap();
        match &back {
            Value::List(xs) => {
                let xs = xs.borrow();
                assert_eq!(xs.len(), 3);
                assert!(matches!(xs[0], Value::Int(1)));
                assert!(matches!(xs[1], Value::Float(f) if (f - 2.5).abs() < 1e-12));
                assert!(matches!(xs[2], Value::Str(ref s) if &***s == "x"));
            }
            _ => panic!("expected List"),
        }
        ayize_rt_val_release(av);

        // Value::Map({"a": 1}) round-trip preserva chave + valor + ordem.
        let m = Value::Map(Rc::new(RefCell::new(vec![
            ("a".to_string(), Value::Int(1)),
            ("b".to_string(), Value::Bool(true)),
        ].into())));
        let mv = value_to_ayvalue(&m);
        let mback = ayvalue_to_value(mv).unwrap();
        match &mback {
            Value::Map(pairs) => {
                let p = pairs.borrow();
                assert_eq!(p.len(), 2);
                assert_eq!(p[0].0, "a");
                assert!(matches!(p[0].1, Value::Int(1)));
                assert_eq!(p[1].0, "b");
                assert!(matches!(p[1].1, Value::Bool(true)));
            }
            _ => panic!("expected Map"),
        }
        ayize_rt_val_release(mv);
    }
}

#[test]
fn call_math_sqrt() {
    unsafe {
        let arg = ayize_rt_box_float(16.0);
        let r = call("math", "sqrt", &[arg]);
        assert_eq!(ayize_rt_dyn_error(), 0);
        let val = ayvalue_to_value(r).unwrap();
        assert!(matches!(val, Value::Float(f) if (f - 4.0).abs() < 1e-12));
        ayize_rt_val_release(arg);
        ayize_rt_val_release(r);
    }
}

#[test]
fn call_math_pow() {
    unsafe {
        let a = ayize_rt_box_float(2.0);
        let b = ayize_rt_box_float(10.0);
        let r = call("math", "pow", &[a, b]);
        let val = ayvalue_to_value(r).unwrap();
        assert!(matches!(val, Value::Float(f) if (f - 1024.0).abs() < 1e-9));
        ayize_rt_val_release(a);
        ayize_rt_val_release(b);
        ayize_rt_val_release(r);
    }
}

#[test]
fn call_stats_mean() {
    unsafe {
        let list = Value::list(vec![
            Value::Float(1.0),
            Value::Float(2.0),
            Value::Float(3.0),
        ]);
        let av = value_to_ayvalue(&list);
        let r = call("stats", "mean", &[av]);
        assert_eq!(ayize_rt_dyn_error(), 0);
        let val = ayvalue_to_value(r).unwrap();
        assert!(matches!(val, Value::Float(f) if (f - 2.0).abs() < 1e-12));
        ayize_rt_val_release(av);
        ayize_rt_val_release(r);
    }
}

#[test]
fn call_json_parse_then_index() {
    unsafe {
        let src = "{\"a\": 1}";
        let raw = ayize_rt_str_from(src.as_ptr(), src.len());
        let arg = ayize_rt_box_str(raw);
        ayize_rt::ayize_rt_release(raw as *mut u8);
        let r = call("json", "parse", &[arg]);
        assert_eq!(ayize_rt_dyn_error(), 0);
        // json.parse devolve Ok(map). Marshala de volta e confirma o conteúdo.
        let val = ayvalue_to_value(r).unwrap();
        match &val {
            Value::Result(true, inner) => match &**inner {
                Value::Map(pairs) => {
                    let p = pairs.borrow();
                    assert_eq!(p[0].0, "a");
                    assert!(matches!(p[0].1, Value::Int(1)));
                }
                _ => panic!("expected Map inside Ok"),
            },
            _ => panic!("expected Ok(map)"),
        }
        ayize_rt_val_release(arg);
        ayize_rt_val_release(r);
    }
}

#[test]
fn call_json_to_string() {
    unsafe {
        let m = Value::Map(Rc::new(RefCell::new(vec![("a".to_string(), Value::Int(1))].into())));
        let av = value_to_ayvalue(&m);
        let r = call("json", "to_string", &[av]);
        let val = ayvalue_to_value(r).unwrap();
        match &val {
            Value::Str(s) => assert!(s.contains("\"a\"") && s.contains('1')),
            _ => panic!("expected Str"),
        }
        ayize_rt_val_release(av);
        ayize_rt_val_release(r);
    }
}

#[test]
fn marshal_tuple_roundtrip() {
    unsafe {
        // Value::Tuple([1, "x", [2, 3]]) → AyValue (TAG_TUPLE) → Value, preservando ordem,
        // elementos heterogéneos e aninhamento (lista dentro do tuplo).
        let val = Value::Tuple(Rc::new(vec![
            Value::Int(1),
            Value::Str(Rc::new("x".to_string())),
            Value::list(vec![Value::Int(2), Value::Int(3)]),
        ]));
        let av = value_to_ayvalue(&val);
        assert_eq!(ayize_rt_dyn_error(), 0);
        let back = ayvalue_to_value(av).unwrap();
        match &back {
            Value::Tuple(xs) => {
                assert_eq!(xs.len(), 3);
                assert!(matches!(xs[0], Value::Int(1)));
                assert!(matches!(xs[1], Value::Str(ref s) if &***s == "x"));
                match &xs[2] {
                    Value::List(inner) => {
                        let inner = inner.borrow();
                        assert_eq!(inner.len(), 2);
                        assert!(matches!(inner[0], Value::Int(2)));
                        assert!(matches!(inner[1], Value::Int(3)));
                    }
                    _ => panic!("expected nested List"),
                }
            }
            _ => panic!("expected Tuple"),
        }
        ayize_rt_val_release(av);
        // igualdade estrutural preservada no lado nativo (TAG_TUPLE == TAG_TUPLE): dois
        // marshallings do MESMO tuplo escalar+string comparam iguais.
        let pair = Value::Tuple(Rc::new(vec![
            Value::Int(5),
            Value::Str(Rc::new("k".to_string())),
        ]));
        let p1 = value_to_ayvalue(&pair);
        let p2 = value_to_ayvalue(&pair);
        assert!(ayize_rt::ayize_rt_dyn_eq(p1, p2) != 0);
        ayize_rt_val_release(p1);
        ayize_rt_val_release(p2);
    }
}

#[test]
fn tuple_leak_free_loop() {
    let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Um laço de marshalling de tuplos (Value→AyValue→Value) tem de regressar à linha de base —
    // a célula `AyTuple` e os seus elementos (incl. a lista aninhada) libertam-se todos. Mesma
    // técnica do `leak_free_loop` (delta mínimo sobre tentativas; ruído dos irmãos dilui-se).
    let mut best = i64::MAX;
    for _ in 0..50 {
        let base = ayize_rt_live_count();
        unsafe {
            for _ in 0..50 {
                let val = Value::Tuple(Rc::new(vec![
                    Value::Int(7),
                    Value::Str(Rc::new("peer:1234".to_string())),
                    Value::list(vec![Value::Int(1), Value::Int(2)]),
                ]));
                let av = value_to_ayvalue(&val);
                let back = ayvalue_to_value(av).unwrap();
                drop(back);
                ayize_rt_val_release(av);
            }
        }
        best = best.min(ayize_rt_live_count() - base);
        if best <= 0 {
            break;
        }
    }
    assert!(best <= 0, "tuple loop must return to baseline — no leaks in the bridge (delta {best})");
}

/// Constrói um `AyValue` lista de byte-ints (`encoding`/`hash` esperam uma byte-list).
unsafe fn byte_list(bytes: &[u8]) -> AyValue {
    let v = Value::list(
        bytes.iter().map(|b| Value::Int(i64::from(*b))).collect(),
    );
    value_to_ayvalue(&v)
}

#[test]
fn call_encoding_base64() {
    unsafe {
        // base64_encode aceita uma byte-list e devolve a sua codificação ("hi" → "aGk=").
        let arg = byte_list(b"hi");
        let r = call("encoding", "base64_encode", &[arg]);
        assert_eq!(ayize_rt_dyn_error(), 0);
        let val = ayvalue_to_value(r).unwrap();
        assert!(matches!(val, Value::Str(ref s) if &***s == "aGk="));
        ayize_rt_val_release(arg);
        ayize_rt_val_release(r);
    }
}

#[test]
fn call_hash_sha256_hex() {
    unsafe {
        let arg = byte_list(b"abc");
        let r = call("hash", "sha256_hex", &[arg]);
        assert_eq!(ayize_rt_dyn_error(), 0);
        let val = ayvalue_to_value(r).unwrap();
        // SHA-256("abc") conhecido.
        assert!(matches!(val, Value::Str(ref s)
            if &***s == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        ayize_rt_val_release(arg);
        ayize_rt_val_release(r);
    }
}

#[test]
fn error_flag_set_on_stdlib_err() {
    unsafe {
        // json.parse de algo inválido → Err → o flag de erro acende, resultado Nil.
        let src = "{not json";
        let raw = ayize_rt_str_from(src.as_ptr(), src.len());
        let arg = ayize_rt_box_str(raw);
        ayize_rt::ayize_rt_release(raw as *mut u8);
        let r = call("json", "parse", &[arg]);
        // `json.parse` devolve `Ok`/`Err` como VALOR (não erro da ponte) → o flag fica 0 e o
        // resultado é um Result Err marshallado. Confirma isso.
        let val = ayvalue_to_value(r).unwrap();
        assert!(matches!(val, Value::Result(false, _)));
        ayize_rt_val_release(arg);
        ayize_rt_val_release(r);
        ayize_rt_dyn_error_clear();
    }
}

/// Serializa o teste de leak (o contador `LIVE` é global ao processo; outros testes a alocar em
/// paralelo enviesariam a leitura — como faz o `ayize-rt`).
static LEAK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn leak_free_loop() {
    let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Um laço de chamadas que devolvem strings/listas tem de regressar à linha de base. Mede o
    // DELTA (after − base) e fica com o MÍNIMO sobre algumas iterações: outros testes a alocar em
    // paralelo só INFLAM transitoriamente uma leitura (cada um é net 0), nunca escondem uma fuga
    // real (determinística, mínimo > 0). Converge para 0 sem fuga.
    // O contador `LIVE` é global ao processo e os testes irmãos (call_*/marshal_*) alocam em
    // paralelo (cada um net 0). Medimos o DELTA por tentativa e ficamos com o MÍNIMO: uma fuga
    // real é determinística (mínimo > 0); o ruído dos irmãos só infla transitoriamente e dilui-se
    // ao longo das tentativas (eles terminam depressa). Convergem para 0 sem fuga.
    let mut best = i64::MAX;
    for _ in 0..50 {
        let base = ayize_rt_live_count();
        unsafe {
            for _ in 0..50 {
                let src = "{\"k\": [1, 2, 3]}";
                let raw = ayize_rt_str_from(src.as_ptr(), src.len());
                let arg = ayize_rt_box_str(raw);
                ayize_rt::ayize_rt_release(raw as *mut u8);
                let r = call("json", "parse", &[arg]);
                ayize_rt_val_release(arg);
                ayize_rt_val_release(r);

                let harg = byte_list(b"abcdef");
                let hr = call("hash", "sha256_hex", &[harg]);
                ayize_rt_val_release(harg);
                ayize_rt_val_release(hr);
            }
        }
        best = best.min(ayize_rt_live_count() - base);
        if best <= 0 {
            break;
        }
    }
    assert!(best <= 0, "live count must return to baseline — no leaks in the bridge (delta {best})");
}

// ── AEP-0022 Fase 2: handles OPACOS (Object) ─────────────────────────────────────────────

/// Chama `recv.method(argv)` pela ponte. Limpa o flag de erro antes; o chamador é dono do resultado.
unsafe fn method(recv: AyValue, name: &str, argv: &[AyValue]) -> AyValue {
    ayize_rt_dyn_error_clear();
    ayize_rt_method(recv, name.as_ptr(), name.len() as i64, argv.as_ptr(), argv.len() as i64)
}

/// `linalg.arange(n)` → um `AyValue::Object` (Tensor) que o chamador detém.
unsafe fn make_tensor(n: i64) -> AyValue {
    let r = call("linalg", "arange", &[ayize_rt_box_int(n)]);
    assert_eq!(ayize_rt_dyn_error(), 0, "arange should not error");
    assert_eq!(ayize_rt_val_tag(r), TAG_OBJECT, "arange must return an Object");
    r
}

#[test]
fn object_roundtrip_and_method() {
    unsafe {
        // construir um Tensor pela ponte e marshallá-lo de volta para um `Value::Object`.
        let t = make_tensor(4);
        let val = ayvalue_to_value(t).unwrap();
        assert!(matches!(&val, Value::Object { type_name, .. } if type_name.as_str() == "Tensor"));

        // método que devolve um VALOR (lista): `shape` → [4].
        let shape = method(t, "shape", &[]);
        assert_eq!(ayize_rt_dyn_error(), 0);
        let sv = ayvalue_to_value(shape).unwrap();
        assert!(matches!(&sv, Value::List(xs) if xs.borrow().len() == 1));
        ayize_rt_val_release(shape);

        // método que devolve um OBJECT (Tensor): `reshape([2,2])` — depois `shape` → [2, 2].
        let dims = ayize_rt_dyn_list_new(2);
        ayize_rt_dyn_list_init(dims, 0, ayize_rt_box_int(2));
        ayize_rt_dyn_list_init(dims, 1, ayize_rt_box_int(2));
        let dims_v = ayize_rt_box_list(dims);
        ayize_rt::ayize_rt_release(dims as *mut u8);
        let reshaped = method(t, "reshape", &[dims_v]);
        ayize_rt_val_release(dims_v);
        assert_eq!(ayize_rt_dyn_error(), 0, "reshape should not error");
        assert_eq!(ayize_rt_val_tag(reshaped), TAG_OBJECT, "reshape must return an Object");
        let shape2 = method(reshaped, "shape", &[]);
        let sv2 = ayvalue_to_value(shape2).unwrap();
        assert!(matches!(&sv2, Value::List(xs) if xs.borrow().len() == 2));
        ayize_rt_val_release(shape2);
        ayize_rt_val_release(reshaped);

        ayize_rt_val_release(t);
    }
}

#[test]
fn object_aliasing_shares_underlying() {
    unsafe {
        // Aliasar um `AyValue::Object` (retain) partilha a MESMA célula → o MESMO objecto. Marshallar
        // ambos para `Value::Object` deve dar dois `Rc` que apontam para o MESMO `data` (Rc::clone).
        let a = make_tensor(3);
        ayize_rt::ayize_rt_val_retain(a); // segundo alias `b` (mesma célula)
        let b = a;
        let va = ayvalue_to_value(a).unwrap();
        let vb = ayvalue_to_value(b).unwrap();
        let (Value::Object { data: da, .. }, Value::Object { data: db, .. }) = (&va, &vb) else {
            panic!("expected two Objects");
        };
        assert!(Rc::ptr_eq(da, db), "aliased AyValue::Object must share the same underlying Rc data");
        // largar os dois aliases (dois `release` da célula → drop_fn corre uma vez).
        ayize_rt_val_release(a);
        ayize_rt_val_release(b);
    }
}

#[test]
fn object_leak_free_loop() {
    let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Um laço que cria Tensors (Objects) e os larga tem de regressar à linha de base — prova de que
    // o `drop_fn` solta o `Box<Value>` (o `Rc` do interpretador) em cada `release`. Mede o DELTA e
    // fica com o MÍNIMO (mesma técnica do `leak_free_loop`).
    let mut best = i64::MAX;
    for _ in 0..50 {
        let base = ayize_rt_live_count();
        unsafe {
            for _ in 0..50 {
                let t = make_tensor(8);
                // um método que devolve outro Object (reshape para [2, 4]) + um que devolve valor.
                let dims = ayize_rt_dyn_list_new(2);
                ayize_rt_dyn_list_init(dims, 0, ayize_rt_box_int(2));
                ayize_rt_dyn_list_init(dims, 1, ayize_rt_box_int(4));
                let dims_v = ayize_rt_box_list(dims);
                ayize_rt::ayize_rt_release(dims as *mut u8);
                let r = method(t, "reshape", &[dims_v]);
                ayize_rt_val_release(dims_v);
                let s = method(r, "shape", &[]);
                ayize_rt_val_release(s);
                ayize_rt_val_release(r);
                ayize_rt_val_release(t);
            }
        }
        best = best.min(ayize_rt_live_count() - base);
        if best <= 0 {
            break;
        }
    }
    assert!(best <= 0, "object loop must return to baseline — drop_fn must release the Rc (delta {best})");
}

// ── AEP-0022 Fase 3: callbacks a cruzar a fronteira (trampolim) ───────────────────────────
//
// Uma `AyClosure` nativa (um `fn_ptr` içado + ambiente) marshala para um `Value::NativeClosure`
// (trampolim) que a stdlib interpretada chama de volta. Testamos: (a) `xs.map(f)` via
// `ayize_rt_method` bate o resultado esperado; (b) um callback que CAPTURA uma variável; (c)
// `reduce` (callback de aridade 2); (d) leak-free de um laço de HOF com callback.

use ayize_rt::{
    ayize_rt_closure_capture, ayize_rt_closure_new, ayize_rt_closure_set_arity,
    ayize_rt_closure_set_capture, ayize_rt_dyn_add, ayize_rt_dyn_mul, TAG_CLOSURE,
};

/// Função içada de teste `fn(x) => x * 2` (sem capturas). ABI das closures (AEP-0019).
unsafe extern "C" fn lifted_double(_env: *const (), x: AyValue) -> AyValue {
    ayize_rt_dyn_mul(x, ayize_rt_box_int(2))
}

/// Função içada de teste `fn(x) => x + k`, com `k` capturado no slot 0.
unsafe extern "C" fn lifted_add_k(env: *const (), x: AyValue) -> AyValue {
    let c = AyValue { tag: TAG_CLOSURE, payload: env as usize as i64 };
    let k = ayize_rt_closure_capture(c, 0);
    ayize_rt_dyn_add(x, k)
}

/// Função içada de teste `fn(a, b) => a + b` (callback de aridade 2, p/ `reduce`).
unsafe extern "C" fn lifted_add2(_env: *const (), a: AyValue, b: AyValue) -> AyValue {
    ayize_rt_dyn_add(a, b)
}

/// Constrói uma lista dinâmica `[1, 2, 3]` boxada (`AyValue` Dynamic List que o chamador detém).
unsafe fn list_123() -> AyValue {
    let l = ayize_rt_dyn_list_new(3);
    ayize_rt_dyn_list_init(l, 0, ayize_rt_box_int(1));
    ayize_rt_dyn_list_init(l, 1, ayize_rt_box_int(2));
    ayize_rt_dyn_list_init(l, 2, ayize_rt_box_int(3));
    let v = ayize_rt_box_list(l);
    ayize_rt::ayize_rt_release(l as *mut u8);
    v
}

#[test]
fn trampoline_map_doubles() {
    unsafe {
        let xs = list_123();
        let f = ayize_rt_closure_new(lifted_double as *const (), 0);
        let r = method(xs, "map", &[f]);
        assert_eq!(ayize_rt_dyn_error(), 0, "map must not error");
        // [2, 4, 6]
        let rv = ayvalue_to_value(r).unwrap();
        match &rv {
            Value::List(out) => {
                let b = out.borrow();
                assert_eq!(b.len(), 3);
                assert!(matches!(b[0], Value::Int(2)));
                assert!(matches!(b[1], Value::Int(4)));
                assert!(matches!(b[2], Value::Int(6)));
            }
            _ => panic!("map must return a list"),
        }
        ayize_rt_val_release(r);
        ayize_rt_val_release(f);
        ayize_rt_val_release(xs);
    }
}

#[test]
fn trampoline_rejects_wrong_arity() {
    // Um callback de HOF com a aridade DECLARADA errada (≠ nº de args que o HOF passa) tem de FALHAR
    // LIMPO (flag dyn-error E0581), NUNCA chamar a ABI errada (lê um parâmetro não passado → UB).
    // `map` passa 1 arg; declaramos arity=2 → a ponte rejeita ANTES de invocar o `fn_ptr`.
    unsafe {
        let xs = list_123();
        let f = ayize_rt_closure_new(lifted_double as *const (), 0);
        ayize_rt_closure_set_arity(f, 2); // aridade declarada ERRADA (lifted_double é 1-param)
        ayize_rt_dyn_error_clear();
        let r = method(xs, "map", &[f]);
        // O essencial: a chamada FALHA LIMPO (flag aceso), em vez de chamar a ABI errada (UB/null-deref)
        // ou devolver um resultado silenciosamente errado. O código exacto é o que o interpretador
        // embrulha ao propagar o `Err` do callback (E0510 type-error, não o E0581 do interp directo) —
        // irrelevante no nativo, onde o abort imprime uma mensagem genérica de qualquer forma.
        assert_ne!(ayize_rt_dyn_error(), 0, "wrong arity must fail cleanly (flag set), never call the wrong ABI");
        ayize_rt_dyn_error_clear();
        ayize_rt_val_release(r);
        ayize_rt_val_release(f);
        ayize_rt_val_release(xs);
    }
}

#[test]
fn trampoline_map_with_capture() {
    unsafe {
        // `fn(x) => x + 10` (k = 10 capturado).
        let xs = list_123();
        let f = ayize_rt_closure_new(lifted_add_k as *const (), 1);
        ayize_rt_closure_set_capture(f, ayize_rt_box_int(10));
        let r = method(xs, "map", &[f]);
        assert_eq!(ayize_rt_dyn_error(), 0);
        let rv = ayvalue_to_value(r).unwrap();
        match &rv {
            Value::List(out) => {
                let b = out.borrow();
                assert!(matches!(b[0], Value::Int(11)));
                assert!(matches!(b[1], Value::Int(12)));
                assert!(matches!(b[2], Value::Int(13)));
            }
            _ => panic!("map must return a list"),
        }
        ayize_rt_val_release(r);
        ayize_rt_val_release(f);
        ayize_rt_val_release(xs);
    }
}

#[test]
fn trampoline_reduce_arity2() {
    unsafe {
        // `xs.reduce(fn(a, b) => a + b, 0)` → 6.
        let xs = list_123();
        let f = ayize_rt_closure_new(lifted_add2 as *const (), 0);
        let r = method(xs, "reduce", &[f, ayize_rt_box_int(0)]);
        assert_eq!(ayize_rt_dyn_error(), 0, "reduce must not error");
        let rv = ayvalue_to_value(r).unwrap();
        assert!(matches!(rv, Value::Int(6)), "reduce sum must be 6, got {rv:?}");
        ayize_rt_val_release(r);
        ayize_rt_val_release(f);
        ayize_rt_val_release(xs);
    }
}

#[test]
fn trampoline_leak_free_loop() {
    let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Um laço que passa um callback nativo a `map` cada iteração tem de regressar à linha de base —
    // o trampolim retém/larga a célula da closure exactamente uma vez por `Value::NativeClosure`, e
    // cada invocação por elemento não fuga (args +1 consumidos pelo callee; resultado +1 largado).
    let mut best = i64::MAX;
    for _ in 0..50 {
        let base = ayize_rt_live_count();
        unsafe {
            for _ in 0..50 {
                let xs = list_123();
                let f = ayize_rt_closure_new(lifted_add_k as *const (), 1);
                ayize_rt_closure_set_capture(f, ayize_rt_box_int(5));
                let r = method(xs, "map", &[f]);
                ayize_rt_val_release(r);
                ayize_rt_val_release(f);
                ayize_rt_val_release(xs);
            }
        }
        best = best.min(ayize_rt_live_count() - base);
        if best <= 0 {
            break;
        }
    }
    assert!(best <= 0, "callback loop must return to baseline — trampoline must not leak (delta {best})");
}

// ── AEP-0022 Fase 4: módulos EFEITOSOS (io/fs/os/sql) a cruzar a fronteira ────────────────
//
// Estas chamadas executam efeitos de SO REAIS (escrever/ler ficheiros, env, SQLite) pelo MESMO
// código de `ayize-stdlib` que o interpretador usa — a ponte só marshala os valores. Os caminhos
// são DETERMINÍSTICOS e auto-contidos (ficheiros/DB em `std::env::temp_dir()` com nomes únicos),
// por isso não dependem da rede nem de um servidor.

/// Constrói um `AyValue` Str a partir de um `&str` (dono do chamador).
unsafe fn ay_str(s: &str) -> AyValue {
    let raw = ayize_rt_str_from(s.as_ptr(), s.len());
    let v = ayize_rt_box_str(raw);
    ayize_rt::ayize_rt_release(raw as *mut u8);
    v
}

/// Caminho temporário único (PID + contador atómico) para um teste efeitoso isolado.
fn temp_path(suffix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let mut p = std::env::temp_dir();
    p.push(format!("ayz_rtstd_p4_{}_{}_{}", std::process::id(), n, suffix));
    p.to_string_lossy().into_owned()
}

#[test]
fn effect_io_write_then_read() {
    unsafe {
        let path = temp_path("io.txt");
        // io.write(path, "hi from p4") → Ok(nil); o ficheiro fica com o conteúdo.
        let pa = ay_str(&path);
        let ca = ay_str("hi from p4");
        let w = call("io", "write", &[pa, ca]);
        assert_eq!(ayize_rt_dyn_error(), 0, "io.write must not error");
        assert!(matches!(ayvalue_to_value(w).unwrap(), Value::Result(true, _)));
        ayize_rt_val_release(w);
        // Efeito real: o ficheiro existe com o conteúdo escrito.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hi from p4");
        // io.read_to_string(path) → Ok("hi from p4").
        let r = call("io", "read_to_string", &[pa]);
        assert_eq!(ayize_rt_dyn_error(), 0);
        match ayvalue_to_value(r).unwrap() {
            Value::Result(true, inner) => {
                assert!(matches!(&*inner, Value::Str(s) if &***s == "hi from p4"));
            }
            other => panic!("expected Ok(str), got {other:?}"),
        }
        ayize_rt_val_release(r);
        ayize_rt_val_release(pa);
        ayize_rt_val_release(ca);
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn effect_fs_exists_and_size() {
    unsafe {
        let path = temp_path("fs.txt");
        std::fs::write(&path, "abcde").unwrap();
        let pa = ay_str(&path);
        // fs.exists(path) → true
        let e = call("fs", "exists", &[pa]);
        assert_eq!(ayize_rt_dyn_error(), 0);
        assert!(matches!(ayvalue_to_value(e).unwrap(), Value::Bool(true)));
        ayize_rt_val_release(e);
        // fs.size(path) → Ok(5)
        let s = call("fs", "size", &[pa]);
        match ayvalue_to_value(s).unwrap() {
            Value::Result(true, inner) => assert!(matches!(&*inner, Value::Int(5))),
            other => panic!("expected Ok(5), got {other:?}"),
        }
        ayize_rt_val_release(s);
        ayize_rt_val_release(pa);
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn effect_os_env_roundtrip() {
    unsafe {
        // os.set_env(k, v) (efeito no processo) → os.env(k) lê de volta.
        let key = format!("AYZ_RTSTD_P4_{}", std::process::id());
        let ka = ay_str(&key);
        let va = ay_str("env-value");
        let set = call("os", "set_env", &[ka, va]);
        assert_eq!(ayize_rt_dyn_error(), 0, "os.set_env must not error");
        ayize_rt_val_release(set);
        // os.env(k) → "env-value" (Str, não Result — API ?string).
        let got = call("os", "env", &[ka]);
        assert!(matches!(ayvalue_to_value(got).unwrap(), Value::Str(s) if &**s == "env-value"));
        ayize_rt_val_release(got);
        ayize_rt_val_release(ka);
        ayize_rt_val_release(va);
    }
}

#[cfg(feature = "sql")]
#[test]
fn effect_sqlite_create_insert_query() {
    unsafe {
        // O caminho NATIVO determinístico mais forte: CREATE + INSERT + SELECT sobre um ficheiro
        // SQLite real, sem servidor. As três free functions (`sqlite_exec`/`sqlite_query`) baixam
        // pela ponte; o efeito (o ficheiro .db) é idêntico ao do interpretador.
        let db = temp_path("db.sqlite");
        let _ = std::fs::remove_file(&db);
        let dba = ay_str(&db);

        let exec = |sql: &str| -> i64 {
            let s = ay_str(sql);
            let r = call("sql", "sqlite_exec", &[dba, s]);
            assert_eq!(ayize_rt_dyn_error(), 0, "sqlite_exec must not error: {sql}");
            let n = match ayvalue_to_value(r).unwrap() {
                Value::Result(true, inner) => match &*inner {
                    Value::Int(n) => *n,
                    other => panic!("exec Ok inner not Int: {other:?}"),
                },
                other => panic!("exec not Ok: {other:?}"),
            };
            ayize_rt_val_release(r);
            ayize_rt_val_release(s);
            n
        };
        exec("CREATE TABLE t (id INTEGER, name TEXT)");
        exec("INSERT INTO t (id, name) VALUES (1, 'alice')");
        exec("INSERT INTO t (id, name) VALUES (2, 'bob')");

        // sqlite_query → Ok(list[map]) com 2 linhas.
        let qsql = ay_str("SELECT id, name FROM t ORDER BY id");
        let q = call("sql", "sqlite_query", &[dba, qsql]);
        assert_eq!(ayize_rt_dyn_error(), 0, "sqlite_query must not error");
        match ayvalue_to_value(q).unwrap() {
            Value::Result(true, inner) => match &*inner {
                Value::List(rows) => {
                    let rows = rows.borrow();
                    assert_eq!(rows.len(), 2, "expected 2 rows");
                    // primeira linha {id: 1, name: "alice"}
                    if let Value::Map(p) = &rows[0] {
                        let p = p.borrow();
                        assert_eq!(p[0].0, "id");
                        assert!(matches!(p[0].1, Value::Int(1)));
                        assert_eq!(p[1].0, "name");
                        assert!(matches!(&p[1].1, Value::Str(s) if &***s == "alice"));
                    } else {
                        panic!("row 0 not a map");
                    }
                }
                other => panic!("query Ok inner not List: {other:?}"),
            },
            other => panic!("query not Ok: {other:?}"),
        }
        ayize_rt_val_release(q);
        ayize_rt_val_release(qsql);
        ayize_rt_val_release(dba);
        let _ = std::fs::remove_file(&db);
    }
}

#[test]
fn effect_leak_free_loop() {
    let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Um laço de write/read de ficheiro pela ponte tem de regressar à linha de base — as strings de
    // caminho/conteúdo e os Results marshalados são todos net 0. Mesma técnica do `leak_free_loop`.
    let path = temp_path("leak.txt");
    let mut best = i64::MAX;
    for _ in 0..50 {
        let base = ayize_rt_live_count();
        unsafe {
            for _ in 0..20 {
                let pa = ay_str(&path);
                let ca = ay_str("loop-content");
                let w = call("io", "write", &[pa, ca]);
                ayize_rt_val_release(w);
                let r = call("io", "read_to_string", &[pa]);
                ayize_rt_val_release(r);
                ayize_rt_val_release(pa);
                ayize_rt_val_release(ca);
            }
        }
        best = best.min(ayize_rt_live_count() - base);
        if best <= 0 {
            break;
        }
    }
    let _ = std::fs::remove_file(&path);
    assert!(best <= 0, "effect loop must return to baseline — no leaks in the bridge (delta {best})");
}

// ── REGRESSÃO (painel Guido, re-review v0.33.0): o trampolim de callback (`invoke_native_closure`)
// limpa o flag de erro antes de invocar o callback (para distinguir um erro DO callback do estado
// anterior). Mas no AOT a execução continua após um erro (o flag só é verificado no fim), por isso
// um HOF que corra DEPOIS de uma chamada de ponte falhada NÃO pode apagar esse erro — senão o
// programa terminava com exit 0. O fix preserva o erro PRÉ-EXISTENTE através do trampolim. ──────

/// Callback nativo de 0-args que devolve um inteiro (sem erro próprio).
unsafe extern "C" fn cb_clean_0(_env: *const ()) -> AyValue {
    ayize_rt_box_int(7)
}

/// Callback nativo de 0-args que acende o flag de erro (599) e devolve nil — simula um `?`/overflow
/// dentro do callback.
unsafe extern "C" fn cb_errors_0(_env: *const ()) -> AyValue {
    ayize_rt_set_dyn_error(599);
    ayize_rt_box_nil()
}

#[test]
fn trampoline_preserves_prior_dyn_error_on_clean_callback() {
    unsafe {
        ayize_rt_dyn_error_clear();
        ayize_rt_set_dyn_error(537); // erro PRÉ-EXISTENTE (ex.: chamada de ponte falhada antes do HOF)
        let r = invoke_native_closure(cb_clean_0 as *const (), std::ptr::null(), &[]);
        assert!(r.is_ok(), "callback limpo deve devolver Ok");
        assert_eq!(
            ayize_rt_dyn_error(),
            537,
            "o erro anterior tem de SOBREVIVER ao trampolim (senão o AOT engole-o e sai 0)"
        );
        ayize_rt_dyn_error_clear();
    }
}

#[test]
fn trampoline_reports_callback_error_without_losing_prior() {
    unsafe {
        ayize_rt_dyn_error_clear();
        ayize_rt_set_dyn_error(537); // erro anterior
        let r = invoke_native_closure(cb_errors_0 as *const (), std::ptr::null(), &[]);
        assert!(r.is_err(), "o erro DO callback (599) tem de ser reportado");
        // E o erro anterior não se perde por reportar o do callback.
        assert_eq!(ayize_rt_dyn_error(), 537, "o erro anterior tem de ser restaurado");
        ayize_rt_dyn_error_clear();
    }
}

// ── REGRESSÃO (auditoria C2): a ponte NÃO executa efeitos depois de um erro de runtime ────────
// Antes, o código nativo continuava depois de um overflow/div0/índice OOB (o flag só era lido no
// fim do `main`) e a ponte corria `io.write`/`os.exec`/`http.post`/`sql` com valores errados.

/// Chama `io.write(path, "x")` SEM limpar o flag (ao contrário de `call`) — simula o código gerado
/// a chegar a uma chamada de efeito com um erro já pendente.
unsafe fn write_without_clearing(path: &str) -> AyValue {
    let (pa, ca) = (ay_str(path), ay_str("x"));
    let (m, f) = ("io", "write");
    let argv = [pa, ca];
    let r = ayize_rt_call(m.as_ptr(), m.len() as i64, f.as_ptr(), f.len() as i64, argv.as_ptr(), 2);
    ayize_rt_val_release(pa);
    ayize_rt_val_release(ca);
    r
}

#[test]
fn ponte_recusa_efeito_com_erro_dinamico_pendente() {
    unsafe {
        let path = temp_path("blocked_dyn.txt");
        ayize_rt_dyn_error_clear();
        ayize_rt::ayize_rt_set_dyn_error(521); // ex.: overflow numa op dinâmica
        let r = write_without_clearing(&path);
        assert_eq!(ayize_rt_val_tag(r), TAG_NIL);
        assert!(!std::path::Path::new(&path).exists(), "io.write must NOT run after an error");
        assert_eq!(ayize_rt_dyn_error(), 521, "the original error code is preserved");
        ayize_rt_dyn_error_clear();
        // sem erro pendente, a mesma chamada corre (o bloqueio não é permanente).
        let ok = write_without_clearing(&path);
        assert!(std::path::Path::new(&path).exists());
        ayize_rt_val_release(ok);
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn ponte_recusa_efeito_com_flag_verificado_pendente() {
    unsafe {
        let path = temp_path("blocked_chk.txt");
        ayize_rt_dyn_error_clear();
        // o código gerado copia o `ayize_overflow` (overflow/div0/OOB) antes da chamada à ponte.
        ayize_rt::ayize_rt_note_checked_flag(1);
        let r = write_without_clearing(&path);
        assert_eq!(ayize_rt_val_tag(r), TAG_NIL);
        assert!(!std::path::Path::new(&path).exists(), "io.write must NOT run after a checked-op error");
        assert_eq!(ayize_rt_dyn_error(), 0, "the E05xx code is not rewritten");
        // métodos também são recusados.
        let s = ay_str("abc");
        let (name, argv) = ("upper", [] as [AyValue; 0]);
        let m = ayize_rt_method(s, name.as_ptr(), name.len() as i64, argv.as_ptr(), 0);
        assert_eq!(ayize_rt_val_tag(m), TAG_NIL);
        ayize_rt_val_release(s);
        ayize_rt_dyn_error_clear();
        let s2 = ay_str("abc");
        let m2 = ayize_rt_method(s2, name.as_ptr(), name.len() as i64, argv.as_ptr(), 0);
        assert_eq!(ayize_rt_val_tag(m2), TAG_STR, "without a pending error the method runs");
        ayize_rt_val_release(m2);
        ayize_rt_val_release(s2);
    }
}

/// AEP-0041 F4: um `bytes` atravessa a ponte sem copiar o buffer, os operadores são os do
/// interpretador, um limite errado dá E0502 e nada fica por libertar.
#[test]
fn bytes_na_ponte() {
    let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // o mínimo do delta, como no `leak_free_loop`: os testes irmãos alocam em paralelo.
    let mut best = i64::MAX;
    for _ in 0..50 {
        let base = ayize_rt_live_count();
        for _ in 0..50 {
            bytes_na_ponte_uma_vez();
        }
        best = best.min(ayize_rt_live_count() - base);
    }
    assert!(best <= 0, "leak: {best} live objects");
}

fn bytes_na_ponte_uma_vez() {
    unsafe {
        ayize_rt_std_init();
        ayize_rt_dyn_error_clear();
        let b = ayize_rt_bytes_from(b"abc\xff".as_ptr(), 4);
        assert_eq!(ayize_rt_bytes_len(b), 4);
        assert_eq!(ayize_rt_bytes_get(b, -1), 255);
        let s = ayize_rt_bytes_slice(b, 1, 3, 0);
        let base = bytes_ref(b).unwrap().as_ptr();
        assert_eq!(bytes_ref(s).unwrap().as_ptr(), base.add(1), "a slice shares the buffer");

        let (vb, vs) = (ayize_rt::ayize_rt_box_object(b), ayize_rt::ayize_rt_box_object(s));
        assert_eq!(ayize_rt_unbox_bytes(vb), b);
        assert_eq!(ayize_rt::ayize_rt_dyn_eq(vb, vb), 1);
        assert_eq!(ayize_rt::ayize_rt_dyn_eq(vb, vs), 0);
        let sum = object_binop(0, vs, vs);
        assert!(matches!(ayvalue_to_value(sum), Ok(Value::Bytes(x)) if x[..] == *b"bcbc"));
        assert_eq!(ayize_rt_dyn_error(), 0);

        for bad in [ayize_rt_bytes_get(b, 4), ayize_rt_bytes_get(b, i64::MIN)] {
            assert_eq!((bad, ayize_rt_dyn_error()), (0, 502));
        }
        ayize_rt_dyn_error_clear();
        let empty = ayize_rt_bytes_slice(b, 2, 9, 0);
        assert_eq!((ayize_rt_bytes_len(empty), ayize_rt_dyn_error()), (0, 502));
        ayize_rt_dyn_error_clear();
        let other = ayize_rt_unbox_bytes(ayize_rt_box_int(1));
        assert_eq!((ayize_rt_bytes_len(other), ayize_rt_dyn_error()), (0, 510));
        ayize_rt_dyn_error_clear();

        ayize_rt_val_release(sum);
        ayize_rt_val_release(vb);
        ayize_rt_val_release(vs);
        for o in [b, s, empty, other] {
            ayize_rt::ayize_rt_release(o as *mut u8);
        }
    }
}

#[test]
fn codigo_do_erro_nas_duas_formas() {
    assert_eq!(code_of("E0533: x"), 533);
    assert_eq!(code_of("[E0502] x"), 502);
    for m in ["", "[E05", "Erro", "[Eção]", "x"] {
        assert_eq!(code_of(m), ERR_TYPE);
    }
}

/// `fn(n) => P { x: n }`, como o código gerado: consome o argumento e devolve um struct novo (+1).
unsafe extern "C" fn lifted_make(_env: *const (), n: AyValue) -> AyValue {
    let p = ayize_rt::ayize_rt_struct_new(0, 1);
    ayize_rt::ayize_rt_struct_set_field(p, n);
    p
}

/// `fn(p) => p`.
unsafe extern "C" fn lifted_same(_env: *const (), p: AyValue) -> AyValue {
    p
}

unsafe fn structs_nos_metodos_uma_vez() {
    ayize_rt_dyn_error_clear();
    let xs = list_123();
    let make = ayize_rt_closure_new(lifted_make as *const (), 0);
    let same = ayize_rt_closure_new(lifted_same as *const (), 0);
    let ps = method(xs, "map", &[make]);
    let qs = method(ps, "map", &[same]);
    assert_eq!(ayize_rt_dyn_error(), 0);
    let at = |l: AyValue, i| ayize_rt_dyn_list_get(l.payload as usize as *const ayize_rt::AyList, i);
    assert_eq!(at(ps, 1).tag, ayize_rt::TAG_STRUCT);
    assert_eq!(at(ps, 1).payload, at(qs, 1).payload, "the struct is the same cell, not a copy");

    // `contains` compara com o `==` da linguagem: outro struct com os mesmos campos.
    let two = lifted_make(std::ptr::null(), ayize_rt_box_int(2));
    let nine = lifted_make(std::ptr::null(), ayize_rt_box_int(9));
    assert_eq!(method(ps, "contains", &[two]).payload, 1);
    assert_eq!(method(ps, "contains", &[nine]).payload, 0);
    assert_eq!(ayize_rt_dyn_error(), 0);

    // Fora dos métodos das colecções, um struct continua a não passar.
    assert!(matches!(ayvalue_to_value(two), Err(ERR_OBJECT_UNSUPPORTED)));

    for v in [two, nine, qs, ps, same, make, xs] {
        ayize_rt_val_release(v);
    }
}

#[test]
fn structs_nos_metodos_sem_copia_nem_fuga() {
    let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut best = i64::MAX;
    for _ in 0..50 {
        let base = ayize_rt_live_count();
        for _ in 0..20 {
            unsafe { structs_nos_metodos_uma_vez() };
        }
        best = best.min(ayize_rt_live_count() - base);
        if best <= 0 {
            break;
        }
    }
    assert!(best <= 0, "leak: {best} live objects");
}
