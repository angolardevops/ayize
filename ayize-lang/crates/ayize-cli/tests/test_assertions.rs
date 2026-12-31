//! As asserções dos testes (AEP-0073, §4 a §6): o que tem de reprovar, e o que a falha mostra.
//!
//! As linhas da tabela da motivação do AEP que são de asserções estão aqui: três delas passavam.

use std::path::PathBuf;
use std::process::Command;

fn ayize_test(name: &str, src: &str, backend: &str) -> (Option<i32>, String) {
    let dir = std::env::temp_dir().join(format!("ayize_assertions_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir scratch");
    let p: PathBuf = dir.join(format!("{name}.az"));
    std::fs::write(&p, src).expect("write scratch .az");
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .arg("test")
        .arg(&p)
        .env("AYIZE_SCHED", backend)
        .env_remove("AYIZE_LANG")
        .output()
        .expect("launch ayize");
    (out.status.code(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// Uma linha dentro de um teste, com `test` importado.
fn body(line: &str) -> String {
    format!("import test\n{HELPERS}\nfn test_a() {{\n    {line}\n}}\n")
}

const HELPERS: &str = "import linalg\nstruct Item { nome, preco }\nfn f(x) { return x * 2 }";

fn slug(s: &str) -> String {
    s.bytes().fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(b.into())).to_string()
}

fn reprova(line: &str, wants: &[&str]) {
    let (code, text) = ayize_test(&slug(line), &body(line), "green");
    assert_eq!(code, Some(1), "`{line}` tinha de reprovar:\n{text}");
    for w in wants {
        assert!(text.contains(w), "`{line}`: falta `{w}`:\n{text}");
    }
}

fn passa(line: &str) {
    let (code, text) = ayize_test(&slug(line), &body(line), "green");
    assert!(code == Some(0) && text.contains("1 passed"), "`{line}` tinha de passar:\n{text}");
}

// ── a tabela da motivação ──

#[test]
fn assert_mostra_os_dois_lados() {
    reprova("assert(f(2) == 5)", &["[E0550] assertion failed\n", "      f(2) == 5\n", "      left:  4\n", "      right: 5\n"]);
    reprova("assert(f(2) == 5, \"o dobro de 2\")", &["[E0550] assertion failed: o dobro de 2\n", "f(2) == 5", "left:  4", "right: 5"]);
    reprova("assert(f(2) == 5, message: \"com nome\")", &["assertion failed: com nome", "left:  4"]);
    for (op, line) in [("!=", "assert(f(2) != 4)"), ("<", "assert(f(2) < 4)"), ("<=", "assert(f(2) <= 3)"), (">", "assert(f(2) > 4)"), (">=", "assert(f(2) >= 5)")] {
        reprova(line, &[&format!("f(2) {op} "), "left:  4", "right: "]);
    }
}

#[test]
fn assert_sem_comparacao_mostra_a_condicao() {
    reprova("let ok = false\n    assert(ok && f(1) == 2)", &["[E0550] assertion failed\n", "      ok && f(1) == 2\n"]);
    reprova("assert([1, 2].contains(3), \"três\")", &["assertion failed: três", "[1, 2].contains(3)"]);
}

#[test]
fn to_equal_usa_a_igualdade_da_linguagem() {
    passa("test.expect(1).to_equal(1.0)");
    passa("test.expect(1).to_be(1.0)");
    reprova("test.expect(1).not().to_equal(1.0)", &["E0550"]);
    reprova("test.expect([\"a\", 1]).to_equal([\"a\", \"1\"])", &["[\"a\", 1]", "[\"a\", \"1\"]", "at [1]: 1 (integer) != \"1\" (string)"]);
}

#[test]
fn um_limite_que_nao_e_numero_reprova() {
    for line in [
        "test.expect(5).to_be_greater_than(\"dez\")",
        "test.expect(5).to_be_greater_than(nil)",
        "test.expect(5).to_be_greater_than()",
        "test.expect(5).not().to_be_less_than(\"dez\")",
        "test.expect(5).to_be_between(\"a\", \"b\")",
        "test.expect(5).to_be_between(1, nil)",
    ] {
        reprova(line, &["E05"]);
    }
    reprova("test.expect(5).to_be_greater_than(\"dez\")", &["E0531", "number", "string"]);
    passa("test.expect(5).to_be_between(1, 5)");
    passa("test.expect(5).to_be_greater_than(4.5)");
    reprova("test.expect(5).to_be_greater_than(5)", &["E0550", "5"]);
}

#[test]
fn to_contain_procura_em_todos_os_contentores() {
    passa("test.expect({\"a\": 1}).to_contain(\"a\")");
    passa("test.expect(set{1, 2}).to_contain(2)");
    passa("test.expect((1, \"b\")).to_contain(\"b\")");
    reprova("test.expect({\"a\": 1}).not().to_contain(\"a\")", &["E0550"]);
    reprova("test.expect(set{1}).to_contain(2)", &["E0550", "does not contain"]);
    // Onde não há elementos não há resposta: nem o `not()` passa.
    for line in ["test.expect(5).to_contain(5)", "test.expect(5).not().to_contain(1)", "test.expect(\"abc\").not().to_contain(1)", "test.expect({\"a\": 1}).not().to_contain(1)"] {
        reprova(line, &["E0531", "to_contain"]);
    }
}

#[test]
fn to_match_usa_uma_expressao_regular() {
    passa("test.expect(\"abc123\").to_match(\"[0-9]+\")");
    passa("test.expect(\"abc\").not().to_match(\"[0-9]+\")");
    reprova("test.expect(\"abc\").to_match(\"^b\")", &["E0550", "\"abc\"", "\"^b\""]);
    reprova("test.expect(\"abc\").not().to_match(\"[\")", &["E0531", "to_match"]);
}

#[test]
fn tamanho_de_um_valor_que_nao_o_tem_reprova() {
    passa("test.expect(set{}).to_be_empty()");
    passa("test.expect(set{1, 2}).to_have_length(2)");
    passa("test.expect((1, 2)).to_have_length(2)");
    for line in ["test.expect(5).not().to_be_empty()", "test.expect(nil).to_be_empty()", "test.expect(5).to_have_length(1)", "test.expect([1]).not().to_have_length(-1)"] {
        reprova(line, &["E0531"]);
    }
}

// ── assert_eq, assert_ne ──

#[test]
fn assert_eq_e_assert_ne() {
    passa("assert_eq(f(2), 4)\n    assert_eq(1, 1.0)\n    assert_ne(1, 2)\n    assert_eq([1, [2]], [1, [2]], \"listas\")");
    reprova("assert_eq(f(2), 5)", &["[E0550] assertion failed\n", "      actual:   4\n", "      expected: 5\n"]);
    reprova("assert_eq(f(2), 5, \"o dobro\")", &["assertion failed: o dobro", "actual:   4"]);
    reprova("assert_eq(f(2), 5, message: \"o dobro\")", &["assertion failed: o dobro"]);
    reprova("assert_ne(f(2), 4)", &["E0550", "both are 4"]);
    reprova("assert_eq(1)", &["E05"]);
    reprova("assert_eq(1, 1, 1, 1)", &["E05"]);
}

#[test]
fn nan_nunca_e_igual_e_a_mensagem_explica() {
    reprova("let nan = 0.0 / 0.0\n    assert_eq(nan, nan)", &["NaN is never equal to anything"]);
}

#[test]
fn valores_que_o_igual_nao_compara_dizem_no() {
    reprova("assert_eq(linalg.vector([1.0]), linalg.vector([1.0]))", &["E0550", "`==` never holds between two Tensor values", "assert_close"]);
    reprova("assert_eq(f, fn(x) => x)", &["E0550", "never holds between two function"]);
}

// ── como se mostram os valores ──

#[test]
fn a_diferenca_diz_o_caminho() {
    reprova(
        "assert_eq([Item { nome: \"a\", preco: 3 }, Item { nome: \"b\", preco: 4 }], [Item { nome: \"a\", preco: 4 }, Item { nome: \"c\", preco: 4 }])",
        &["at [0].preco: 3 != 4 (and 1 more)"],
    );
    reprova("assert_eq({\"a\": {\"b\": 1}}, {\"a\": {\"b\": 2}})", &["at [\"a\"][\"b\"]: 1 != 2"]);
    reprova("assert_eq({\"a\": 1}, {\"b\": 1})", &["at [\"a\"]: only in the actual value", "(and 1 more)"]);
    reprova("assert_eq([1, 2, 3], [1, 2])", &["at [2]: only in the actual value"]);
    reprova("assert_eq([1], [1, 9])", &["at [1]: only in the expected value"]);
    reprova("assert_eq(Ok([1]), Ok([2]))", &["at [0]: 1 != 2"]);
    reprova("assert([1, 2] == [1, 3])", &["at [1]: 2 != 3"]);
    reprova("assert_eq([1], [1.0])", &["at [0]: 1 (integer) != 1.0 (float)"]);
    reprova("assert_eq(set{1, 2}, set{2, 3})", &["only in the actual value: 1", "(and 1 more)"]);
}

#[test]
fn textos_com_varias_linhas_saem_linha_a_linha() {
    reprova(
        "assert_eq(\"um\\ndois\\ntrês\", \"um\\n2\\ntrês\")",
        &["      - 2\n", "      + dois\n", "- expected, + actual"],
    );
}

#[test]
fn um_valor_enorme_e_cortado() {
    let (code, text) = ayize_test("enorme", &body("assert_eq(\"x\".repeat(5000), \"y\")"), "green");
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("more characters)") && text.len() < 4000, "{} bytes:\n{text}", text.len());
}

#[test]
fn uma_lista_que_se_contem_nao_rebenta() {
    reprova("let mut a = [1]\n    a.push(a)\n    let mut b = [2]\n    b.push(b)\n    assert_eq(a, b)", &["at [0]: 1 != 2"]);
}

// ── assert_err ──

#[test]
fn assert_err_devolve_o_erro() {
    passa("let e = assert_err(\"abc\".to_int(), contains: \"abc\")\n    assert(str(e).contains(\"abc\"))");
    passa("assert_eq(assert_err(Err(7)), 7)");
    reprova("assert_err(Ok(5))", &["E0550", "expected an Err, got Ok(5)"]);
    reprova("assert_err(Err(\"tempo\"), contains: \"rede\")", &["E0550", "\"tempo\"", "does not contain \"rede\""]);
    reprova("assert_err(5)", &["E0531", "Result"]);
    reprova("assert_err(Err(\"a\"), contains: 5)", &["E0531", "contains"]);
    reprova("assert_err(Err(\"a\"), contem: \"a\")", &["E0581", "contem"]);
}

// ── assert_close ──

#[test]
fn assert_close_com_numeros_listas_e_tensores() {
    passa("assert_close(0.1 + 0.2, 0.3)");
    passa("assert_close([0.1 + 0.2, 1], [0.3, 1.0])");
    passa("assert_close(linalg.vector([0.1 + 0.2]), linalg.vector([0.3]))");
    passa("assert_close(1e-12, 0.0, abs: 1e-9)");
    passa("assert_close([], [])");
    reprova("assert_close(1.0, 1.1)", &["E0550", "1.0", "1.1"]);
    reprova("assert_close([1.0, 2.0, 5.0], [1.0, 2.5, 9.0], message: \"pesos\")", &["assertion failed: pesos", "largest difference at [2]: 5.0 and 9.0"]);
    reprova("assert_close(linalg.matrix(2, 2, [1.0, 2.0, 3.0, 4.0])?, linalg.matrix(2, 2, [1.0, 2.0, 3.0, 9.0])?)", &["at [1][1]: 4.0 and 9.0"]);
    reprova("assert_close(1e-12, 0.0)", &["E0550", "`abs`"]);
    reprova("assert_close([1.0], [1.0, 2.0])", &["E0550", "shape"]);
    reprova("let nan = 0.0 / 0.0\n    assert_close(nan, nan, abs: 1e9)", &["E0550", "NaN"]);
    reprova("assert_close(1.0, 1.0, rel: -1.0)", &["E0531", "rel"]);
    reprova("let nan = 0.0 / 0.0\n    assert_close(1.0, 1.0, abs: nan)", &["E0531", "abs"]);
    reprova("assert_close(\"a\", \"a\")", &["E0531", "string"]);
    reprova("assert_close(true, 1)", &["E0531", "boolean"]);
    reprova("assert_close(1.0, 1.0, 0.1)", &["E05"]);
}

/// A tabela é do `math.isclose(a, b, rel_tol=rel, abs_tol=abs)` do Python 3.
#[test]
fn assert_close_coincide_com_o_isclose_do_python() {
    let table = [
        ("1.0", "1.0", "0.0", "0.0", true),
        ("1.0", "1.0000000001", "1e-9", "0.0", true),
        ("1.0", "1.00000001", "1e-9", "0.0", false),
        ("1e300", "1.0000000001e300", "1e-9", "0.0", true),
        ("0.0", "1e-10", "1e-9", "0.0", false),
        ("0.0", "1e-10", "0.0", "1e-9", true),
        ("-1.0", "1.0", "1e-9", "0.0", false),
        ("-1.0", "1.0", "1e-9", "2.0", true),
        ("9.0", "10.0", "0.1", "0.0", true),
        ("8.9", "10.0", "0.1", "0.0", false),
        ("1.0 / 0.0", "1.0 / 0.0", "1e-9", "0.0", true),
        ("1.0 / 0.0", "-1.0 / 0.0", "1e-9", "0.0", false),
        ("1.0 / 0.0", "1e308", "0.5", "1e308", false),
        ("0.0 / 0.0", "0.0 / 0.0", "1.0", "1e308", false),
    ];
    let mut src = String::from("import task\n");
    for (i, (a, b, rel, abs, near)) in table.iter().enumerate() {
        let call = format!("task.guard(fn() => assert_close({a}, {b}, rel: {rel}, abs: {abs}))");
        src += &format!("fn test_{i}() {{ assert(is_ok({call}) == {near}, \"{a} {b} {rel} {abs}\") }}\n");
    }
    let (code, text) = ayize_test("isclose", &src, "green");
    assert!(code == Some(0) && text.contains(&format!("{} passed", table.len())), "{text}");
}

// ── o que não pode mudar ──

/// Cada lado calcula-se uma vez, da esquerda para a direita, e a mensagem depois.
#[test]
fn os_operandos_calculam_se_uma_vez_e_por_ordem() {
    let src = "fn diz(s: string, v: dyn) -> dyn {\n    print(s)\n    return v\n}\n\
               fn test_certo() { assert(diz(\"e1\", 1) == diz(\"d1\", 1), diz(\"m1\", \"x\")) }\n\
               fn test_errado() { assert(diz(\"e2\", 1) == diz(\"d2\", 2), diz(\"m2\", \"y\")) }\n";
    for backend in ["threads", "green"] {
        let (code, text) = ayize_test("ordem", src, backend);
        assert_eq!(code, Some(1), "{text}");
        let said: Vec<&str> = text.lines().map(str::trim).filter(|l| l.len() == 2 && l.ends_with(['1', '2'])).collect();
        assert_eq!(said, ["e1", "d1", "m1", "e2", "d2", "m2"], "[{backend}]\n{text}");
    }
}

/// Uma função do programa com o mesmo nome continua a ganhar à embutida.
#[test]
fn uma_funcao_do_programa_ganha_a_embutida() {
    let src = "fn assert(c: bool) { print(\"meu\", c) }\nfn assert_eq(a: int, b: int) { print(\"meu eq\", a, b) }\n\
               fn test_a() {\n    assert(1 == 2)\n    assert_eq(1, 2)\n}\n";
    let (code, text) = ayize_test("minha", src, "green");
    assert!(code == Some(0) && text.contains("meu false") && text.contains("meu eq 1 2"), "{text}");
}

/// `assert(x == 300)` com um `u8` compara os valores, como fora do `assert`.
#[test]
fn a_comparacao_e_a_mesma_que_fora_do_assert() {
    passa("let x = u8(5)\n    assert(x == 5)\n    assert(x != 300)\n    assert(5 == x)");
    passa("let x: u8 = 5\n    assert(x + 1 == 6)\n    assert(x < 6)");
    reprova("assert(1 < \"a\")", &["E0510"]);
    reprova("assert(5)", &["E0550", "expects a boolean, got integer"]);
}

#[test]
fn o_task_guard_recebe_a_mesma_mensagem() {
    let src = "import task\nfn test_a() {\n    let e = assert_err(task.guard(fn() { assert(1 + 1 == 3, \"conta\") }))\n    \
               let t = str(e)\n    assert(t.contains(\"conta\"))\n    assert(t.contains(\"1 + 1 == 3\"))\n    assert(t.contains(\"left:  2\"))\n}\n";
    let (code, text) = ayize_test("guard", src, "green");
    assert_eq!(code, Some(0), "{text}");
}

/// A mensagem pode ser a última a ler uma variável da comparação, e o motor tira-lhe então o valor (AEP-0057).
#[test]
fn a_mensagem_nao_leva_os_valores_da_comparacao() {
    reprova("let xs = [1, 2]\nassert(xs == [3], str(xs + [9]))", &["failed: [1, 2, 9]\n", "left:  [1, 2]\n", "right: [3]\n"]);
    reprova("let xs = [1, 2]\nassert([3] == xs, str(xs.with(0, 7)))", &["failed: [7, 2]\n", "left:  [3]\n", "right: [1, 2]\n"]);
    reprova("let xs = [1, 2]\nassert(xs == xs + [3])", &["left:  [1, 2]\n", "right: [1, 2, 3]\n"]);
}

/// Em posição de cauda, a asserção mostra os valores na mesma.
#[test]
fn uma_assercao_no_fim_de_um_lambda() {
    reprova("let g = fn(x) => assert(x == 2)\ng(1)", &["x == 2\n", "left:  1\n"]);
    reprova("let g = fn(x) { assert_eq(x, 2) }\ng(1)", &["actual:   1\n", "expected: 2\n"]);
}
