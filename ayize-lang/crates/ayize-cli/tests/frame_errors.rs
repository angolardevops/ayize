//! Operações sobre tabelas que davam uma resposta errada em silêncio (`nil`, `false` ou zero linhas)
//! são erros, com o código, a causa e o que fazer. São erros de execução, que a suite
//! `conformance/neg` não vê: essa só corre `ayize check`.

use std::process::Command;

/// Corre `expr` sobre uma tabela com texto, inteiros e um nulo, e devolve a saída de erro. O `df` chega
/// por um parâmetro sem anotação: sabendo o tipo, o `check` recusava vários destes casos antes de correr.
fn error_of(name: &str, expr: &str) -> String {
    let path = std::env::temp_dir().join(format!("ayize_frame_{}_{name}.az", std::process::id()));
    let src = format!(
        "import data\nfn main() {{\n  let df = data.from_csv(\"loja,qtd\\nA,3\\nB,\\n\")\n  print(probe(df))\n}}\nfn probe(df) {{\n  return {expr}\n}}\n"
    );
    std::fs::write(&path, src).expect("write");
    let out = Command::new(env!("CARGO_BIN_EXE_ayize")).arg("run").arg(&path).output().expect("run");
    let _ = std::fs::remove_file(&path);
    assert!(!out.status.success(), "{expr} devia falhar: {}", String::from_utf8_lossy(&out.stdout));
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn operacoes_que_falhavam_em_silencio_sao_erros() {
    let cases = [
        ("df.col(\"qtdd\")", "[E0553] no column `qtdd` in frame\n  hint: did you mean `qtd`?"),
        ("df.filter(df.col(\"qtd\"))", "[E0531] filter needs booleans, but row 0 is int `3`"),
        ("df.filter([1, 0])", "[E0531] filter needs booleans"),
        ("df.col(\"qtd\") == 3", "[E0510] `==` does not compare tables\n  hint: use .eq(…)"),
        ("df != df.head(1)", "[E0510] `!=` does not compare tables\n  hint: compare their rows"),
        ("df.col(\"loja\").mul(2)", "[E0531] mul needs numbers, but row 0 is string `A`"),
        ("df.col(\"qtd\").mul()", "[E0533] mul: missing argument 1"),
        ("df.sum(\"loja\")", "[E0531] sum needs numbers"),
        ("df.col(\"loja\").median()", "[E0531] median needs numbers"),
        ("df.col(\"loja\").std()", "[E0531] std needs numbers"),
        ("df.group_by(\"qtd\", {\"loja\": \"sum\"})", "[E0531] `sum` needs a numeric column, but `loja` is string"),
        ("df.col(\"loja\").eq(1)", "[E0531] eq: row 0 compares string `A` with int `1`"),
        ("df.col(\"qtd\").eq(nil)", "use .isnull()"),
        ("df.col(\"qtd\").str_upper()", "[E0531] str_upper needs strings"),
        ("df.col(\"loja\").cast(\"int\")", "[E0563] cast(\"int\"): row 0 cannot be cast: `A`\n  hint: use strict: false"),
        ("data.from_cols({\"a\": [[1], 2]})", "[E0531] from_cols: a[0]: expected a scalar cell value"),
        ("data.from_rows([{\"a\": [1]}])", "[E0531] from_rows: row 0, column `a`: expected a scalar"),
        ("df.fillna(\"?\")", "[E0531] fillna: column `qtd` is int, and cannot be filled with string `?`"),
        ("df.rename(\"qtd\", \"loja\")", "[E0534] rename: the frame already has a column `loja`"),
        ("df.sort(\"qtd\", desk: true)", "[E0581] `Frame.sort` has no parameter `desk`"),
        ("df.lazy().filter(\"qtd\", \">\", 1).collect()", "[E0534] unknown comparison `>`"),
        ("df.lazy().filter(\"loja\", \"gt\", 1).collect()", "[E0531] gt: row 0 compares string `A` with int `1`"),
    ];
    for (i, (expr, want)) in cases.iter().enumerate() {
        let err = error_of(&i.to_string(), expr);
        assert!(err.contains(want), "{expr}\nesperado: {want}\nveio: {err}");
    }
}
