//! Teste diferencial do **backend compilado** (AEP-5): para um corpus de programas no
//! subset numérico, o resultado do **JIT** (`ayize run --jit`) tem de ser idêntico ao
//! do **interpretador** (`ayize run`) — o contrato de equivalência `compilado ≡
//! interpretado`. É o companheiro executável do AEP-5 (como a suite de conformância do
//! AEP-2 é da SPEC).
//!
//! Só corre a sério quando compilado com a feature `jit` (que exige LLVM 18). Sem ela,
//! `--jit` cai no interpretador e o teste no-opa (passa), para não bloquear a CI base.

use std::process::Command;

/// Programas no subset compilável (int/float, aritmética, if/match, while/for, recursão,
/// structs numéricos, booleanos). Cada um deve dar o MESMO resultado por JIT e por interp.
const CORPUS: &[&str] = &[
    "fn fib(n: int) -> int { if n < 2 { return n } return fib(n-1) + fib(n-2) }\nfn main() -> int { return fib(20) }\n",
    "fn fact(n: int) -> int { if n <= 1 { return 1 } return n * fact(n-1) }\nfn main() -> int { return fact(10) }\n",
    "fn main() -> int { let mut s = 0  for i in 0..1000 { s = s + i }  return s }\n",
    "fn main() -> int { let mut n = 1  let mut i = 0  while i < 10 { n = n * 2  i = i + 1 }  return n }\n",
    "fn area(r: float) -> float { return 3.14159 * r * r }\nfn main() -> float { return area(3.0) }\n",
    "fn main() -> float { return 17.0 / 5.0 + 1.0 }\n",
    "fn main() -> int { return if 3 > 2 && 1 < 0 { 10 } else { 20 } }\n",
    "fn main() -> int { let x = 7  return match x { 0 => 100, 7 => 777, _ => -1 } }\n",
    "type P { x: int  y: int\n  fn soma(self) -> int { return self.x + self.y } }\nfn main() -> int { let p = P { x: 3, y: 4 }  return p.soma() }\n",
    "fn main() -> int { return 2 ** 10 + 17 % 5 }\n",
    // ── tuplos (AEP-0019 Fase 1) — construção, desempacotamento, indexação ──
    "fn main() -> int { let t = (3, 4)  let (a, b) = t  return a + b }\n",
    "fn main() -> int { let t = (10, 20, 30)  return t[0] + t[1] + t[2] }\n",
    "fn main() -> float { let t = (2, 1.5)  let (a, b) = t  return a + b }\n",
    "fn dist2(a: int, b: int) -> int { let t = (a, b)  let (x, y) = t  return x * x + y * y }\nfn main() -> int { return dist2(3, 4) }\n",
    // tuplo com string → fora do subset → o JIT cai no interpretador; AMBOS os modos
    // têm de dar o mesmo resultado (a regra de ouro: nunca um nativo errado).
    "fn main() -> int { let t = (1, \"x\")  let (a, b) = t  return a }\n",
    // Result/`?` ainda diferido → fallback; equivalência mantém-se via interpretador.
    "fn safe(n: int) { if n < 0 { return Err(\"neg\") } return Ok(n) }\nfn main() -> int { let r = safe(7)?  return r }\n",
];

fn run(bin: &str, jit: bool, path: &std::path::Path) -> String {
    let mut cmd = Command::new(bin);
    cmd.arg("run");
    if jit {
        cmd.arg("--jit");
    }
    let out = cmd.arg(path).output().expect("failed to launch ayize");
    // descarta as linhas de diagnóstico do JIT (começam por '[') e compara o resto.
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim_start().starts_with('['))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn jit_matches_interpreter() {
    if !cfg!(feature = "jit") {
        eprintln!("feature `jit` desligada — a saltar (compila com --features jit para correr)");
        return;
    }
    let bin = env!("CARGO_BIN_EXE_ayize");
    let dir = std::env::temp_dir();
    let mut failures = Vec::new();
    for (i, src) in CORPUS.iter().enumerate() {
        let path = dir.join(format!("ayize_jit_eq_{i}.az"));
        std::fs::write(&path, src).unwrap();
        let jit = run(bin, true, &path);
        let interp = run(bin, false, &path);
        if jit != interp {
            failures.push(format!("caso {i}:\n--- jit ---\n{jit}\n--- interp ---\n{interp}"));
        }
        let _ = std::fs::remove_file(&path);
    }
    assert!(failures.is_empty(), "JIT diverge do interpretador:\n{}", failures.join("\n\n"));
}
