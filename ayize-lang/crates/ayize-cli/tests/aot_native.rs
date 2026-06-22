//! Teste de equivalência do **binário nativo** (AEP-0019 Fase 3): `ayize build --native`
//! compila um programa do subset para um ELF; correr o binário tem de dar EXACTAMENTE a
//! mesma saída que o interpretador (`ayize run`) — o análogo AOT do harness JIT. Também
//! verifica que um programa FORA do subset (uso de `Dynamic`, ex.: string) devolve um ERRO
//! de build limpo e NÃO produz binário (o AOT é opt-in, sem fallback silencioso).
//!
//! Só corre a sério com a feature `jit` (LLVM 18). Sem ela, `--native` recusa de forma
//! limpa e o teste no-opa (passa), para não bloquear a CI base.

use std::process::Command;

/// `ayize run <path>` (interpretador) → stdout sem linhas de diagnóstico (`[...]`).
fn interp_output(bin: &str, path: &std::path::Path) -> String {
    let out = Command::new(bin)
        .arg("run")
        .arg(path)
        .output()
        .expect("failed to launch ayize run");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim_start().starts_with('['))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn native_binary_matches_interpreter() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar (compila com --features jit para correr)");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = std::env::temp_dir();

    // Um programa por tipo escalar de retorno de `main` (int/float/bool).
    let cases: &[&str] = &[
        "fn fib(n: int) -> int { if n < 2 { return n } return fib(n-1) + fib(n-2) }\nfn main() -> int { return fib(20) }\n",
        "fn area(r: float) -> float { return 3.0 * r * r }\nfn main() -> float { return area(2.0) / 2.0 }\n",
        "fn main() -> bool { let a = 3 > 1 && 2 < 5  return a }\n",
        // hello-world (string concat + print), retorno unidade.
        "fn main() { print(\"hello, \" + \"world\") }\n",
        // print de escalares (Display, com `\n`).
        "fn main() { print(42)  print(3.0)  print(true) }\n",
        // float shortest-round-trip (o `%g` daria `0.3`).
        "fn main() { print(0.1 + 0.2) }\n",
        // string em parâmetro/retorno + igualdade.
        "fn echo(s: string) -> string { return s }\nfn main() { print(echo(\"a\" + \"b\"))  if \"x\" == \"x\" { print(\"eq\") } }\n",
        // laço que constrói/concatena strings (smoke test de refcount — sem double-free).
        "fn main() {\n  let mut i = 0\n  while i < 100 {\n    let s = \"x\" + \"y\"\n    print(s)\n    i = i + 1\n  }\n}\n",
    ];

    for (i, src) in cases.iter().enumerate() {
        let src_path = dir.join(format!("ayize_aot_{i}.az"));
        let bin_path = dir.join(format!("ayize_aot_{i}.bin"));
        std::fs::write(&src_path, src).unwrap();

        let build = Command::new(bin)
            .arg("build")
            .arg("--native")
            .arg(&src_path)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .expect("failed to launch ayize build --native");
        assert!(
            build.status.success(),
            "native build failed for case {i}:\n{}",
            String::from_utf8_lossy(&build.stderr)
        );
        assert!(bin_path.exists(), "case {i}: native binary was not produced");

        // corre o binário nativo standalone.
        let native = Command::new(&bin_path)
            .output()
            .expect("failed to run the native binary");
        let native_out = String::from_utf8_lossy(&native.stdout).trim_end().to_string();
        let interp_out = interp_output(bin, &src_path);

        assert_eq!(
            native_out, interp_out,
            "case {i}: native binary output diverges from the interpreter"
        );

        let _ = std::fs::remove_file(&src_path);
        let _ = std::fs::remove_file(&bin_path);
    }
}

#[test]
fn native_build_rejects_out_of_subset() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = std::env::temp_dir();
    // Programa com string → MIR contém `Dynamic` → build error, SEM binário.
    let src_path = dir.join("ayize_aot_dynamic.az");
    let bin_path = dir.join("ayize_aot_dynamic.bin");
    let _ = std::fs::remove_file(&bin_path);
    std::fs::write(&src_path, "fn main() { return \"hello\" }\n").unwrap();

    let out = Command::new(bin)
        .arg("build")
        .arg("--native")
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("failed to launch ayize build --native");

    assert!(
        !out.status.success(),
        "out-of-subset program should NOT build to native"
    );
    assert!(
        !bin_path.exists(),
        "out-of-subset program must not produce a binary (no silent fallback)"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("outside the compiled subset"),
        "expected a clean out-of-subset error, got: {stderr}"
    );
    let _ = std::fs::remove_file(&src_path);
}
