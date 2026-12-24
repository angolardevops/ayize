use super::*;
use std::any::Any;

#[test]
fn uma_instrucao_cabe_em_oito_bytes() {
    assert_eq!(std::mem::size_of::<I>(), 8);
}

/// O diário de [`diary`], e quem o está a usar.
static BUSY: std::sync::Mutex<()> = std::sync::Mutex::new(());
static LOG: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn log(s: String) {
    LOG.lock().expect("the log").push(s);
}

/// Um valor que diz quando morre.
struct Probe(i64);

impl Drop for Probe {
    fn drop(&mut self) {
        log(format!("fim {}", self.0));
    }
}

fn probe(args: &[Value]) -> Result<Value, String> {
    let [Value::Int(n)] = args else { return Err("probe(n)".into()) };
    let data: Rc<dyn Any> = Rc::new(Probe(*n));
    Ok(Value::Object { type_name: Rc::new("Probe".to_string()), data })
}

fn mark(args: &[Value]) -> Result<Value, String> {
    log(args.iter().map(display).collect::<Vec<_>>().join(" "));
    Ok(Value::Nil)
}

/// O diário de `src` com todas as funções num só motor. `compiled` = as que têm de estar compiladas.
fn diary(src: &str, bytecode: bool) -> Vec<String> {
    let _mine = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    LOG.lock().expect("the log").clear();
    let g = crate::try_load(src).expect("the program loads");
    g.borrow_mut().define("probe", Value::NativeFn(probe));
    g.borrow_mut().define("mark", Value::NativeFn(mark));
    for f in &crate::parse_src(src).expect("it parses").functions {
        let Some(Value::Closure(c)) = crate::lookup(&g, &f.name) else { panic!("`{}` is not a function", f.name) };
        if bytecode {
            let code = compile::compile(&c).unwrap_or_else(|why| panic!("`{}` was not compiled: {why}", f.name));
            assert!(c.code.code.set(Rc::new(code)).is_ok());
            c.code.state.set(READY);
        } else {
            c.code.state.set(REFUSED);
        }
    }
    let end = match crate::run_loaded(g) {
        Ok(v) => format!("devolve {}", display(&v)),
        Err(e) => format!("erro {}", e.lines().next().unwrap_or_default()),
    };
    log(end);
    std::mem::take(&mut *LOG.lock().expect("the log"))
}

/// Um ficheiro fecha-se, e um canal larga-se, quando o último nome que o segura acaba: num registo que
/// ninguém limpasse, isso ficava para o fim da função.
#[test]
fn cada_valor_morre_no_mesmo_momento_nos_dois_motores() {
    let cases = [
        "if true { let a = probe(1) mark(\"dentro\") } mark(\"fora\")",
        "for i in 0..3 { let a = probe(i) mark(\"volta\", i) } mark(\"fora\")",
        "for i in 0..4 { let a = probe(i) if i == 1 { let b = probe(10) continue } if i == 2 { let c = probe(20) break } mark(\"volta\", i) } mark(\"fora\")",
        "for p in [probe(1), probe(2)] { mark(\"volta\") } mark(\"fora\")",
        "let n = 0 while n < 2 { let a = probe(n) n += 1 mark(\"volta\") } mark(\"fora\")",
        "probe(1) mark(\"depois\")",
        "let a = [probe(1), 2] mark(len(a)) a = 3 mark(\"trocado\")",
        "let a = probe(1) let a = 2 mark(\"redeclarado\", a)",
        "let n = len([probe(1), probe(2)]) mark(\"contado\", n)",
        "if [probe(1)] == [2] { mark(\"igual\") } else { mark(\"diferente\") } mark(\"fora\")",
        "if [probe(1)] != [2] { mark(\"diferente\") } mark(\"fora\")",
        "let n = 0 while [probe(n)] != [n] && n < 2 { n += 1 mark(\"volta\") } mark(\"fora\")",
        "let v = [[probe(1)], 5][1] mark(\"indexado\", v)",
        "let v = 1 + if [probe(1)] == [] { 1 } else { let b = probe(2) mark(\"ramo\") 2 } mark(\"valor\", v)",
        "match [probe(1)] { x => mark(\"ramo\") } mark(\"fora\")",
        "match Ok(probe(1)) { Ok(v) => mark(\"ok\"), _ => mark(\"nada\") } mark(\"fora\")",
        "if let v = probe(1) { mark(\"dentro\") } mark(\"fora\")",
        "let v = keep(probe(1)) mark(\"guardado\") v = nil mark(\"largado\")",
        "drop_it(probe(1)) mark(\"fora\")",
        "let v = early(1) mark(\"fora\")",
        "let v = early(0) mark(\"fora\")",
        "for i in 0..2 { match [probe(i)] { x => { let a = probe(10) continue } } } mark(\"fora\")",
        "let v = nested(1) mark(\"fora\", v)",
        "let v = nested(0) mark(\"fora\", v)",
        "let a = probe(1) let b = 1 / zero() mark(\"nunca\")",
        "let xs = [probe(1), probe(2)] xs[0] = 5 mark(\"trocado\")",
        "let m = {\"a\": probe(1)} m[\"a\"] = nil mark(\"trocado\")",
        // closures
        "let a = probe(1) let f = fn() => a mark(\"criada\") f = nil mark(\"largada\") a = nil mark(\"fora\")",
        "for i in 0..3 { let a = probe(i) keep(fn() => a) mark(\"volta\", i) } mark(\"fora\")",
        "let f = hold(1) mark(\"guardada\") f = nil mark(\"largada\")",
        "let xs = [i for i in [probe(1), probe(2)]] mark(\"lista\") xs = nil mark(\"fora\")",
        "let n = len([1 for i in [probe(1), probe(2)] if later(i)]) mark(\"contado\", n)",
        "let fs = [fn() => i for i in [probe(1), probe(2)]] mark(\"lista\") fs.pop() mark(\"uma\") fs = nil mark(\"fora\")",
        // defer
        "defer mark(\"defer\") let a = probe(1) mark(\"fim\")",
        "let a = probe(1) defer mark(\"um\") defer mark(\"dois\") if true { defer mark(\"dentro\") let b = probe(2) mark(\"bloco\") } mark(\"fim\")",
        "for i in 0..4 { defer mark(\"defer\", i) let a = probe(i) if i == 1 { let b = probe(10) continue } if i == 2 { break } mark(\"volta\", i) } mark(\"fora\")",
        "defer mark(\"fora\") if true { defer mark(\"dentro\") let a = probe(1) let b = 1 / zero() }",
        "let v = cleaned(0) mark(\"fora\", v)",
        "let v = cleaned(1) mark(\"fora\", v)",
        "let v = cleaned(2) mark(\"fora\", v)",
    ];
    let helpers = "fn keep(x) { let y = x return y }\nfn drop_it(x) { let y = [x] mark(\"na funcao\") }\n\
                   fn early(n) { let a = probe(5) if n == 1 { let b = probe(6) return nil } mark(\"fim da funcao\") }\n\
                   fn nested(n) { let a = probe(5) for i in 0..3 { let b = probe(6) if n == 1 { let c = 7 return c } let d = Err(n)? } }\nfn zero() { return 0 }\n\
                   fn hold(n) { let a = probe(n) let b = 1 return fn() => a }\nfn later(x) { mark(\"visto\") return true }\n\
                   fn cleaned(n) { let a = probe(5) defer mark(\"defer 1\", n) for i in 0..3 { let b = probe(6) defer mark(\"defer 2\", i) if n == 1 { let c = 7 return c } \
                   if n == 2 { let d = Err(n)? } } return n }\n";
    for body in cases {
        let src = format!("{helpers}fn main() {{ {body} }}");
        let (tree, bytecode) = (diary(&src, false), diary(&src, true));
        assert!(tree.iter().any(|l| l.starts_with("fim ")), "nothing died in: {body}");
        assert_eq!(tree, bytecode, "\n{body}");
    }
}

/// No avaliador, uma closure guardada no escopo que ela própria usa é um ciclo, e espera pelo colector.
/// Aqui só vai para o escopo o que uma closure usa: a `f` fica num registo, e não há ciclo.
#[test]
fn uma_closure_guardada_numa_variavel_nao_faz_um_ciclo() {
    let src = "fn main() { for i in 0..2 { let a = probe(i) let f = fn() => a mark(\"volta\", i) } mark(\"fora\") }";
    assert_eq!(diary(src, true), ["volta 0", "fim 0", "volta 1", "fim 1", "fora", "devolve nil"]);
}

/// Uma função que se chama a si própria não se pode segurar a si própria: o fim da tarefa esvazia o
/// global, e tem de sobrar zero.
#[test]
fn uma_funcao_compilada_nao_se_segura_a_si_propria() {
    let g = crate::try_load("fn f(n) { if n == 0 { return 0 } return f(n - 1) }\nfn main() { return f(20) }").expect("loads");
    let Some(Value::Closure(f)) = crate::lookup(&g, "f") else { panic!("no `f`") };
    let weak = Rc::downgrade(&f);
    let v = crate::run_loaded(g.clone()).expect("runs");
    assert!(matches!(v, Value::Int(0)));
    assert_eq!(f.code.state.get(), READY, "`f` ran {WARM_CALLS}+ times and was not compiled");
    drop(f);
    drop(g.borrow_mut().clear());
    assert!(weak.upgrade().is_none(), "the compiled code keeps its own closure alive");
}

/// O que se procurou no global deixa de valer quando o global muda.
#[test]
fn trocar_uma_funcao_no_global_ve_se_logo() {
    let g = crate::try_load("fn a() { return 1 }\nfn b() { return 2 }\nfn f() { let t = 0 for i in 0..6 { t += a() } return t }").expect("loads");
    let f = crate::lookup(&g, "f").expect("`f`");
    let call = || match crate::call(f.clone(), vec![]) {
        Ok(Value::Int(n)) => n,
        other => panic!("{other:?}"),
    };
    assert_eq!(call(), 6);
    let b = crate::lookup(&g, "b").expect("`b`");
    g.borrow_mut().define("a", b);
    assert_eq!(call(), 12);
}
