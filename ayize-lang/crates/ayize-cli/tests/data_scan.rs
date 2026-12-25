//! `data.scan_*` / `data.sink_*` (AEP-0035) de ponta a ponta: os erros de runtime e o Parquet.

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ayize_data_scan_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Corre `src` em `dir`; devolve (sucesso, stdout, stderr).
fn run(dir: &Path, src: &str) -> (bool, String, String) {
    let f = dir.join("t.az");
    std::fs::write(&f, src).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .arg("run")
        .arg(&f)
        .current_dir(dir)
        .output()
        .unwrap();
    (
        o.status.success(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

#[test]
fn erros_claros_nos_argumentos_e_nos_ficheiros() {
    let d = scratch("erros");
    std::fs::write(d.join("a.csv"), "x,y\n1,2\n").unwrap();
    let cases = [
        ("data.scan_csv(\"a.csv\", columns: [\"z\"])", "no column `z`"),
        ("data.scan_csv(\"a.csv\", where: {\"x\": [\">\", 0]})", "`where:` only works in scan_parquet"),
        ("data.scan_csv(\"a.csv\", batch_rows: 0)", "`batch_rows` must be > 0"),
        ("data.scan_csv(\"a.csv\", colums: [\"x\"])", "has no parameter `colums`"),
        ("data.scan_csv(\"nada/*.csv\")", "E0536"),
        ("data.scan_csv(\"*.parquet\")", "no files match"),
        ("data.sink_csv([1, 2], \"o.csv\")", "element 1 is integer, expected a Frame"),
        ("data.sink_csv(iter.count().map(fn(i) => data.frame()), \"o.csv\")", "E0546"),
    ];
    for (expr, want) in cases {
        let imports = if expr.contains("iter.") { "import data\nimport iter\n" } else { "import data\n" };
        // Num `dyn`, o erro é o da execução, e não o do `check`.
        let (ok, _, err) = run(&d, &format!("{imports}fn main() {{ let data: dyn = data  print({expr}) }}\n"));
        assert!(!ok, "{expr} should fail");
        assert!(err.contains(want), "{expr}: expected `{want}` in:\n{err}");
    }
    assert!(!d.join("o.csv").exists(), "a failed sink leaves no file");
}

#[test]
fn sink_com_colunas_que_mudam_falha_sem_deixar_o_destino() {
    let d = scratch("diverge");
    std::fs::write(d.join("o.csv"), "antes\n").unwrap();
    let (ok, _, err) = run(
        &d,
        "import data\nfn main() {\n  let a = data.from_cols({\"x\": [1]})\n  let b = data.from_cols({\"y\": [2]})\n  print(data.sink_csv([a, b], \"o.csv\"))\n}\n",
    );
    assert!(!ok);
    assert!(err.contains("batch 2 has columns [y]"), "{err}");
    assert_eq!(std::fs::read_to_string(d.join("o.csv")).unwrap(), "antes\n", "the target is untouched");
}

#[cfg(not(feature = "parquet"))]
#[test]
fn sem_a_feature_parquet_o_erro_diz_como_recompilar() {
    let d = scratch("nofeat");
    let (ok, _, err) = run(&d, "import data\nfn main() { print(data.scan_parquet(\"x.parquet\")) }\n");
    assert!(!ok);
    assert!(err.contains("--features parquet"), "{err}");
}

#[cfg(feature = "parquet")]
#[test]
fn parquet_em_lotes_ida_e_volta() {
    let d = scratch("parquet");
    let (ok, out, err) = run(
        &d,
        r#"import data
import iter
fn parte(i: int) {
    let ids = iter.range(i * 1000, i * 1000 + 1000).collect()
    return data.from_cols({"id": ids, "v": ids})
}
fn main() {
    print(data.sink_parquet(iter.range(0, 10).map(parte), "a.parquet", row_group_rows: 2500))
    let lotes = data.scan_parquet("a.parquet", columns: ["v"], batch_rows: 3000)
    print(lotes.map(fn(df) => [df.columns(), df.nrows()]).collect())
    print(data.scan_parquet("*.parquet").map(fn(df) => df.col("v").sum()).reduce(fn(a, b) => a + b))
    print(data.sink_csv(data.scan_parquet("a.parquet"), "a.csv"))
}
"#,
    );
    assert!(ok, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "10000");
    // nenhum lote passa de batch_rows, e só vem a coluna pedida.
    assert_eq!(lines[1], "[[[v], 3000], [[v], 3000], [[v], 3000], [[v], 1000]]");
    assert_eq!(lines[2], "49995000.0");
    assert_eq!(lines[3], "10000");
}

#[cfg(feature = "parquet")]
#[test]
fn where_salta_row_groups_e_recusa_enganos() {
    let d = scratch("where");
    let (ok, out, err) = run(
        &d,
        r#"import data
import iter
fn parte(i: int) {
    let ids = iter.range(i * 1000, i * 1000 + 1000).collect()
    return data.from_cols({"id": ids, "nome": ids.map(fn(x) => "n${x}")})
}
fn main() {
    print(data.sink_parquet(iter.range(0, 10).map(parte), "a.parquet", row_group_rows: 1000))
    print(data.scan_parquet("a.parquet", where: {"id": [">=", 9000]}).map(fn(df) => df.nrows()).collect())
    print(data.scan_parquet("a.parquet", where: {"id": [[">", 2999.5], ["<", 5000]]}, batch_rows: 1000)
        .map(fn(df) => df.col("id").min()).collect())
    print(data.scan_parquet("a.parquet", where: {"id": ["<", 1000], "nome": ["==", "n7"]}).count())
    print(data.scan_parquet("a.parquet", where: {"id": ["<", 0]}).count())
}
"#,
    );
    assert!(ok, "{err}");
    assert_eq!(out, "10000\n[1000]\n[3000.0, 4000.0]\n1\n0\n");
    for (w, want) in [
        (r#"{"id": ["=>", 1]}"#, "use >, >=, <, <=, == or !="),
        (r#"{"idd": [">", 1]}"#, "no column `idd`"),
        (r#"{"nome": [">", 1]}"#, "column `nome` is Utf8, it cannot be compared with an int"),
        (r#"{"id": [">", nil]}"#, "use an int, float, string or bool"),
        (r#"["id"]"#, "expects map<string, list<dyn>>, found list<string>"),
    ] {
        let (ok, _, err) = run(&d, &format!("import data\nfn main() {{ print(data.scan_parquet(\"a.parquet\", where: {w}).count()) }}\n"));
        assert!(!ok, "{w} should fail");
        assert!(err.contains(want), "{w}: expected `{want}` in:\n{err}");
    }
}
