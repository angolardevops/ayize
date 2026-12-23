//! `ayize run x.az | head -1`: quem lê fecha a saída a meio, e o programa acaba em silêncio, como `yes`.

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn programa(nome: &str, codigo: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("ayize-saida-{}-{nome}.az", std::process::id()));
    std::fs::write(&p, codigo).expect("gravar o programa");
    p
}

/// Lê uma linha, fecha o stdout e devolve `(linha, código de saída, stderr)`.
fn le_uma_linha(args: &[&str], nome: &str, codigo: &str) -> (String, Option<i32>, String) {
    let p = programa(nome, codigo);
    let mut filho = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .args(args)
        .arg(&p)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("lançar o ayize");
    let mut linha = String::new();
    BufReader::new(filho.stdout.take().expect("stdout")).read_line(&mut linha).expect("ler"); // e fecha-o
    // Um programa que não pare aqui escreve para sempre: o teste mata-o em vez de ficar preso.
    let prazo = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let estado = loop {
        if let Some(e) = filho.try_wait().expect("esperar") {
            break Some(e);
        }
        if std::time::Instant::now() > prazo {
            let _ = filho.kill();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let mut err = String::new();
    filho.stderr.take().expect("stderr").read_to_string(&mut err).expect("ler o stderr");
    let _ = std::fs::remove_file(&p);
    (linha, estado.expect("o programa não parou com a saída fechada").code(), err)
}

#[test]
fn saida_fechada_termina_em_silencio() {
    let r = le_uma_linha(&["run"], "ciclo", "while true { print(\"linha\") }\n");
    assert_eq!(r, ("linha\n".into(), Some(141), String::new()));
}

#[test]
fn saida_fechada_numa_tarefa_tambem() {
    let r = le_uma_linha(
        &["run"],
        "tarefa",
        "fn escreve() { while true { print(\"linha\") } }\nfn main() { let t = spawn escreve()  print(t.wait()) }\n",
    );
    assert_eq!(r, ("linha\n".into(), Some(141), String::new()));
}

/// O código compilado escreve pelo `ayize-rt`, que ignorava a falha e corria para sempre.
#[test]
fn saida_fechada_no_codigo_compilado() {
    if !cfg!(feature = "jit") {
        return;
    }
    for (nome, valor, linha) in [("str", "\"linha\"", "linha\n"), ("int", "7", "7\n"), ("float", "2.0", "2.0\n")] {
        let codigo = format!("fn main() {{ while true {{ print({valor}) }} }}\n");
        let r = le_uma_linha(&["run", "--jit"], nome, &codigo);
        assert_eq!((r.0.as_str(), r.1, r.2.as_str()), (linha, Some(141), ""), "{nome}");
    }
}

/// Só a saída fechada é silenciosa: um disco cheio diz o que se passou.
#[cfg(target_os = "linux")]
#[test]
fn disco_cheio_diz_a_causa() {
    let p = programa("cheio", "print(\"linha\")\n");
    let cheio = std::fs::OpenOptions::new().write(true).open("/dev/full").expect("/dev/full");
    let o = Command::new(env!("CARGO_BIN_EXE_ayize")).arg("run").arg(&p).stdout(cheio).output().expect("correr");
    let _ = std::fs::remove_file(&p);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(err.contains("cannot write to stdout: No space left"), "{err}");
}
