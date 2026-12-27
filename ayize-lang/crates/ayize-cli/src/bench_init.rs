//! `ayize bench init`: cria uma suite que o `ayize bench compare` corre logo.
//!
//! PORQUÊ existe: uma comparação justa pede o mesmo algoritmo, o mesmo resultado e o arranque medido à
//! parte. Um exemplo que já cumpre isso é mais fácil de adaptar do que uma página de regras.

use crate::bench_compare::PROJECT_SUBDIR;
use std::path::Path;
use std::process::ExitCode;

const SUITE: &str = r#"# Suite de `ayize bench compare`. Caminhos relativos a este ficheiro.
#
# Cada programa usa o mesmo algoritmo em todas as linguagens e escreve o mesmo resultado: se as saídas
# forem diferentes, a medição é inválida. Apaga as linhas das linguagens que não queres.
#
#   interp = corrido com `ayize run`            aot  = compilado com `ayize build --native`
#   python = corrido com `python3 -I`           rust = compilado com `rustc -C opt-level=3`
#   numpy  = Python com numpy                   go   = directório com um `main.go`
#
# Se o programa mede uma biblioteca, junta `category = "library"`. Se uma referência não faz o mesmo tipo
# de trabalho, junta `asymmetric = ["rust"]` e uma `note` que diga porquê.

# O programa vazio de cada linguagem, para separar o arranque da execução.
[startup]
interp = "hello.az"
aot = "hello.az"
python = "hello.py"
rust = "hello.rs"
go = "go/hello"

[[workload]]
name = "primes"
interp = "primes.az"
aot = "primes.az"
python = "primes.py"
rust = "primes.rs"
go = "go/primes"
"#;

const FILES: [(&str, &str); 9] = [
    ("suite.toml", SUITE),
    ("hello.az", "fn main() {\n    print(\"hello\")\n}\n"),
    ("hello.py", "print(\"hello\")\n"),
    ("hello.rs", "fn main() {\n    println!(\"hello\");\n}\n"),
    ("go/hello/main.go", "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println(\"hello\")\n}\n"),
    (
        "primes.az",
        r#"// Quantos primos há abaixo de 100 000, por divisões sucessivas.
fn is_prime(n: int) -> bool {
    let mut d = 2
    while d * d <= n {
        if n % d == 0 {
            return false
        }
        d = d + 1
    }
    return true
}

fn main() {
    let mut count = 0
    for n in 2..100000 {
        if is_prime(n) {
            count = count + 1
        }
    }
    print(count)
}
"#,
    ),
    (
        "primes.py",
        r#"# Quantos primos há abaixo de 100 000, por divisões sucessivas.
def is_prime(n):
    d = 2
    while d * d <= n:
        if n % d == 0:
            return False
        d += 1
    return True


# Dentro de uma função: no topo do ficheiro as variáveis são globais, e o Python fica mais lento.
def main():
    count = 0
    for n in range(2, 100_000):
        if is_prime(n):
            count += 1
    print(count)


main()
"#,
    ),
    (
        "primes.rs",
        r#"// Quantos primos há abaixo de 100 000, por divisões sucessivas.
fn is_prime(n: i64) -> bool {
    let mut d = 2;
    while d * d <= n {
        if n % d == 0 {
            return false;
        }
        d += 1;
    }
    true
}

fn main() {
    println!("{}", (2..100_000).filter(|n| is_prime(*n)).count());
}
"#,
    ),
    (
        "go/primes/main.go",
        r#"package main

import "fmt"

// Quantos primos há abaixo de 100 000, por divisões sucessivas.
func isPrime(n int) bool {
	for d := 2; d*d <= n; d++ {
		if n%d == 0 {
			return false
		}
	}
	return true
}

func main() {
	count := 0
	for n := 2; n < 100000; n++ {
		if isPrime(n) {
			count++
		}
	}
	fmt.Println(count)
}
"#,
    ),
];

/// `ayize bench init [--dir D]`.
pub fn cmd_init(dir: Option<&str>) -> ExitCode {
    let dir = dir.unwrap_or(PROJECT_SUBDIR);
    match init(Path::new(dir)) {
        Ok(()) => {
            let arg = if dir == PROJECT_SUBDIR { String::new() } else { format!(" --dir {dir}") };
            println!("created {dir}/suite.toml and an example  (run: ayize bench compare{arg})");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: ayize bench init: {e}");
            ExitCode::FAILURE
        }
    }
}

fn init(dir: &Path) -> Result<(), String> {
    // Tudo o que pode recusar vem antes de escrever: ou cria os ficheiros todos, ou não toca em nada.
    if let Some((f, _)) = FILES.iter().find(|(f, _)| dir.join(f).exists()) {
        return Err(format!("{} already exists; nothing was changed", dir.join(f).display()));
    }
    for (f, text) in FILES {
        let p = dir.join(f);
        let parent = p.parent().unwrap_or(dir);
        std::fs::create_dir_all(parent).map_err(|e| format!("could not create {}: {e}", parent.display()))?;
        std::fs::write(&p, text).map_err(|e| format!("could not write {}: {e}", p.display()))?;
    }
    Ok(())
}
