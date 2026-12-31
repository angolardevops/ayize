//! `ayize run --time`: o relatório sai em todas as formas de acabar, sem tocar no que o programa escreve.
//! Os tempos só se comparam com margens enormes: a máquina pode estar ocupada.

use std::process::{Command, Output};

fn run(tag: &str, src: &str, args: &[&str]) -> Output {
    let d = std::env::temp_dir().join(format!("ayize-time-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("p.az"), src).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_ayize")).arg("run").args(args).arg("p.az").current_dir(&d).output().unwrap();
    let _ = std::fs::remove_dir_all(&d);
    o
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// O número a seguir a `after`.
fn number(report: &str, after: &str) -> f64 {
    let rest = report.split_once(after).unwrap_or_else(|| panic!("sem `{after}`: {report}")).1.trim_start();
    rest.split(' ').next().unwrap().parse().unwrap_or_else(|e| panic!("{after}: {e}: {report}"))
}

#[test]
fn separa_o_arranque_da_execucao_e_conta_o_colector() {
    let src = "import time\nfn main() {\n    for _ in 0..5000 {\n        let xs: list<dyn> = []\n        xs.push(xs)\n    }\n    time.sleep(0.3)\n    print(\"fim\")\n}\n";
    let o = run("partes", src, &["--time"]);
    let r = stderr(&o);
    assert!(o.status.success(), "{r}");
    assert_eq!(String::from_utf8_lossy(&o.stdout), "fim\n", "o relatório não pode ir para o stdout");
    let (total, startup, exec) = (number(&r, "time:"), number(&r, "= startup"), number(&r, "+ run"));
    assert!(exec >= 300.0 && startup > 0.0 && (total - startup - exec).abs() < 0.2, "{r}");
    assert!(number(&r, "collector:") > 0.0 && r.contains(" runs"), "5000 ciclos passam o limiar do colector: {r}");
    if cfg!(unix) {
        assert!(number(&r, "cpu:") > 0.0 && number(&r, "memory:") > 1.0, "{r}");
        assert!(number(&r, "cpu:") < total * 0.9, "o `sleep` não gasta CPU: {r}");
    }
}

#[test]
fn sai_tambem_com_os_exit_e_com_um_erro() {
    let o = run("exit", "import os\nfn main() {\n    os.exit(3)\n}\n", &["--time"]);
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(stderr(&o).matches("time: ").count(), 1, "{}", stderr(&o));

    let o = run("erro", "fn main() {\n    let xs = [1]\n    print(xs[5])\n}\n", &["--time"]);
    assert!(!o.status.success() && stderr(&o).contains("+ run") && stderr(&o).contains("E0502"), "{}", stderr(&o));

    let o = run("import", "import naohaisto\nfn main() {\n    print(naohaisto.x())\n}\n", &["--time"]);
    assert!(!o.status.success() && stderr(&o).contains("startup only: `main` never ran"), "{}", stderr(&o));
}

#[test]
fn sem_a_opcao_nao_ha_relatorio_e_com_jit_e_erro() {
    let src = "fn main() {\n    print(1)\n}\n";
    let o = run("sem", src, &[]);
    assert!(o.status.success() && o.stderr.is_empty(), "{}", stderr(&o));
    let o = run("jit", src, &["--time", "--jit"]);
    assert!(!o.status.success() && stderr(&o).contains("cannot be used with"), "{}", stderr(&o));
}
