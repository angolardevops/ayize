//! A toolchain `ayize` — CLI estilo cargo (Parte 12).
//!
//! Comandos reais: `run`, `check`, `fmt`, `test`, `new`, `add`, `repl`, `serve`,
//! `completions`. Assenta no `ayize-driver`.

mod fmt;

use ayize_driver::{analyse, run_file_display, run_tests};
use ayize_sema::Severity;
use clap::{Parser, Subcommand};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "ayize", version, about = "A toolchain da linguagem Ayize")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Cria um novo projecto Ayize. Com --lib, cria uma biblioteca (módulo importável).
    New {
        nome: String,
        /// Cria uma biblioteca (`src/<nome>.az` com `pub`-by-default) em vez de um binário.
        #[arg(long)]
        lib: bool,
    },
    /// Adiciona uma dependência ao projecto (`ayize add <nome> --path <dir>`).
    /// Regista-a em `Ayize.toml [dependencies]` e instala-a em `ayize_modules/`.
    Add {
        nome: String,
        /// Caminho local para o pacote (uma directoria com `Ayize.toml`).
        #[arg(long)]
        path: String,
    },
    /// Corre um ficheiro .az (chama main()). Sem ficheiro, usa o entrypoint do Ayize.toml.
    Run {
        ficheiro: Option<String>,
        /// Tenta o backend compilado (JIT LLVM) para o subset numérico; cai no
        /// interpretador se o programa estiver fora do subset. (Requer build `--features jit`.)
        #[arg(long)]
        jit: bool,
    },
    /// Analisa um ficheiro .az (resolução de nomes, retornos) sem o correr.
    Check { ficheiro: Option<String> },
    /// Formata um ficheiro .az (canónico). Com --check, só verifica.
    Fmt {
        ficheiro: Option<String>,
        #[arg(long)]
        check: bool,
    },
    /// Corre as funções `fn test_*()` de um ficheiro .az.
    Test { ficheiro: Option<String> },
    /// Serve a documentação oficial num browser (`ayize serve doc`).
    Serve {
        /// O que servir (atualmente: `doc`).
        what: String,
        /// Porta do servidor local (default 8099).
        #[arg(long, default_value_t = 8099)]
        port: u16,
    },
    /// Imprime um script de auto-completar para o shell (`bash`, `zsh` ou `fish`).
    Completions { shell: String },
    /// Abre um REPL interativo (read-eval-print) com estado persistente.
    Repl,
}

fn main() -> ExitCode {
    // Hardening (H1): silencia o printer de panic do Rust para que NENHUM detalhe
    // interno (`crates/...:linha`) vaze para o utilizador. Os erros do programa
    // Ayize chegam sempre por `RuntimeError` com código; um panic é um bug NOSSO
    // e é reportado de forma limpa (ver `cmd_run`).
    std::panic::set_hook(Box::new(|_| {}));
    match Cli::parse().cmd {
        Cmd::New { nome, lib } => cmd_new(&nome, lib),
        Cmd::Add { nome, path } => cmd_add(&nome, &path),
        Cmd::Run { ficheiro, jit } => with_entry(ficheiro, |p| cmd_run(p, jit)),
        Cmd::Check { ficheiro } => with_entry(ficheiro, cmd_check),
        Cmd::Fmt { ficheiro, check } => with_entry(ficheiro, |p| cmd_fmt(p, check)),
        Cmd::Test { ficheiro } => with_entry(ficheiro, cmd_test),
        Cmd::Serve { what, port } => cmd_serve(&what, port),
        Cmd::Completions { shell } => cmd_completions(&shell),
        Cmd::Repl => cmd_repl(),
    }
}

/// `ayize repl` — loop interativo read-eval-print. O estado (variáveis, funções,
/// imports) persiste entre linhas. Entrada multilinha: continua a ler enquanto
/// houver chavetas/parênteses por fechar.
fn cmd_repl() -> ExitCode {
    use std::io::{BufRead, Write};

    let g = ayize_interp::repl_env();
    let base = std::env::current_dir().ok();
    println!(
        "Ayize {} — REPL.  Escreve uma expressão ou statement.  :help · :quit",
        env!("CARGO_PKG_VERSION")
    );
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut buffer = String::new();
    loop {
        print!("{}", if buffer.is_empty() { "ayize> " } else { "  ...  " });
        let _ = std::io::stdout().flush();

        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => {
                println!();
                break; // EOF (Ctrl-D)
            }
            Ok(_) => {}
            Err(_) => break,
        }

        if buffer.is_empty() {
            match line.trim() {
                ":quit" | ":q" | ":exit" => break,
                ":help" => {
                    println!("  Escreve código Ayize. Exemplos:");
                    println!("    let x = 21        define uma variável (persiste)");
                    println!("    fn dobro(n) {{ return n * 2 }}   define uma função");
                    println!("    dobro(x)          avalia e imprime o resultado");
                    println!("    import math       importa um módulo da stdlib");
                    println!("  :help  esta ajuda   ·   :quit  sair   (ou Ctrl-D)");
                    continue;
                }
                "" => continue,
                _ => {}
            }
        }

        buffer.push_str(&line);
        if ayize_interp::needs_more(&buffer) {
            continue; // faltam chavetas/parênteses — lê mais
        }

        let input = std::mem::take(&mut buffer);
        match ayize_interp::repl_eval(&g, &input, base.as_deref()) {
            Ok(Some(v)) => println!("{}", ayize_interp::value::display(&v)),
            Ok(None) => {}
            Err(e) => eprintln!("{e}"),
        }
    }
    ExitCode::SUCCESS
}

/// Documentação oficial, embebida no binário (servida por `ayize serve doc`).
const DOC_HTML: &str = include_str!("../doc/index.html");

/// `ayize serve doc` — serve a documentação num servidor HTTP local mínimo (sem
/// dependências) e mantém-se a correr até Ctrl-C. O conteúdo está embebido no binário,
/// por isso funciona em qualquer instalação (não precisa do repositório).
fn cmd_serve(what: &str, port: u16) -> ExitCode {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    if what != "doc" {
        eprintln!("ayize serve: only `doc` is supported (try `ayize serve doc`)");
        return ExitCode::FAILURE;
    }
    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("ayize serve: cannot bind 127.0.0.1:{port}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        DOC_HTML.len(),
        DOC_HTML
    );
    println!("Ayize docs em  http://127.0.0.1:{port}/   (Ctrl-C para parar)");
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        // lê e descarta o pedido (servimos sempre a mesma página).
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let _ = stream.write_all(response.as_bytes());
    }
    ExitCode::SUCCESS
}

/// `ayize completions <shell>` — imprime um script de auto-completar (bash/zsh/fish)
/// no stdout, para ser carregado pelo shell. Sem dependências externas.
fn cmd_completions(shell: &str) -> ExitCode {
    let script = match shell {
        "bash" => COMPLETIONS_BASH,
        "zsh" => COMPLETIONS_ZSH,
        "fish" => COMPLETIONS_FISH,
        other => {
            eprintln!("ayize completions: unsupported shell '{other}' (try bash, zsh or fish)");
            return ExitCode::FAILURE;
        }
    };
    print!("{script}");
    ExitCode::SUCCESS
}

const COMPLETIONS_BASH: &str = r#"# ayize bash completion.  Ativar:  source <(ayize completions bash)
_ayize() {
    local cur="${COMP_WORDS[COMP_CWORD]}"
    local subs="new add run repl check fmt test serve completions help"
    if [ "$COMP_CWORD" -eq 1 ]; then
        COMPREPLY=( $(compgen -W "$subs --help --version" -- "$cur") )
        return 0
    fi
    case "${COMP_WORDS[1]}" in
        new)         COMPREPLY=( $(compgen -W "--lib" -- "$cur") ) ;;
        add)         COMPREPLY=( $(compgen -W "--path" -- "$cur") ) ;;
        run)         COMPREPLY=( $(compgen -W "--jit" -- "$cur") $(compgen -f -X '!*.az' -- "$cur") ) ;;
        fmt)         COMPREPLY=( $(compgen -W "--check" -- "$cur") $(compgen -f -X '!*.az' -- "$cur") ) ;;
        check|test)  COMPREPLY=( $(compgen -f -X '!*.az' -- "$cur") ) ;;
        serve)       COMPREPLY=( $(compgen -W "doc --port" -- "$cur") ) ;;
        completions) COMPREPLY=( $(compgen -W "bash zsh fish" -- "$cur") ) ;;
    esac
    return 0
}
complete -o default -F _ayize ayize
"#;

const COMPLETIONS_ZSH: &str = r#"#compdef ayize
# ayize zsh completion.  Ativar: guardar como _ayize num diretório do $fpath e recarregar.
local -a subs
subs=('new:criar projecto' 'add:adicionar dependência' 'run:correr .az' 'repl:REPL interativo' 'check:analisar' 'fmt:formatar' 'test:correr testes' 'serve:servir doc' 'completions:gerar auto-completar')
if (( CURRENT == 2 )); then
    _describe 'comando' subs
    return
fi
case ${words[2]} in
    new)         _arguments '--lib[criar biblioteca]' ;;
    add)         _arguments '--path[caminho local]:dir:_files -/' ;;
    run)         _arguments '--jit[backend JIT]' '*:ficheiro:_files -g "*.az"' ;;
    fmt)         _arguments '--check[so verifica]' '*:ficheiro:_files -g "*.az"' ;;
    check|test)  _arguments '*:ficheiro:_files -g "*.az"' ;;
    serve)       _arguments '1:alvo:(doc)' '--port[porta]:porta:' ;;
    completions) _arguments '1:shell:(bash zsh fish)' ;;
esac
"#;

const COMPLETIONS_FISH: &str = r#"# ayize fish completion.  Ativar:  ayize completions fish > ~/.config/fish/completions/ayize.fish
complete -c ayize -f
complete -c ayize -n __fish_use_subcommand -a new         -d 'criar projecto'
complete -c ayize -n __fish_use_subcommand -a add         -d 'adicionar dependência'
complete -c ayize -n __fish_use_subcommand -a run         -d 'correr .az'
complete -c ayize -n __fish_use_subcommand -a repl        -d 'REPL interativo'
complete -c ayize -n __fish_use_subcommand -a check       -d 'analisar'
complete -c ayize -n __fish_use_subcommand -a fmt         -d 'formatar'
complete -c ayize -n __fish_use_subcommand -a test        -d 'correr testes'
complete -c ayize -n __fish_use_subcommand -a serve       -d 'servir doc'
complete -c ayize -n __fish_use_subcommand -a completions -d 'gerar auto-completar'
complete -c ayize -n '__fish_seen_subcommand_from new' -l lib    -d 'criar biblioteca'
complete -c ayize -n '__fish_seen_subcommand_from add' -l path   -d 'caminho local'
complete -c ayize -n '__fish_seen_subcommand_from run' -l jit   -d 'backend JIT'
complete -c ayize -n '__fish_seen_subcommand_from fmt' -l check -d 'so verifica'
complete -c ayize -n '__fish_seen_subcommand_from serve' -a doc
complete -c ayize -n '__fish_seen_subcommand_from completions' -a 'bash zsh fish'
complete -c ayize -n '__fish_seen_subcommand_from run check test fmt' -a '(__fish_complete_suffix .az)'
"#;

fn cmd_test(path: &str) -> ExitCode {
    let results = match run_tests(path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error loading tests from '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    if results.is_empty() {
        println!("no tests found in {path} (name test functions `fn test_…()`)");
        return ExitCode::SUCCESS;
    }
    let mut passed = 0;
    let mut failed = 0;
    for (name, outcome) in &results {
        match outcome {
            Ok(()) => {
                passed += 1;
                println!("  ok   {name}");
            }
            Err(e) => {
                failed += 1;
                println!("  FAIL {name} — {e}");
            }
        }
    }
    println!("\n{} test(s): {passed} passed, {failed} failed", results.len());
    if failed > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Resolve o ficheiro-alvo e despacha. Sem `ficheiro` explícito, descobre o
/// entrypoint do projecto via `Ayize.toml` (como o `cargo` faz com o `Cargo.toml`).
fn with_entry(ficheiro: Option<String>, run: impl FnOnce(&str) -> ExitCode) -> ExitCode {
    match resolve_entry(ficheiro) {
        Ok(path) => run(&path),
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// Devolve o ficheiro explícito, ou o entrypoint do `Ayize.toml` na directoria
/// actual. O manifesto pode declarar `entry = "..."`; o default é `src/main.az`.
fn resolve_entry(explicit: Option<String>) -> Result<String, String> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    let manifest = std::path::Path::new("Ayize.toml");
    if !manifest.exists() {
        return Err(
            "no file given and no Ayize.toml in the current directory\n  \
             → pass a file (e.g. `ayize run main.az`) or run inside a project created with `ayize new`"
                .to_string(),
        );
    }
    let content = std::fs::read_to_string(manifest).map_err(|e| format!("could not read Ayize.toml: {e}"))?;
    let entry = manifest_entry(&content).unwrap_or_else(|| "src/main.az".to_string());
    if !std::path::Path::new(&entry).exists() {
        return Err(format!("entrypoint `{entry}` (from Ayize.toml) does not exist"));
    }
    Ok(entry)
}

/// Lê `entry = "caminho"` do manifesto (parse mínimo, sem dependência de TOML).
fn manifest_entry(content: &str) -> Option<String> {
    for line in content.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("entry") {
            if let Some(eq) = rest.trim_start().strip_prefix('=') {
                return Some(eq.trim().trim_matches('"').to_string());
            }
        }
    }
    None
}

/// O resultado de tentar o caminho compilado (JIT).
// Sem a feature `jit`, `Ran` nunca é construído (o JIT está desligado) — isso é
// esperado, não um defeito.
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
enum JitOutcome {
    /// O JIT compilou e executou; o `main` devolveu este valor (já formatado, ex.:
    /// `Int(55)` ou `Float(6)`), igual ao que o interpretador mostraria.
    Ran(String),
    /// Fora do caminho compilado — cair no interpretador (com a razão).
    Fallback(String),
}

#[cfg(feature = "jit")]
fn try_jit(src: &str) -> JitOutcome {
    use ayize_compiler::llvm::JitValue;
    match ayize_compiler::llvm::jit_main(src) {
        Some(JitValue::Int(n)) => JitOutcome::Ran(format!("Int({n})")),
        Some(JitValue::Float(x)) => JitOutcome::Ran(format!("Float({x})")),
        None => JitOutcome::Fallback("programa fora do subset compilável".to_string()),
    }
}

#[cfg(not(feature = "jit"))]
fn try_jit(_src: &str) -> JitOutcome {
    JitOutcome::Fallback("binário sem suporte JIT (rebuild com `--features jit`)".to_string())
}

fn cmd_run(path: &str, jit: bool) -> ExitCode {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    // Análise estática primeiro: recusa correr se houver ERROS (avisos não bloqueiam).
    match analyse(&src) {
        Ok(diags) => {
            let erros: Vec<_> = diags.iter().filter(|d| d.is_error()).collect();
            if !erros.is_empty() {
                eprintln!("{path}: will not run — {} error(s):", erros.len());
                for d in erros {
                    eprintln!("  [{}] {}", d.code, d.msg);
                }
                return ExitCode::FAILURE;
            }
        }
        Err(e) => {
            eprintln!("{e:?}");
            return ExitCode::FAILURE;
        }
    }
    // Caminho compilado (opt-in): tenta o JIT; cai no interpretador se fora do subset.
    if jit {
        match try_jit(&src) {
            JitOutcome::Ran(value) => {
                eprintln!("[compilado e executado via LLVM JIT]");
                println!("{value}");
                return ExitCode::SUCCESS;
            }
            JitOutcome::Fallback(reason) => {
                eprintln!("[jit: {reason} — a interpretar]");
            }
        }
    }
    // Corre na stack grande do driver (limite H2), a partir do FICHEIRO — assim os
    // `import` de outros `.az` resolvem relativamente à directoria do programa.
    match run_file_display(path) {
        Ok(out) => {
            // O valor de retorno de `main` é mostrado (útil para `return 8081`),
            // mas um `main` sem retorno dá `nil` — não poluímos a saída com isso.
            if out != "Nil" {
                println!("{out}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error running '{path}': {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_check(path: &str) -> ExitCode {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    match analyse(&src) {
        Ok(diags) if diags.is_empty() => {
            println!("✓ {path}: no problems");
            ExitCode::SUCCESS
        }
        Ok(diags) => {
            let mut erros = 0;
            for d in &diags {
                let tag = if d.severity == Severity::Error { erros += 1; "error" } else { "warning" };
                println!("[{}] {}: {}", d.code, tag, d.msg);
            }
            if erros > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
        }
        Err(e) => {
            eprintln!("{e:?}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_fmt(path: &str, check: bool) -> ExitCode {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    match fmt::format_program(&src) {
        Ok(formatado) if check => {
            if formatado == src {
                ExitCode::SUCCESS
            } else {
                eprintln!("{path}: not formatted (run `ayize fmt {path}`)");
                ExitCode::FAILURE
            }
        }
        Ok(formatado) => {
            if let Err(e) = std::fs::write(path, formatado) {
                eprintln!("error writing '{path}': {e}");
                return ExitCode::FAILURE;
            }
            println!("formatted: {path}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// `ayize new <nome> [--lib]` — cria a estrutura de um projecto/pacote:
///   <nome>/Ayize.toml      (manifesto: [package] + [dependencies])
///   <nome>/src/main.az     (binário)  ou  <nome>/src/<nome>.az (biblioteca)
///   <nome>/.gitignore      (ignora ayize_modules/)
/// Um binário tem `entry = "src/main.az"` e corre com `ayize run`. Uma biblioteca
/// tem `lib = "src/<nome>.az"` e importa-se noutro projecto via `ayize add`.
fn cmd_new(nome: &str, lib: bool) -> ExitCode {
    use std::fs;
    if std::path::Path::new(nome).exists() {
        eprintln!("could not create project '{nome}': path already exists");
        return ExitCode::FAILURE;
    }
    if fs::create_dir_all(format!("{nome}/src")).is_err() {
        eprintln!("could not create project '{nome}'");
        return ExitCode::FAILURE;
    }
    let kind = if lib {
        format!("lib = \"src/{nome}.az\"")
    } else {
        "entry = \"src/main.az\"".to_string()
    };
    let manifest = format!(
        "[package]\nname = \"{nome}\"\nversion = \"0.1.0\"\nedition = \"2026\"\n{kind}\n\n\
         # Dependências locais: adiciona com `ayize add <nome> --path <dir>`.\n[dependencies]\n"
    );
    let _ = fs::write(format!("{nome}/Ayize.toml"), manifest);
    let _ = fs::write(format!("{nome}/.gitignore"), "/ayize_modules/\n");
    if lib {
        // Biblioteca: as funções de topo ficam acessíveis por `<nome>.funcao(...)`.
        let lib_az = format!(
            "// Biblioteca `{nome}`. As funções de topo deste ficheiro são a API\n\
             // pública do módulo — importa-as noutro projecto com `import {nome}`.\n\n\
             fn saudar(quem: string) -> string {{\n    return \"olá, ${{quem}}, de {nome}!\"\n}}\n"
        );
        let _ = fs::write(format!("{nome}/src/{nome}.az"), lib_az);
        println!("library '{nome}' created  (entry: src/{nome}.az)");
    } else {
        let main_az = "fn main() {\n    print(\"Olá, Ayize!\")\n}\n";
        let _ = fs::write(format!("{nome}/src/main.az"), main_az);
        println!("project '{nome}' created  (run: cd {nome} && ayize run)");
    }
    ExitCode::SUCCESS
}

/// `ayize add <nome> --path <dir>` — instala um pacote local como dependência.
/// Faz três coisas: (1) valida que `<dir>` é um pacote (tem `Ayize.toml`);
/// (2) regista `<nome> = { path = "<dir>" }` em `Ayize.toml [dependencies]`; e
/// (3) materializa-o em `ayize_modules/<nome>` (symlink → `<dir>`), de onde o
/// interpretador resolve `import <nome>` (procura `src/<nome>.az`). Sem cópias:
/// o symlink aponta sempre para a fonte (não fica obsoleto).
fn cmd_add(nome: &str, path: &str) -> ExitCode {
    use std::fs;
    use std::path::Path;

    // Tem de estar dentro de um projecto (tal como `cargo add`).
    let manifest = Path::new("Ayize.toml");
    if !manifest.exists() {
        eprintln!("ayize add: no Ayize.toml here — run inside a project (`ayize new`)");
        return ExitCode::FAILURE;
    }
    // O caminho tem de apontar para um pacote (directoria com Ayize.toml).
    let dep_dir = Path::new(path);
    if !dep_dir.join("Ayize.toml").is_file() {
        eprintln!("ayize add: `{path}` is not a package (no Ayize.toml inside)");
        return ExitCode::FAILURE;
    }
    // Avisa (mas não bloqueia) se o entry esperado `src/<nome>.az` não existir.
    if !dep_dir.join("src").join(format!("{nome}.az")).is_file() {
        eprintln!(
            "ayize add: warning: `{path}/src/{nome}.az` not found — \
             a library package `{nome}` should expose `src/{nome}.az`"
        );
    }

    // (3) materializa em ayize_modules/<nome> via symlink (refaz se já existir).
    if fs::create_dir_all("ayize_modules").is_err() {
        eprintln!("ayize add: could not create ayize_modules/");
        return ExitCode::FAILURE;
    }
    let link = Path::new("ayize_modules").join(nome);
    let _ = fs::remove_file(&link);
    let _ = fs::remove_dir_all(&link);
    let target = match dep_dir.canonicalize() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("ayize add: cannot resolve `{path}`: {e}");
            return ExitCode::FAILURE;
        }
    };
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&target, &link);
    #[cfg(not(unix))]
    let linked = std::os::windows::fs::symlink_dir(&target, &link);
    if let Err(e) = linked {
        eprintln!("ayize add: could not link ayize_modules/{nome}: {e}");
        return ExitCode::FAILURE;
    }

    // (2) regista em [dependencies].
    let content = fs::read_to_string(manifest).unwrap_or_default();
    let updated = manifest_add_dep(&content, nome, path);
    if fs::write(manifest, updated).is_err() {
        eprintln!("ayize add: could not update Ayize.toml");
        return ExitCode::FAILURE;
    }
    println!("added '{nome}'  (path = \"{path}\")  →  import {nome}");
    ExitCode::SUCCESS
}

/// Insere/atualiza `<nome> = { path = "<dir>" }` na secção `[dependencies]` do
/// manifesto (escrita mínima, sem dependência de TOML). Se a secção não existir,
/// acrescenta-a no fim. Se a dependência já existir, substitui a linha.
fn manifest_add_dep(content: &str, nome: &str, path: &str) -> String {
    let dep_line = format!("{nome} = {{ path = \"{path}\" }}");
    let mut lines: Vec<String> = content.lines().map(String::from).collect();
    // já existe uma linha `nome = ...` dentro de [dependencies]?
    let mut in_deps = false;
    for l in lines.iter_mut() {
        let t = l.trim_start();
        if t.starts_with('[') {
            in_deps = t.starts_with("[dependencies]");
            continue;
        }
        if in_deps && (t.starts_with(&format!("{nome} ")) || t.starts_with(&format!("{nome}="))) {
            *l = dep_line.clone();
            return lines.join("\n") + "\n";
        }
    }
    // existe a secção mas sem esta dep? insere a seguir ao cabeçalho.
    if let Some(i) = lines.iter().position(|l| l.trim() == "[dependencies]") {
        lines.insert(i + 1, dep_line);
        return lines.join("\n") + "\n";
    }
    // não existe a secção: acrescenta-a no fim.
    let mut out = content.trim_end().to_string();
    out.push_str("\n\n[dependencies]\n");
    out.push_str(&dep_line);
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::{manifest_add_dep, manifest_entry};

    #[test]
    fn add_dep_cria_seccao_quando_ausente() {
        let m = "[package]\nname = \"app\"\nentry = \"src/main.az\"\n";
        let out = manifest_add_dep(m, "foo", "../foo");
        assert!(out.contains("[dependencies]"));
        assert!(out.contains("foo = { path = \"../foo\" }"));
    }

    #[test]
    fn add_dep_insere_na_seccao_existente() {
        let m = "[package]\nname = \"app\"\n\n[dependencies]\nbar = { path = \"../bar\" }\n";
        let out = manifest_add_dep(m, "foo", "../foo");
        assert!(out.contains("bar = { path = \"../bar\" }"));
        assert!(out.contains("foo = { path = \"../foo\" }"));
        // só uma secção [dependencies]
        assert_eq!(out.matches("[dependencies]").count(), 1);
    }

    #[test]
    fn add_dep_substitui_existente() {
        let m = "[package]\nname = \"app\"\n\n[dependencies]\nfoo = { path = \"../velho\" }\n";
        let out = manifest_add_dep(m, "foo", "../novo");
        assert!(out.contains("../novo"));
        assert!(!out.contains("../velho"));
        assert_eq!(out.matches("foo =").count(), 1);
    }

    #[test]
    fn entry_do_manifesto() {
        // default ausente → None (o chamador usa src/main.az)
        assert_eq!(manifest_entry("[package]\nname = \"x\"\n"), None);
        // chave entry explícita (com aspas e espaços)
        assert_eq!(
            manifest_entry("[package]\nname = \"x\"\nentry = \"app/start.az\"\n").as_deref(),
            Some("app/start.az")
        );
    }
}
