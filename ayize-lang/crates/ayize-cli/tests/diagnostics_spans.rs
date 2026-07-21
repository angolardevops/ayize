//! Testes de integração do render de diagnósticos com spans reais (fase 2 dos
//! spans): corre o binário `ayize` sobre ficheiros `.az` e verifica no stderr
//! que o caret aponta à linha:coluna EXACTA do identificador e que a sugestão
//! estruturada (`hint: did you mean ...`) é exibida.

use std::path::PathBuf;
use std::process::Command;

/// Escreve `src` num `.az` temporário único e devolve o caminho.
fn scratch(name: &str, src: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ayize_diag_spans_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir scratch");
    let p = dir.join(name);
    std::fs::write(&p, src).expect("write scratch .az");
    p
}

/// Corre `ayize run <file>` e devolve o stderr (o programa é inválido — o run
/// recusa e imprime os diagnósticos; o exit code tem de ser de falha).
fn run_stderr(path: &PathBuf) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .arg("run")
        .arg(path)
        .env_remove("AYIZE_LANG") // mensagens em inglês, independentes do ambiente
        .output()
        .expect("launch ayize");
    assert!(
        !out.status.success(),
        "esperava exit de falha para {} — stderr: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// O bloco de contexto que `fmt_source_context` produz para `ident` na linha
/// `line_text` (a linha é impressa com 4 espaços de prefixo; o caret alinha
/// por baixo do identificador, com o comprimento do identificador).
fn caret_block(line_text: &str, ident: &str) -> String {
    let col = line_text.find(ident).expect("ident na linha");
    format!(
        "    {line_text}\n    {}{}",
        " ".repeat(col),
        "^".repeat(ident.len())
    )
}

#[test]
fn e0425_caret_no_uso_e_did_you_mean() {
    let src = "fn main() {\n    let contagem = 1\n    print(contagem)\n    return contagm\n}\n";
    let p = scratch("e0425.az", src);
    let err = run_stderr(&p);

    // linha e coluna exactas: o caret está sob `contagm` na linha 4 (uso).
    assert!(err.contains(", line 4\n"), "sem 'line 4' no stderr:\n{err}");
    let block = caret_block("    return contagm", "contagm");
    assert!(err.contains(&block), "caret errado.\nesperava:\n{block}\nstderr:\n{err}");
    assert!(
        err.contains("[E0425] error: name `contagm` is not in scope"),
        "sem a mensagem E0425:\n{err}"
    );
    // a sugestão estruturada da análise, renderizada como linha `hint:`.
    assert!(
        err.contains("hint: did you mean `contagem`?"),
        "sem did-you-mean:\n{err}"
    );
}

#[test]
fn e0431_caret_na_declaracao() {
    let src = "fn main() {\n    let naousada = 1\n    return 0\n}\n";
    let p = scratch("e0431.az", src);
    let err = run_stderr(&p);

    // o caret está sob `naousada` na linha 2 (declaração), não noutro sítio.
    assert!(err.contains(", line 2\n"), "sem 'line 2' no stderr:\n{err}");
    let block = caret_block("    let naousada = 1", "naousada");
    assert!(err.contains(&block), "caret errado.\nesperava:\n{block}\nstderr:\n{err}");
    assert!(
        err.contains("[E0431] error: variable `naousada` is never used"),
        "sem a mensagem E0431:\n{err}"
    );
    // a dica estática por código continua a existir quando não há hint estruturada.
    assert!(err.contains("hint:"), "sem linha de hint:\n{err}");
}
