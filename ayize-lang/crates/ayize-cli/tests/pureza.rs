//! `@pure` (AEP-0058): o que uma função pura não pode fazer é o mesmo erro no `check` e no `run`, antes de
//! correr nada, e o que pode fazer corre sem queixas.

use std::path::{Path, PathBuf};
use std::process::Command;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ayize_pureza_{}_{name}", std::process::id()));
    std::fs::create_dir_all(&d).expect("mkdir");
    d
}

/// Se correu bem, e tudo o que escreveu.
fn ayize(d: &Path, args: &[&str], lang: &str) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ayize")).args(args).current_dir(d).env("AYIZE_LANG", lang).output().expect("ayize");
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// O `check` e o `run` recusam `src`, com `wants` na mensagem, e o `main` não chega a começar.
fn recusa(name: &str, src: &str, wants: &[&str]) {
    let d = dir(name);
    std::fs::write(d.join("p.az"), format!("{src}\nfn main() {{ print(\"started\") }}\n")).expect("escrever");
    for cmd in ["check", "run"] {
        let (ok, text) = ayize(&d, &[cmd, "p.az"], "en");
        assert!(!ok && text.contains("E0623") && !text.contains("started"), "[{name}, {cmd}]\n{text}");
        assert_eq!(text.matches("] error:").count(), 1, "[{name}, {cmd}] só um erro:\n{text}");
        for w in wants {
            assert!(text.contains(w), "[{name}, {cmd}] falta `{w}`:\n{text}");
        }
    }
    std::fs::remove_dir_all(d).ok();
}

fn aceita(name: &str, src: &str, want: &str) {
    let d = dir(name);
    std::fs::write(d.join("p.az"), src).expect("escrever");
    let (ok, text) = ayize(&d, &["check", "p.az"], "en");
    assert!(ok, "[{name}, check]\n{text}");
    let (ok, text) = ayize(&d, &["run", "p.az"], "en");
    assert!(ok && text == want, "[{name}, run]\n{text}");
    std::fs::remove_dir_all(d).ok();
}

#[test]
fn operacoes_impuras() {
    recusa("print", "@pure\nfn f(x: int) -> int {\n    print(x)\n    x\n}", &["`f` is @pure but calls an impure operation: `print`", "line 3"]);
    recusa("pipe", "@pure\nfn f(x: int) { x |> print }", &["`print`"]);
    recusa("interp", "@pure\nfn f(x: int) -> string => \"v ${input(\"\")}\"\nfn input(s: string) -> string { print(s) s }", &["f → input → print"]);
    recusa("relogio", "import time\n@pure\nfn f() -> int => time.unix_millis()", &["`time.unix_millis`"]);
    recusa("ficheiro", "import fs\n@pure\nfn f(p: string) -> bool => fs.exists(p)", &["`fs.exists`"]);
    recusa("aleatorio", "import uuid\n@pure\nfn f() -> dyn => uuid.v4()", &["`uuid.v4`"]);
    recusa("ffi", "import ffi\n@pure\nfn f() -> dyn => ffi.open(\"m\", {})", &["`ffi.open`"]);
    recusa("canal", "@pure\nfn f(c: chan<int>) -> int => <-c", &["`<-`"]);
    recusa("envio", "@pure\nfn f(c: chan<int>) { c <- 1 }", &["`<-`"]);
    recusa("for_canal", "@pure\nfn f(c: chan<int>) -> [int] => [x for x in c]", &["`<-`"]);
    recusa("spawn", "@pure\nfn g() { }\n@pure\nfn f() { spawn g() }", &["`spawn`"]);
}

#[test]
fn alterar_um_valor() {
    recusa("push", "@pure\nfn f(xs: [int]) -> [int] { xs.push(1) xs }", &["changes a value in place: `list.push`", "`xs + [x]`"]);
    recusa("campo", "struct P { x: int }\n@pure\nfn f(p: P) -> P { p.x = 2 p }", &["`P { ..old, x: … }`"]);
    recusa("indice", "@pure\nfn f(xs: [int]) -> [int] { xs[0] = 2 xs }", &["`xs.with(i, x)`"]);
    recusa("indice_soma", "@pure\nfn f(xs: [int]) -> [int] { xs[0] += 2 xs }", &["`xs.with(i, x)`"]);
    recusa("mapa", "@pure\nfn f(m: map<string, int>) { m.remove(\"a\") }", &["`.without(…)`"]);
}

#[test]
fn o_que_esta_fora_da_funcao() {
    let main = |body: &str| format!("fn g() {{\n    let mut n = 0\n{body}\n}}");
    recusa("le_mutavel", &main("    @pure\n    fn f(x: int) -> int => x + n\n    n = 2\n    print(f(1))"), &["`f` is @pure but reads `n`"]);
    recusa("muda_fora", "@pure\nfn f(xs: [int]) -> int {\n    let mut s = 0\n    let g = fn(x) { s = x }\n    xs.map(g).len() + s\n}", &["assigns `s`"]);
    recusa("iter", "import iter\n@pure\nfn f(xs: [int]) -> int { let i = iter.from(xs) i.count() }", &["keeps an iterator"]);
    recusa("iter_param", "import iter\n@pure\nfn f(it: Iter) -> int => it.count()\nfn g() { print(f(iter.range(3))) }", &["keeps an iterator"]);
}

#[test]
fn tipos_que_nao_se_conhecem() {
    recusa("dyn", "@pure\nfn f(x: dyn) -> dyn => x.y()", &["`.y()` on a value whose type is not known", "write its type"]);
    recusa("dyn_campo", "@pure\nfn f(x: dyn) -> dyn => x.y", &["@property"]);
    recusa("dyn_for", "@pure\nfn f(xs: dyn) -> [int] => [x for x in xs]", &["whose type is not known"]);
    recusa("dyn_chamado", "@pure\nfn f(g: dyn) -> dyn => g(1)", &["calls `g`", "`f: fn(int) -> int`"]);
    recusa("guardada", "struct P { g: fn(int) -> int }\n@pure\nfn f(p: P) -> int => p.g(1)", &["a function that was stored in a value"]);
    recusa("guardada_lista", "@pure\nfn f(gs: [fn(int) -> int]) -> int => gs[0](1)", &["a function that was stored in a value"]);
    recusa("guardada_arg", "struct P { g: fn(int) -> int }\n@pure\nfn f(p: P, xs: [int]) -> [int] => xs.map(p.g)", &["a function that was stored in a value"]);
}

/// Um valor de outro tipo que chega a uma variável ou a um acumulador não passa pelo tipo que lá estava.
#[test]
fn um_tipo_que_muda_nao_esconde_um_metodo() {
    let p = "struct P { x: int }\nimpl P {\n    @pure\n    fn a(self) -> int => self.x\n}\n@pure\n";
    for (name, f) in [
        ("se", "fn f(q: dyn, c: bool) -> int {\n    let mut x = P { x: 1 }\n    if c { x = q }\n    x.a()\n}"),
        ("ciclo", "fn f(q: dyn) -> int {\n    let mut x = P { x: 1 }\n    let mut n = 0\n    while n < 5 {\n        n = n + x.a()\n        x = q\n    }\n    n\n}"),
        ("soma", "fn f(q: [dyn]) -> [int] {\n    let mut xs = [P { x: 1 }]\n    xs += q\n    xs.map(fn(x) => x.a())\n}"),
        ("reduce", "fn f(q: dyn) -> dyn => [1, 2].reduce(fn(acc, i) => if i == 1 { q } else { acc }, P { x: 1 }).a()"),
        ("reduce_dentro", "fn f(q: dyn) -> dyn => [1, 2].reduce(fn(acc, i) => if acc.a() == i { q } else { acc }, P { x: 1 })"),
        ("return", "fn f(q: dyn, c: bool) -> [int] {\n    let g = fn(x) {\n        if c { return q }\n        P { x: x }\n    }\n    let one = [1]\n    one.map(g).map(fn(x) => x.a())\n}"),
        ("with", "fn f(q: dyn) -> [int] => [P { x: 1 }].with(0, q).map(fn(x) => x.a())"),
        ("if_expr", "fn f(q: dyn, c: bool) -> int {\n    let x = if c { q } else { P { x: 1 } }\n    x.a()\n}"),
    ] {
        recusa(name, &format!("{p}{f}"), &["`.a()` on a value whose type is not known"]);
    }
    aceita(
        "igual",
        &format!("{p}fn f(ps: [P]) -> int {{\n    let mut best = P {{ x: 0 }}\n    for p in ps {{ if p.x > best.x {{ best = p }} }}\n    ps.reduce(fn(acc, p) => if p.x > acc.x {{ p }} else {{ acc }}, best).a() + best.a()\n}}\nfn main() {{ print(f([P {{ x: 3 }}])) }}\n"),
        "6\n",
    );
}

#[test]
fn a_cadeia_de_chamadas() {
    let base = "fn arredonda(x: float) -> float { print(x) x }\nfn desconto(x: float) -> float => arredonda(x) * 0.9\n@pure\n";
    let chain = "chain: preco → desconto → arredonda → print (p.az:1:35)";
    recusa("cadeia", &format!("{base}fn preco(x: float) -> float => desconto(x)"), &["uses `desconto`, which is not", chain, "remove `@pure` from `preco`"]);
    recusa("map", "fn g(x: int) -> int { print(x) x }\n@pure\nfn f(xs: [int]) -> [int] => xs.map(g)", &["f → g → print"]);
    recusa("sem_marca", "fn g(x: int) -> int => x\n@pure\nfn f(x: int) -> int => g(x)", &["nothing in `g` is impure: write `@pure`"]);
    // Duas funções que se chamam: a procura acaba.
    recusa("ciclo_de_chamadas", "fn a(x: int) -> int => b(x)\nfn b(x: int) -> int => a(x)\n@pure\nfn f(x: int) -> int => a(x)", &["nothing in `a`"]);
    recusa(
        "propriedade",
        "struct P { x: int }\nimpl P {\n    @property\n    fn d(self) -> int { print(1) self.x }\n}\n@pure\nfn f(p: P) -> int => p.d",
        &["f → P.d → print"],
    );
}

#[test]
fn contratos() {
    let c = |ann: &str| format!("contract C {{ {ann}fn a(self) -> int }}\n@pure\nfn f<T: C>(c: T) -> int => c.a()");
    recusa("contrato", &c(""), &["contract `C` does not declare @pure", "write `@pure fn a(…)` in `C`"]);
    let p = |ann: &str| format!("{}\nstruct P {{ x: int }}\nimpl P {{\n    {ann}\n    fn a(self) -> int => self.x\n}}\nfn main() {{ print(f(P {{ x: 1 }})) }}\n", c("@pure "));
    aceita("contrato_ok", &p("@pure"), "1\n");
    let d = dir("contrato_mau");
    std::fs::write(d.join("p.az"), p("")).expect("escrever");
    let (ok, text) = ayize(&d, &["run", "p.az"], "en");
    assert!(!ok && text.contains("E0554") && text.contains("`a` is not `@pure`"), "{text}");
}

#[test]
fn file_pure() {
    let d = dir("file");
    std::fs::write(d.join("p.az"), "@file:pure\nfn g() -> int { print(1) 1 }\n").expect("escrever");
    let (ok, text) = ayize(&d, &["check", "p.az"], "en");
    assert!(!ok && text.contains("`g` is @pure but calls an impure operation: `print`"), "{text}");
}

#[test]
fn modulos_do_utilizador() {
    let d = dir("modulos");
    let write = |f: &str, s: &str| std::fs::write(d.join(f), s).expect("escrever");
    write("p.az", "import lib\n@pure\nfn f(x: int) -> int => lib.caixa(lib.g(x)).valor()\nfn main() { print(f(1)) }\n");
    let ok_lib = "struct Caixa { v: int }\nimpl Caixa {\n    @pure\n    fn valor(self) -> int => self.v\n}\n@pure\nfn caixa(v: int) -> Caixa => Caixa { v: v }\n";
    write("lib.az", &format!("{ok_lib}@pure\nfn g(x: int) -> int => x + 1\n"));
    for cmd in ["check", "run"] {
        let (ok, text) = ayize(&d, &[cmd, "p.az"], "en");
        assert!(ok, "{text}");
    }
    write("lib.az", &format!("{ok_lib}fn g(x: int) -> int {{ print(x) x }}\n"));
    for cmd in ["check", "run"] {
        let (ok, text) = ayize(&d, &[cmd, "p.az"], "en");
        assert!(!ok && text.contains("chain: f → lib.g → print (lib.az:8:23)"), "{text}");
    }
    // A promessa quebrada está no módulo: o erro aponta para o `import`, e diz onde é.
    write("lib.az", &format!("{ok_lib}@pure\nfn g(x: int) -> int {{ print(x) x }}\n"));
    let (ok, text) = ayize(&d, &["run", "p.az"], "en");
    assert!(!ok && text.contains("lib.az:9:23: `g` is @pure") && text.contains("line 1"), "{text}");
    std::fs::remove_dir_all(d).ok();
}

#[test]
fn em_portugues() {
    let d = dir("pt");
    std::fs::write(d.join("p.az"), "@pure\nfn f(xs: [int]) { xs.push(1) }\nfn main() { f([1]) }\n").expect("escrever");
    let (ok, text) = ayize(&d, &["check", "p.az"], "pt");
    assert!(!ok && text.contains("`f` é @pure mas altera um valor: `list.push`") && text.contains("cria um valor novo"), "{text}");
}

#[test]
fn o_que_e_puro_passa() {
    aceita(
        "locais",
        "@pure\nfn soma(xs: [int]) -> int {\n    let mut s = 0\n    for x in xs { s = s + x }\n    let dobro = fn(y) => y * 2\n    dobro(s)\n}\nfn main() { print(soma([1, 2])) }\n",
        "6\n",
    );
    aceita(
        "argumentos",
        "import iter\nimport func\n@pure\nfn aplica(f: fn(int) -> int, x: int) -> int => f(x)\n@pure\nfn dobro(x: int) -> int => x * 2\n@pure\nfn g(s: string) -> [string] {\n    let ls = s.split(\",\").map(fn(l) => l.trim()).filter(fn(l) => !l.is_empty())\n    iter.from(ls).map(fn(l: string) => l.upper()).take(2).collect()\n}\nfn main() {\n    // Uma função pura é tão pura como a que recebe.\n    print(aplica(fn(x) { print(\"efeito\") x }, 1), aplica(func.compose(dobro, dobro), 1), g(\"a, ,b,c\"))\n}\n",
        "efeito\n1 4 [A, B]\n",
    );
    aceita(
        "depois_de_uma_seta",
        "@pure\nfn a(x: int) -> int => x\n@pure\nfn b(x: int) -> int => a(x)\nfn main() { print(b(1)) }\n",
        "1\n",
    );
}

#[test]
fn o_formatador_guarda_a_marca() {
    let d = dir("fmt");
    let src = "@pure\nfn a(x: int) -> int => x\n\n@pure\nfn b(x: int) -> int => a(x)\n\ncontract C {\n    @pure\n    fn m(self) -> int\n}\n\nfn main() {\n    @pure\n    fn local(x: int) -> int => x\n    print(local(b(1)))\n}\n";
    std::fs::write(d.join("p.az"), src).expect("escrever");
    let (ok, text) = ayize(&d, &["fmt", "p.az"], "en");
    assert!(ok, "{text}");
    assert_eq!(std::fs::read_to_string(d.join("p.az")).expect("ler"), src);
}
