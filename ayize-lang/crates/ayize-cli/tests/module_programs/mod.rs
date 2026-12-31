//! Programas com tipos de outros módulos (AEP-0075), para o `jit_equivalence` e o `aot_native`: cada um
//! diz o que se espera dele, para que dois modos a falhar da mesma maneira não passem por equivalentes.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Expect {
    /// O backend compila-o. Se deixar de o fazer, é uma regressão de cobertura.
    Compiles,
    /// Está fora do que o backend compila: o `--jit` interpreta-o e o `--native` recusa-o. Quando o
    /// backend o passar a compilar, muda aqui para `Compiles`.
    Interprets,
    /// Falha com este código, ao verificar ou ao correr.
    Fails(&'static str),
}

pub const PROGRAMS: &[(&str, &str, Expect)] = &[
    ("privado-local", include_str!("privado-local.az"), Expect::Compiles),
    ("impl-contrato", include_str!("impl-contrato.az"), Expect::Compiles),
    ("enum-corpo", include_str!("enum-corpo.az"), Expect::Compiles),
    ("enum-sem-anotacao", include_str!("enum-sem-anotacao.az"), Expect::Compiles),
    ("structs-em-metodos", include_str!("structs-em-metodos.az"), Expect::Compiles),
    ("literal", include_str!("literal.az"), Expect::Interprets),
    ("anotacao", include_str!("anotacao.az"), Expect::Interprets),
    ("colisao-struct", include_str!("colisao-struct.az"), Expect::Interprets),
    ("colisao-variante", include_str!("colisao-variante.az"), Expect::Interprets),
    ("variante-sem-dados", include_str!("variante-sem-dados.az"), Expect::Interprets),
    ("tipo-na-assinatura-sem-uso", include_str!("tipo-na-assinatura-sem-uso.az"), Expect::Compiles),
    ("enum-local", include_str!("enum-local.az"), Expect::Interprets),
    ("alias-de-stdlib", include_str!("alias-de-stdlib.az"), Expect::Interprets),
    ("padrao-let-for", include_str!("padrao-let-for.az"), Expect::Interprets),
    ("generico", include_str!("generico.az"), Expect::Interprets),
    ("campo-de-struct", include_str!("campo-de-struct.az"), Expect::Interprets),
    ("94-tipos-com-prefixo", include_str!("../../../../conformance/94-tipos-com-prefixo.az"), Expect::Interprets),
    ("tipo-errado", include_str!("tipo-errado.az"), Expect::Fails("E0554")),
    ("privado-de-fora", include_str!("privado-de-fora.az"), Expect::Fails("E0557")),
    ("limite-nao-cumprido", include_str!("limite-nao-cumprido.az"), Expect::Fails("E0554")),
    ("impl-inexistente", include_str!("impl-inexistente.az"), Expect::Fails("E0617")),
    ("tipo-inexistente", include_str!("tipo-inexistente.az"), Expect::Fails("E0617")),
    ("impl-de-tipo-que-nao-ha", include_str!("impl-de-tipo-que-nao-ha.az"), Expect::Fails("E0617")),
    ("padrao-sem-prefixo", include_str!("padrao-sem-prefixo.az"), Expect::Fails("E0515")),
    ("so-import", include_str!("so-import.az"), Expect::Fails("E0432")),
];

/// Uma pasta só deste teste, com o módulo `formas` da conformance e todos os programas.
pub fn project(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ayize_{test}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let src = dir.join("ayize_modules/formas/src");
    std::fs::create_dir_all(&src).expect("create the module folder");
    std::fs::write(src.join("formas.az"), include_str!("../../../../conformance/ayize_modules/formas/src/formas.az"))
        .expect("write the module");
    for (name, text, _) in PROGRAMS {
        std::fs::write(dir.join(format!("{name}.az")), text).expect("write the program");
    }
    dir
}

/// Corre o comando na pasta e devolve o código de saída, o stdout e o stderr.
pub fn output(dir: &Path, program: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(program).args(args).current_dir(dir).output().expect("launch the program");
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// Corre-o no interpretador e confirma que acaba como `expect` diz.
pub fn interpret(dir: &Path, name: &str, expect: Expect) -> (Option<i32>, String) {
    let (code, stdout, stderr) = output(dir, Path::new(env!("CARGO_BIN_EXE_ayize")), &["run", &format!("{name}.az")]);
    match expect {
        Expect::Fails(error) => {
            assert!(code != Some(0) && stderr.contains(error), "{name}: expected {error}, got {code:?}\n{stderr}");
        }
        _ => assert!(code == Some(0) && !stdout.is_empty(), "{name}: {code:?}\n{stderr}"),
    }
    (code, stdout)
}
