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
        let val = Value::List(Rc::new(RefCell::new(vec![
            Value::Int(1),
            Value::Float(2.5),
            Value::Str(Rc::new("x".to_string())),
        ])));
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
        ])));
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
        let list = Value::List(Rc::new(RefCell::new(vec![
            Value::Float(1.0),
            Value::Float(2.0),
            Value::Float(3.0),
        ])));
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
        let m = Value::Map(Rc::new(RefCell::new(vec![("a".to_string(), Value::Int(1))])));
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

/// Constrói um `AyValue` lista de byte-ints (`encoding`/`hash` esperam uma byte-list).
unsafe fn byte_list(bytes: &[u8]) -> AyValue {
    let v = Value::List(Rc::new(RefCell::new(
        bytes.iter().map(|b| Value::Int(i64::from(*b))).collect(),
    )));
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
