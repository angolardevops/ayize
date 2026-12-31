//! Driver da Ayize — assembla o pipeline completo e corre ficheiros `.az`.
//!
//! É o "runner" que o bootstrap (stage1) usa: lexer → parser → análise semântica
//! → interpretador. Junta todos os crates reais das Partes 4–8 numa só porta.
// Sem threads nem corrotinas (AEP-0034, Fase 3), o que só elas usam não tem quem o chame.
#![cfg_attr(target_family = "wasm", allow(dead_code))]

pub mod list_forms;

use ayize_parser::Parser;
use ayize_sema::{check_function, Diagnostic, Resolver};

pub use ayize_interp::Value;

#[derive(Debug)]
pub enum DriverError {
    Lex(String),
    Parse(String),
}

/// Stack da thread onde o pipeline corre: a mesma das tarefas e workers (ver
/// `EVAL_STACK`), para os limites de profundidade (`MAX_CALL_DEPTH`, parser JSON)
/// dispararem como erro limpo ANTES do overflow do SO (H2). O teste
/// `recursao_infinita_e_erro_limpo` guarda o invariante.
const BIG_STACK: usize = ayize_interp::eval::EVAL_STACK;

/// Corre `f` numa thread com stack grande e devolve o seu resultado. Um panic
/// interno é convertido em `Err` (sem abortar nem vazar internos — par do H1).
fn on_big_stack<T, E>(
    label: &str,
    f: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<T, E>
where
    T: Send + 'static,
    E: Send + 'static + From<String>,
{
    // Só há uma thread, e a stack dela fixa-se ao ligar o módulo (`build-runtime.sh`).
    #[cfg(target_family = "wasm")]
    {
        let _ = label;
        f()
    }
    #[cfg(not(target_family = "wasm"))]
    match std::thread::Builder::new()
        .stack_size(BIG_STACK)
        .spawn(f)
        .expect("spawn interpreter thread")
        .join()
    {
        Ok(r) => r,
        Err(_) => Err(E::from(format!(
            "[E0500] internal {label} error (this is a bug; please report)"
        ))),
    }
}

impl From<String> for DriverError {
    fn from(s: String) -> Self {
        DriverError::Parse(s)
    }
}

/// Faz a análise estática de um programa: resolução de nomes + retornos garantidos.
/// Devolve a lista de diagnósticos (vazia = programa limpo). Corre na stack grande.
pub fn analyse(src: &str) -> Result<Vec<Diagnostic>, DriverError> {
    let s = src.to_string();
    on_big_stack("analysis", move || analyse_inner(&s, None, false))
}

/// Como [`analyse`], para correr ou compilar o ficheiro `path`: analisa também os módulos `.az` que ele
/// importa, e verifica o que prometem (`@pure`). Um módulo com um erro de sintaxe é um erro do programa,
/// que não pode correr. Um que não existe é o E0426 do carregamento.
pub fn analyse_program(path: &std::path::Path, src: &str) -> Result<Vec<Diagnostic>, DriverError> {
    analyse_with_imports(path, src, false)
}

/// Como [`analyse_program`], mais os `import` de módulos que não existem (E0426) ou que fecham um ciclo
/// (E0427), procurados a partir de `path` como ao correr. As dependências do projecto têm de já estar resolvidas.
pub fn analyse_file(path: &str, src: &str) -> Result<Vec<Diagnostic>, DriverError> {
    analyse_with_imports(std::path::Path::new(path), src, true)
}

fn analyse_with_imports(path: &std::path::Path, src: &str, imports: bool) -> Result<Vec<Diagnostic>, DriverError> {
    let (p, s) = (path.to_path_buf(), src.to_string());
    on_big_stack("analysis", move || {
        let diags = analyse_inner(&s, Some(&p), imports)?;
        ayize_interp::check_imports(&s, &p).map_err(DriverError::Parse)?;
        Ok(diags)
    })
}

/// Os módulos do utilizador que `prog` importa, directa ou indirectamente, com ele à cabeça. Um que não se
/// consiga ler fica de fora: o erro é de quem o carrega.
fn with_modules(prog: ayize_parser::ast::Program, src: &str, path: Option<&std::path::Path>) -> Vec<ayize_typeck::Source> {
    let mut files: Vec<Option<std::path::PathBuf>> = vec![path.map(|p| p.canonicalize().unwrap_or(p.to_path_buf()))];
    let file = path.map(|p| p.display().to_string()).unwrap_or_default();
    let mut out = vec![ayize_typeck::Source { file, src: src.to_string(), prog, imports: Vec::new() }];
    let mut at = 0;
    while at < out.len() {
        let mut imports = Vec::new();
        for imp in &out[at].prog.imports.clone() {
            // O da `main` procura-se a partir do caminho que se escreveu, como ao correr.
            let from = if at == 0 { path } else { files[at].as_deref() };
            let Some(base) = from.map(|p| p.parent().unwrap_or(std::path::Path::new("."))) else { continue };
            let Some(found) = ayize_interp::user_module_file(&imp.module, base) else { continue };
            let known = files.iter().position(|f| f.as_ref() == Some(&found));
            let unit = known.or_else(|| {
                let src = ayize_interp::sources::read(&found).ok()?;
                let toks = ayize_lexer::tokenize(&src).ok()?;
                let prog = Parser::new(toks).with_src(&src).parse_script().ok()?;
                out.push(ayize_typeck::Source { file: ayize_interp::shown_path(&found), src, prog, imports: Vec::new() });
                files.push(Some(found));
                Some(out.len() - 1)
            });
            imports.push((imp.binding.clone(), imp.module.clone(), unit));
        }
        out[at].imports = imports;
        at += 1;
    }
    out
}

/// O que o ficheiro à cabeça de `sources` importa, para os nomes `lib.P` (AEP-0075).
fn imports_of(sources: &[ayize_typeck::Source]) -> ayize_sema::Imports<'_> {
    use ayize_sema::imports::Module;
    let main = &sources[0];
    let modules = main.prog.imports.iter().map(|imp| {
        let unit = main.imports.iter().find(|(b, ..)| *b == imp.binding).and_then(|(.., unit)| *unit);
        let module = match unit {
            Some(i) => Module::File(&sources[i].prog),
            None if ayize_interp::is_library_module(&imp.module) => Module::Library,
            None => Module::Unread,
        };
        (imp.binding.as_str(), imp.module.as_str(), module)
    });
    ayize_sema::Imports { modules: modules.collect() }
}

/// Os `import` da `main` (`sources[0]`) que não se conseguem carregar porque levam a um ciclo (E0427), com ela
/// dentro ou não. Cada `import` dá um erro, no máximo, e um ciclo a que chegam dois só conta no primeiro.
fn import_cycles(sources: &[ayize_typeck::Source]) -> Vec<Diagnostic> {
    /// Segue os `import` do último ficheiro de `path`: o nome e os ficheiros do primeiro ciclo.
    fn walk(sources: &[ayize_typeck::Source], path: &mut Vec<usize>, done: &mut [bool], found: &mut Option<String>) {
        let Some(&at) = path.last() else { return };
        for (_, name, unit) in &sources[at].imports {
            let Some(unit) = *unit else { continue };
            if let Some(i) = path.iter().position(|&u| u == unit) {
                let cycle: Vec<String> = path[i..].iter().map(|&u| sources[u].file.clone()).collect();
                found.get_or_insert_with(|| ayize_interp::circular_import_msg(name, &cycle));
            } else if !done[unit] {
                path.push(unit);
                walk(sources, path, done, found);
                path.pop();
            }
        }
        done[at] = true;
    }
    let mut done = vec![false; sources.len()];
    let mut diags = Vec::new();
    for imp in &sources[0].prog.imports {
        let Some((_, name, Some(unit))) = sources[0].imports.iter().find(|m| m.0 == imp.binding) else { continue };
        let mut found = None;
        if *unit == 0 {
            found = Some(ayize_interp::circular_import_msg(name, std::slice::from_ref(&sources[0].file)));
        } else if !done[*unit] {
            walk(sources, &mut vec![0, *unit], &mut done, &mut found);
        }
        diags.extend(found.map(|msg| Diagnostic::error_span("E0427", msg, &imp.span)));
    }
    diags
}

/// O que não cumpre `@pure` (E0623). Um erro num módulo aponta para o `import` que o traz.
fn purity(sources: &[ayize_typeck::Source]) -> Vec<Diagnostic> {
    // Por que `import` da `main` se chega a cada ficheiro.
    let mut via: Vec<Option<usize>> = vec![None; sources.len()];
    let mut next: Vec<(usize, usize)> = sources[0]
        .prog
        .imports
        .iter()
        .enumerate()
        .filter_map(|(i, imp)| Some((i, sources[0].imports.iter().find(|m| m.0 == imp.binding)?.2?)))
        .collect();
    while let Some((i, unit)) = next.pop() {
        if unit != 0 && via[unit].is_none() {
            via[unit] = Some(i);
            next.extend(sources[unit].imports.iter().filter_map(|m| Some((i, m.2?))));
        }
    }
    ayize_typeck::check_purity(sources)
        .into_iter()
        .map(|d| {
            let (span, msg) = match via[d.source] {
                None => (d.span, d.msg),
                Some(i) => {
                    let s = &sources[d.source];
                    let (l, c) = ayize_lexer::line_col(&s.src, d.span.start);
                    (sources[0].prog.imports[i].span.clone(), format!("{}:{l}:{c}: {}", s.file, d.msg))
                }
            };
            Diagnostic::error_span("E0623", msg, &span).with_hint(d.hint)
        })
        .collect()
}

/// Um erro que impede a análise, com a posição por formatar.
pub struct SyntaxError {
    pub span: ayize_lexer::Span,
    pub msg: String,
    /// Do léxico (um caractere que não é da linguagem), e não da gramática.
    pub lexical: bool,
}

type Parsed = (Vec<(ayize_lexer::Token, ayize_lexer::Span)>, ayize_parser::ast::Program);

fn parse(src: &str) -> Result<Parsed, SyntaxError> {
    let toks = ayize_lexer::tokenize(src)
        .map_err(|e| SyntaxError { msg: e.message(), span: e.span, lexical: true })?;
    let prog = Parser::new(toks.clone()).parse_script().map_err(|e| SyntaxError {
        msg: ayize_lexer::improve_parse_msg(&e.msg),
        // O parser dá `0..0` quando o ficheiro acaba antes do tempo: aponta-se o último token, e não a linha 1.
        span: if e.span.is_empty() { toks.last().map_or(0..0, |(_, s)| s.clone()) } else { e.span },
        lexical: false,
    })?;
    Ok((toks, prog))
}

/// O erro de sintaxe de `src`, para quem precisa da posição e não do texto que o [`analyse`] devolve.
pub fn syntax_error(src: &str) -> Option<SyntaxError> {
    let s = src.to_string();
    on_big_stack("analysis", move || Ok::<_, String>(parse(&s).err())).ok().flatten()
}

/// `path` é o ficheiro de `src`, para encontrar os módulos que importa. `imports`: um que não existe é E0426, e um
/// que fecha um ciclo é E0427.
fn analyse_inner(src: &str, path: Option<&std::path::Path>, imports: bool) -> Result<Vec<Diagnostic>, DriverError> {
    let (toks, prog) = parse(src).map_err(|e| {
        let ctx = ayize_lexer::fmt_source_context(src, e.span.start, e.span.end, "<source>");
        if e.lexical {
            DriverError::Lex(format!("{ctx}\nLexError: {}", e.msg))
        } else {
            DriverError::Parse(format!("{ctx}\nSyntaxError: {}", e.msg))
        }
    })?;

    let sources = with_modules(prog, src, path);
    let prog = &sources[0].prog;
    let imported = imports_of(&sources);

    let mut resolver = Resolver::new();
    resolver.resolve_program(prog);
    let mut diags = resolver.diags;
    if let Some(path) = path.filter(|_| imports) {
        let base = path.parent().unwrap_or(std::path::Path::new("."));
        for imp in &prog.imports {
            if let Some(msg) = ayize_interp::import_error(&imp.module, base) {
                diags.push(Diagnostic::error_span("E0426", msg, &imp.span));
            }
        }
    }
    // Imports não usados → ERRO E0432 (estilo Go). Heurística conservadora: um import
    // `binding` é considerado usado sse `binding.` aparecer em qualquer parte do código
    // (uso por membro, ex.: `math.sqrt(..)`). Só erra quando NUNCA aparece — seguro.
    for imp in &prog.imports {
        let binding = &imp.binding;
        let needle = format!("{binding}.");
        if !src.contains(&needle) {
            // O caret aponta ao statement `import ...` (span real vindo do parser).
            diags.push(Diagnostic::error_span(
                "E0432",
                format!("imported module `{binding}` is never used"),
                &imp.span,
            ));
        }
    }
    for f in &prog.functions {
        if let Some(d) = check_function(f) {
            diags.push(d);
        }
    }
    // Lints estilo `go vet` (W0002, W0004–W0012): avisos ADVISORY — não bloqueiam
    // `run`, surgem em `check`/`lint`. Computados sobre a AST (sem inferência de tipos).
    diags.extend(ayize_sema::run_lints(prog));
    // O bloco `train` (AEP-0053): chaves, literais e, com o modelo conhecido, os dados. E o W0030.
    diags.extend(ayize_sema::check_train(prog));
    // W0013 (alias de import redundante) precisa dos tokens, não dá só com a AST.
    diags.extend(ayize_sema::run_source_lints(src));
    // Conformâncias declaradas (`type T : Contract`): contrato existe + é satisfeito.
    diags.extend(ayize_sema::check_contracts(prog, &imported));
    diags.extend(ayize_sema::check_generics(prog, &imported));
    diags.extend(ayize_sema::check_signatures(prog));
    let names = ayize_sema::check_type_names(prog, &imported);
    // Um tipo que não se consegue saber passa aqui, e é o runtime que o confere.
    // O span do TypeDiag (statement onde o mismatch foi provado) segue intacto:
    // `error_span` degrada honestamente para "sem posição" se não houver span real.
    // Os `W…` do typeck são avisos: não bloqueiam o `run`.
    let (type_diags, strs) = ayize_typeck::check_program_with_receivers(prog);
    for td in type_diags {
        diags.push(match (&td.span, td.is_warning()) {
            (Some(sp), false) => Diagnostic::error_span(td.code, td.msg, sp),
            (Some(sp), true) => Diagnostic::warn_span(td.code, td.msg, sp),
            (None, false) => Diagnostic::error(td.code, td.msg),
            (None, true) => Diagnostic::warn(td.code, td.msg),
        });
    }
    // Um padrão que nunca casa: o verificador diz melhor porquê, quando conhece o tipo do valor.
    let said: Vec<_> = diags.iter().filter(|d| d.code == "E0515").map(|d| d.span_start).collect();
    diags.extend(names.into_iter().filter(|d| d.code != "E0515" || !said.contains(&d.span_start)));
    // W0028 (AEP-0041 F3): formas que devolvem uma lista de bytes e têm par em `bytes`.
    for f in list_forms::find(&toks, prog, &strs) {
        let mut d = Diagnostic::warn_span(
            "W0028",
            format!(
                "`{}` returns a list with one int per byte (about 50x the memory); use `{}`, which returns `bytes` (this becomes an error in a later edition)",
                f.from, f.to
            ),
            &f.span,
        );
        d.hint = Some(if f.edits.is_empty() {
            format!("write it as `{}`, with `.to_list()` where a list is needed (`ayize fix` leaves this one to you)", f.to)
        } else {
            "`ayize fix <file>` rewrites it".into()
        });
        diags.push(d);
    }
    if imports {
        diags.extend(import_cycles(&sources));
    }
    // Só com os nomes e os tipos certos: um valor de tipo desconhecido é outro erro, e a causa era a mesma.
    if !diags.iter().any(|d| d.is_error() && (d.code == "E0425" || d.code.starts_with("E05"))) {
        diags.extend(purity(&sources));
    }
    Ok(diags)
}

/// Os erros de assinatura (E0626) de uma entrada do REPL. Vazio quando ela não parseia: quem a avalia
/// mostra esse erro.
pub fn signature_errors(src: &str) -> Vec<Diagnostic> {
    let Ok(toks) = ayize_lexer::tokenize(src) else { return Vec::new() };
    Parser::new(toks).parse_script().map(|p| ayize_sema::check_signatures(&p)).unwrap_or_default()
}

/// Para cada `type`, lista os contratos que satisfaz **estruturalmente** (mesmo sem
/// os declarar) — introspeção estilo Go ("que interfaces este tipo satisfaz?").
pub fn conformances(src: &str) -> Result<Vec<(String, Vec<String>)>, DriverError> {
    let toks = ayize_lexer::tokenize(src).map_err(|e| DriverError::Lex(format!("{e:?}")))?;
    let prog = Parser::new(toks)
        .parse_script()
        .map_err(|e| DriverError::Parse(format!("{e:?}")))?;
    // A satisfação usa a união type+impl (o que o runtime despacha) e cobre também
    // os `struct` — antes, os structs eram invisíveis a esta listagem.
    let names = prog
        .types
        .iter()
        .map(|t| t.name.clone())
        .chain(prog.structs.iter().map(|s| s.name.clone()));
    Ok(names
        .map(|name| {
            let sat: Vec<String> = prog
                .contracts
                .iter()
                .filter(|c| ayize_sema::type_satisfies(&prog, &name, c))
                .map(|c| c.name.clone())
                .collect();
            (name, sat)
        })
        .collect())
}

/// Uma entrada no *outline* de um programa: assinatura + doc-comment.
#[derive(Debug, Clone, PartialEq)]
pub struct DocEntry {
    pub name: String,
    pub params: Vec<String>,
    pub doc: Option<String>,
}

/// Extrai o *outline* documentado de um programa — nome, parâmetros e `///` de cada
/// função. É a base de introspeção para o LSP (hover), o `ayize doc`, e para agentes
/// LLM que leem/escrevem código Ayize (o diferencial "linguagem de IA").
pub fn docs(src: &str) -> Result<Vec<DocEntry>, DriverError> {
    let toks = ayize_lexer::tokenize(src).map_err(|e| DriverError::Lex(format!("{e:?}")))?;
    let prog = Parser::new(toks)
        .parse_script()
        .map_err(|e| DriverError::Parse(format!("{e:?}")))?;
    Ok(prog
        .functions
        .into_iter()
        .map(|f| DocEntry {
            name: f.name,
            params: f.params.into_iter().map(|p| p.name.to_string()).collect(),
            doc: f.doc,
        })
        .collect())
}

/// Corre um programa Ayize (string), chamando `main()`. Erro legível (sem pânico).
/// Nota: na stack PADRÃO — para programas pequenos (testes/biblioteca). O caminho
/// do utilizador (CLI) usa `run_str_display`, com a stack grande + limite H2.
pub fn run_str(src: &str) -> Result<Value, String> {
    ayize_interp::try_run(src)
}

/// Corre um ficheiro `.az` do disco. Erro legível em caso de I/O, lexing ou parsing.
pub fn run_file(path: &str) -> Result<Value, String> {
    let src = std::fs::read_to_string(path).map_err(|e| format!("could not read '{path}': {e}"))?;
    ayize_interp::try_run(&src)
}

/// Corre um programa na **stack grande** e devolve o resultado já formatado (o
/// `Value` contém `Rc`, que não é `Send`, por isso formata-se dentro da thread).
/// É o caminho do utilizador: recursão infinita → `[E0522]`, nunca *stack overflow*.
pub fn run_str_display(src: &str) -> Result<String, String> {
    let s = src.to_string();
    on_big_stack("interpreter", move || {
        ayize_interp::try_run(&s).map(|v| format!("{v:?}"))
    })
}

/// Como `run_str_display`, mas a partir de um **ficheiro** — resolve `import`s de
/// outros `.az` relativos à directoria do ficheiro (programas multi-ficheiro).
pub fn run_file_display(path: &str) -> Result<String, String> {
    let p = std::path::PathBuf::from(path);
    on_big_stack("interpreter", move || {
        ayize_interp::try_run_file(&p).map(|v| format!("{v:?}"))
    })
}

/// Como `run_file_display`, mas com o erro ESTRUTURADO (`RunError`) — o CLI usa-o
/// para desenhar o caret a partir do span REAL. `RunError` é `Send`, por isso
/// atravessa a fronteira do `on_big_stack` sem achatar para `String`.
pub fn run_file_diag(path: &str) -> Result<String, ayize_interp::RunError> {
    let p = std::path::PathBuf::from(path);
    on_big_stack("interpreter", move || {
        let v = ayize_interp::try_run_file_diag(&p)?;
        match v {
            // Um valor de erro no TOPO — `main` termina com `Err(...)`, seja por
            // `return Err(e)` ou por um `?` propagado até `main` — é uma FALHA do
            // programa. Sair com sucesso (exit 0) violaria a invariante #1 (erros
            // nunca silenciosos): um shell veria `$?=0` num parse falhado. Vira um
            // `RunError` → stderr + exit≠0, como qualquer erro de runtime.
            ayize_interp::Value::Result(false, inner) => Err(ayize_interp::RunError {
                code: "E0524".to_string(),
                msg: format!("the program exited with an error: {}",
                    ayize_interp::value::display(&inner)),
                span: (0, 0),
                trace: Vec::new(),
            }),
            // Caso normal: renderiza com `value::display` (a MESMA função do REPL e do
            // JIT), não com `{:?}` (Debug), que vazava o enum interno (`Int(42)`,
            // `List([Int(1)])`) ao utilizador.
            other => Ok(ayize_interp::value::display(&other)),
        }
    })
}

/// Corre todos os testes de um ficheiro (na stack grande). Devolve `TestOutcome`
/// (compat retroactiva) — usa `run_tests_v2` para o output rico.
pub fn run_tests(path: &str) -> Result<Vec<ayize_interp::TestOutcome>, String> {
    let p = std::path::PathBuf::from(path);
    on_big_stack("test-runner", move || ayize_interp::try_run_tests(&p))
}

/// Versão rica: inclui timing, kind (unit/fuzz/e2e), path hierárquico.
pub fn run_tests_v2(path: &str) -> Result<ayize_interp::TestRun, String> {
    let p = std::path::PathBuf::from(path);
    on_big_stack("test-runner", move || ayize_interp::try_run_tests_v2(&p))
}

/// O que há para testar num ficheiro, sem o correr (ver [`ayize_interp::scan_tests`]).
pub fn scan_tests(path: &str) -> Result<(ayize_interp::TestRun, bool), String> {
    let p = std::path::PathBuf::from(path);
    on_big_stack("test-scan", move || ayize_interp::scan_tests(&p))
}

/// Corre os testes de um ficheiro num processo que é só dele, a escrever cada passo na sessão.
pub fn run_tests_reporting(path: &str, session: std::sync::Arc<ayize_interp::TestSession>) -> Result<(), String> {
    let p = std::path::PathBuf::from(path);
    on_big_stack("test-runner", move || {
        ayize_interp::run_tests_reporting(&p, session);
        Ok(())
    })
}

/// Uma ronda dos benchmarks de um ficheiro, neste processo e na stack grande (`ayize bench`).
pub fn run_bench_round(
    path: &str,
    plan: ayize_interp::bench::Plan,
) -> Result<ayize_interp::bench::Round, String> {
    let p = std::path::PathBuf::from(path);
    on_big_stack("bench-runner", move || ayize_interp::bench::run_round(&p, &plan))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// LE-006 (B6): um pânico interno no pipeline vira `Err` com `[E0500]` (o CLI imprime-o e
    /// sai com 1), sem abortar o processo nem vazar `crates/...:linha`.
    #[test]
    fn panico_interno_vira_e0500() {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {})); // como o `main` do CLI
        let r: Result<(), String> = on_big_stack("interpreter", || panic!("bug simulado"));
        std::panic::set_hook(prev);
        let e = r.expect_err("um pânico tem de virar Err");
        assert!(e.starts_with("[E0500] internal interpreter error"), "veio: {e}");
        assert!(!e.contains("bug simulado"), "vazou o detalhe interno: {e}");
    }

    #[test]
    fn assert_e_ayize_test() {
        // assert: ok se true, erro E0550 se false.
        assert_eq!(
            run_str("fn main() { assert(1 == 1)  return 7 }").unwrap(),
            Value::Int(7)
        );
        assert!(run_str_display("fn main() { assert(1 == 2, \"nope\") }")
            .unwrap_err()
            .contains("E0550"));

        // `ayize test`: corre as fn test_* e reporta pass/fail.
        let dir = std::env::temp_dir().join("ayize_test_runner_test");
        let _ = std::fs::create_dir_all(&dir);
        let prog = "fn d(x) { return x * 2 }\n\
                    fn test_passa() { assert(d(21) == 42) }\n\
                    fn test_falha() { assert(d(1) == 99, \"errado\") }\n\
                    fn nao_e_teste() { return 0 }\n";
        let p = dir.join("t.az");
        std::fs::write(&p, prog).unwrap();
        let results = run_tests(p.to_str().unwrap()).unwrap();
        assert_eq!(results.len(), 2); // só as test_*
        let map: std::collections::HashMap<_, _> = results.into_iter().collect();
        assert!(map["test_passa"].is_ok());
        assert!(map["test_falha"].as_ref().unwrap_err().contains("E0550"));
    }

    #[test]
    fn programa_multi_ficheiro() {
        // `main.az` importa `utils.az` (ficheiro do utilizador) e chama as suas
        // funções por `utils.fn(...)`. Usa uma directoria temporária única.
        let dir = std::env::temp_dir().join("ayize_multifile_test");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("utils.az"), "fn dobro(x) { return x * 2 }\n").unwrap();
        std::fs::write(
            dir.join("main.az"),
            "import utils\nfn main() { return utils.dobro(21) }\n",
        )
        .unwrap();
        let out = run_file_display(dir.join("main.az").to_str().unwrap()).unwrap();
        assert_eq!(out, "Int(42)");
        // import de um ficheiro inexistente → erro claro E0426.
        std::fs::write(
            dir.join("bad.az"),
            "import naoexiste\nfn main() -> int { return 0 }\n",
        )
        .unwrap();
        let err = run_file_display(dir.join("bad.az").to_str().unwrap()).unwrap_err();
        assert!(err.contains("E0426"), "veio: {err}");
    }

    #[test]
    fn modulos_removidos_dizem_a_alternativa() {
        let dir = std::env::temp_dir().join(format!("ayize_removidos_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let main = dir.join("main.az");
        for m in ["serve", "deploy"] {
            std::fs::write(&main, format!("import {m}\nfn main() {{ return 0 }}\n")).unwrap();
            let err = run_file_display(main.to_str().unwrap()).unwrap_err();
            assert!(err.contains("E0426") && err.contains("was removed") && err.contains("http.serve"), "veio: {err}");
        }
        // um `serve.az` do utilizador é um módulo como outro qualquer.
        std::fs::write(dir.join("serve.az"), "fn porta() { return 42 }\n").unwrap();
        std::fs::write(&main, "import serve\nfn main() { return serve.porta() }\n").unwrap();
        assert_eq!(run_file_display(main.to_str().unwrap()).unwrap(), "Int(42)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_path_renders_com_display_nao_debug() {
        // O caminho do CLI (`run_file_diag`) rende o retorno de `main` com
        // `value::display`, não com `{:?}` (Debug do enum): uma lista imprime
        // `[1, 2, 3]`, não `List([Int(1), Int(2), Int(3)])`. (Ronda 5, fix Guido.)
        let dir = std::env::temp_dir().join("ayize_display_test");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("m.az");
        std::fs::write(&p, "fn main() { return [1, 2, 3] }\n").unwrap();
        assert_eq!(run_file_diag(p.to_str().unwrap()).unwrap(), "[1, 2, 3]");
    }

    #[test]
    fn top_level_err_e_falha_do_programa() {
        // Um valor de erro no topo — `main` termina com `Err(...)`, por `return Err`
        // ou por um `?` propagado — NÃO pode sair com sucesso (invariante #1). O
        // `run_file_diag` devolve um RunError E0524 (→ stderr + exit≠0 no CLI).
        let dir = std::env::temp_dir().join("ayize_toplevel_err_test");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("m.az");
        std::fs::write(&p, "fn main() { return Err(\"boom\") }\n").unwrap();
        let e = run_file_diag(p.to_str().unwrap()).unwrap_err();
        assert_eq!(e.code, "E0524", "veio: {e:?}");
        assert!(e.msg.contains("boom"), "a mensagem devia trazer o erro: {}", e.msg);
        // Um `Ok(...)` no topo é sucesso legítimo — NÃO deve virar erro.
        std::fs::write(&p, "fn main() { return Ok(7) }\n").unwrap();
        assert_eq!(run_file_diag(p.to_str().unwrap()).unwrap(), "Ok(7)");
    }

    #[test]
    fn corre_fib_de_string() {
        let src = "fn fib(n) { if n < 2 { return n } return fib(n - 1) + fib(n - 2) } fn main() { return fib(10) }";
        assert_eq!(run_str(src).unwrap(), Value::Int(55));
    }

    #[test]
    fn listas_literal_indexacao_e_for() {
        // Literal de lista `[..]`, tipo `[Int]`, indexação e `for ... in`.
        let src =
            "fn soma(xs: [Int]) -> Int { let mut t = 0  for x in xs { t = t + x }  return t } \
                   fn main() { let ns = [10, 20, 30]  return soma(ns) + ns[0] }";
        assert_eq!(run_str(src).unwrap(), Value::Int(70)); // 60 + 10
    }

    #[test]
    fn import_log_chama_a_stdlib() {
        // A ponte stdlib→.az: `import log` + `log.info(msg, [(k,v)])` corre a
        // implementação real (escreve no stderr) e devolve nil; o programa segue.
        let src = "import log\nfn main() { log.info(\"req\", [(\"status\", \"200\")])  return 7 }";
        assert_eq!(run_str(src).unwrap(), Value::Int(7));
    }

    #[test]
    fn nn_adam_treina_classificador() {
        // Classificador 2-classes (cross-entropy + Adam) em .az: a loss desce
        // abaixo do baseline uniforme (ln 2 ≈ 0.69) → o modelo aprendeu.
        let src = "import nn\nimport linalg\n\
            fn main() {\n\
              let x = linalg.matrix(4, 2, [0.0,0.0, 0.1,0.2, 1.0,1.0, 0.9,0.8])?\n\
              let xv = nn.param(x)\n\
              let w = nn.param(linalg.matrix(2, 2, [0.0,0.0,0.0,0.0])?)\n\
              let opt = nn.adam([w], 0.1)\n\
              let alvos = [0, 0, 1, 1]\n\
              let mut i = 0\n\
              while i < 200 { opt.zero_grad()  let l = nn.cross_entropy(nn.matmul(xv, w), alvos)  nn.backward(l)  opt.step()  i = i + 1 }\n\
              let fin = nn.cross_entropy(nn.matmul(xv, w), alvos).value().to_list()[0]\n\
              return fin < 0.5\n\
            }";
        assert_eq!(run_str(src).unwrap(), Value::Bool(true));
    }

    #[test]
    fn import_nn_treina_de_dentro_do_az() {
        // A linguagem TREINA: regressão linear (y=2x+1) via autograd + SGD em .az.
        // A loss final deve ser ~0 (convergiu).
        let src = "import nn\nimport linalg\n\
            fn main() {\n\
              let x = linalg.matrix(4, 2, [0.0,1.0, 1.0,1.0, 2.0,1.0, 3.0,1.0])?\n\
              let y = linalg.matrix(4, 1, [1.0, 3.0, 5.0, 7.0])?\n\
              let xv = nn.param(x)\n\
              let w = nn.param(linalg.matrix(2, 1, [0.0, 0.0])?)\n\
              let opt = nn.sgd([w], 0.05)\n\
              let mut i = 0\n\
              while i < 300 { opt.zero_grad()  let p = nn.matmul(xv, w)  let l = nn.mse(p, y)  nn.backward(l)  opt.step()  i = i + 1 }\n\
              let fin = nn.mse(nn.matmul(xv, w), y)\n\
              return fin.value().to_list()[0]\n\
            }";
        match run_str(src).unwrap() {
            Value::Float(loss) => assert!(loss < 0.001, "não convergiu: loss={loss}"),
            other => panic!("esperava loss float, veio {other:?}"),
        }
    }

    #[test]
    fn http_dispatch_chama_handler_az() {
        use std::rc::Rc;
        // callback nativo → interpretador: http.dispatch corre a closure .az.
        let src = "import http\n\
            fn h(req) { let p = req[\"path\"]  if p == \"/ping\" { return {\"status\": 200, \"body\": \"pong\"} }  return {\"status\": 404, \"body\": \"x\"} }\n\
            fn main() { let r = http.dispatch(h, {\"method\": \"GET\", \"path\": \"/ping\", \"body\": \"\"})  return r[\"body\"] }";
        assert_eq!(
            run_str(src).unwrap(),
            Value::Str(Rc::new("pong".to_string()))
        );
    }

    #[test]
    fn http_serve_round_trip_real() {
        use std::io::{Read, Write};
        use std::net::TcpStream;
        use std::time::Duration;
        let addr = "127.0.0.1:38771";
        let src = format!(
            "import http\nfn h(req) {{ return {{\"status\": 200, \"body\": \"ok-az\"}} }}\nfn main() {{ http.serve(\"{addr}\", h) }}"
        );
        // servidor bloqueante numa thread dedicada (single-thread no .az).
        std::thread::spawn(move || {
            let _ = run_str_display(&src);
        });
        // tenta ligar até o bind estar pronto (robusto, sem sleep fixo).
        let mut stream = None;
        for _ in 0..100 {
            if let Ok(s) = TcpStream::connect(addr) {
                stream = Some(s);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut s = stream.expect("servidor não arrancou");
        s.write_all(b"GET /x HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.contains("200"), "sem 200: {resp}");
        assert!(resp.contains("ok-az"), "sem corpo do handler: {resp}");
    }

    #[test]
    fn import_http_seguro_por_omissao() {
        // Anti-SSRF: pedido a alvo interno é recusado (Err). Determinístico, sem rede.
        let ssrf = "import http\nfn main() { return is_err(http.get(\"http://127.0.0.1:9/x\")) }";
        assert_eq!(run_str(ssrf).unwrap(), Value::Bool(true));
        // um alvo interno via https também é recusado pelo guard (antes do TLS).
        let ssrf_tls =
            "import http\nfn main() { return is_err(http.get(\"https://127.0.0.1:9/x\")) }";
        assert_eq!(run_str(ssrf_tls).unwrap(), Value::Bool(true));
        // esquema inválido → Err.
        let bad = "import http\nfn main() { return is_err(http.get(\"ftp://x/\")) }";
        assert_eq!(run_str(bad).unwrap(), Value::Bool(true));
    }

    #[test]
    fn shape_check_exigivel_em_assinaturas() {
        // O diferencial LLM: com shapes ANOTADAS, um matmul incompatível falha em
        // COMPILE TIME (analyse), não só em runtime.
        let bad = "fn f(a: tensor<f32>[2, 3], b: tensor<f32>[4, 5]) -> tensor<f32>[2, 5] { return a @ b }\nfn main() -> int { return 0 }";
        let diags = analyse(bad).unwrap();
        assert!(
            diags.iter().any(|d| d.code == "E0513"),
            "esperava E0513, veio: {diags:?}"
        );
        // shapes compatíveis → sem erros
        let good = "fn f(a: tensor<f32>[2, 3], b: tensor<f32>[3, 5]) -> tensor<f32>[2, 5] { return a @ b }\nfn main() -> int { return 0 }";
        assert!(
            analyse(good).unwrap().iter().all(|d| !d.is_error()),
            "não devia ter erros"
        );
    }

    #[test]
    fn nn_loss_nao_finita_falha_limpo() {
        // Guarda de correção: lr absurdo → divergência → loss NaN/Inf → backward
        // FALHA com E0549 (não propaga gradientes corrompidos em silêncio).
        let src = "import nn\nimport linalg\n\
            fn main() {\n\
              let x = linalg.matrix(4, 2, [0.0,1.0, 1.0,1.0, 2.0,1.0, 3.0,1.0])?\n\
              let y = linalg.matrix(4, 1, [1.0, 3.0, 5.0, 7.0])?\n\
              let xv = nn.param(x)\n\
              let w = nn.param(linalg.matrix(2, 1, [0.0, 0.0])?)\n\
              let opt = nn.sgd([w], 1000.0)\n\
              let mut i = 0\n\
              while i < 50 { opt.zero_grad()  let l = nn.mse(nn.matmul(xv, w), y)  nn.backward(l)  opt.step()  i = i + 1 }\n\
              return 0\n\
            }";
        let err = run_str_display(src).unwrap_err();
        assert!(err.contains("E0549"), "esperava guarda de NaN, veio: {err}");
    }

    #[test]
    fn import_gpt_treina_e_gera_em_az() {
        // O clímax: um nanoGPT (modelo minúsculo, poucos passos) treina e GERA de
        // dentro do .az. Verifica o circuito do bridge (train→{first,last}, generate).
        let src = "import gpt\n\
            fn main() {\n\
              let m = gpt.new(3, 8, 6, 16, 2, 1)\n\
              let r = train m { data: [0, 1, 2, 0, 1, 2], steps: 30, lr: 0.02 }\n\
              let out = m.generate([0, 1], 4, 0.0, 0)\n\
              return out.len()\n\
            }";
        // generate devolve prompt(2) + n_new(4) = 6 ids.
        assert_eq!(run_str(src).unwrap(), Value::Int(6));
    }

    #[test]
    fn import_tokenizer_texto_ids() {
        use std::rc::Rc;
        // char: encode → decode é lossless (a ponte texto↔modelo).
        let rt = "import tokenizer\nfn main() { let t = tokenizer.char(\"ayize treina llms\")  return t.decode(t.encode(\"llms\")) }";
        assert_eq!(
            run_str(rt).unwrap(),
            Value::Str(Rc::new("llms".to_string()))
        );
        // vocab = nº de caracteres únicos
        let vs = "import tokenizer\nfn main() { return tokenizer.char(\"abca\").vocab_size() }";
        assert_eq!(run_str(vs).unwrap(), Value::Int(3));
        // BPE também faz round-trip
        let bpe = "import tokenizer\nfn main() { let t = tokenizer.bpe(\"ababab\", 300)  return t.decode(t.encode(\"abab\")) }";
        assert_eq!(
            run_str(bpe).unwrap(),
            Value::Str(Rc::new("abab".to_string()))
        );
    }

    #[test]
    fn linalg_matmul_paralelo_igual_ao_sequencial() {
        // Paralelismo do runtime (std::thread) exposto ao .az: o matmul paralelo dá
        // EXACTAMENTE o mesmo resultado que o sequencial (correção > velocidade).
        // (Usa a igualdade estrutural de listas via `==`.)
        let src = "import linalg\n\
            fn main() {\n\
              let a = linalg.matrix(4, 3, [1.0,2.0,3.0, 4.0,5.0,6.0, 7.0,8.0,9.0, 1.0,0.0,1.0])?\n\
              let b = linalg.matrix(3, 2, [1.0,0.0, 0.0,1.0, 1.0,1.0])?\n\
              return a.matmul(b).to_list() == a.matmul_parallel(b, 4).to_list()\n\
            }";
        assert_eq!(run_str(src).unwrap(), Value::Bool(true));
    }

    #[test]
    fn igualdade_estrutural_de_listas() {
        assert_eq!(
            run_str("fn main() { return [1, 2, 3] == [1, 2, 3] }").unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            run_str("fn main() { return [1, 2] != [1, 2, 3] }").unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            run_str("fn main() { return (1, 2) == (1, 2) }").unwrap(),
            Value::Bool(true)
        );
    }

    #[test]
    fn import_linalg_tensores() {
        // matmul via operador @ → forma [2,2]; .shape() devolve [2,2]
        let sh = "import linalg\nfn main() { let a = linalg.matrix(2, 3, [1.0,2.0,3.0,4.0,5.0,6.0])?  let w = linalg.matrix(3, 2, [1.0,0.0,0.0,1.0,1.0,1.0])?  return (a @ w).shape() }";
        let v = run_str(sh).unwrap();
        // shape é uma lista [2, 2]
        assert_eq!(format!("{v:?}"), "List([Int(2), Int(2)])");
        // mismatch de forma → erro limpo E0510 (rede de segurança em runtime)
        let bad = "import linalg\nfn main() { let a = linalg.matrix(2, 3, [1.0,2.0,3.0,4.0,5.0,6.0])?  let b = linalg.matrix(2, 2, [1.0,2.0,3.0,4.0])?  let z = a @ b  return 0 }";
        assert!(run_str_display(bad).unwrap_err().contains("E0510"));
        // argmax sobre softmax de logits [2,1,0.1] → classe 0
        let am =
            "import linalg\nfn main() { return linalg.vector([2.0, 1.0, 0.1]).softmax().argmax() }";
        assert_eq!(run_str(am).unwrap(), Value::Int(0));
    }

    #[test]
    fn import_os_env_e_exec() {
        use std::rc::Rc;
        // set_env → env (round-trip de ambiente)
        let e = "import os\nfn main() { os.set_env(\"AZ_TEST_VAR\", \"42\")  if let v = os.env(\"AZ_TEST_VAR\") { return v }  return \"?\" }";
        assert_eq!(run_str(e).unwrap(), Value::Str(Rc::new("42".to_string())));
        // exec → mapa {ok, stdout, ...}
        let x = "import os\nfn main() { let r = os.exec(\"echo\", [\"hi\"])?  return r[\"ok\"] }";
        assert_eq!(run_str(x).unwrap(), Value::Bool(true));
    }

    #[test]
    fn import_fs_io_round_trip() {
        use std::rc::Rc;
        // write → read_to_string (round-trip de I/O real, sob /tmp)
        let rt = "import io\nfn main() { io.write(\"/tmp/ayize_test_rt.txt\", \"oi\")?  return io.read_to_string(\"/tmp/ayize_test_rt.txt\")? }";
        assert_eq!(run_str(rt).unwrap(), Value::Str(Rc::new("oi".to_string())));
        // fs.exists + remove_file
        let ex = "import io\nimport fs\nfn main() { io.write(\"/tmp/ayize_test_ex.txt\", \"x\")?  let a = fs.exists(\"/tmp/ayize_test_ex.txt\")  fs.remove_file(\"/tmp/ayize_test_ex.txt\")?  let b = fs.exists(\"/tmp/ayize_test_ex.txt\")  if a { if !b { return 1 } }  return 0 }";
        assert_eq!(run_str(ex).unwrap(), Value::Int(1));
        // read_lines conta as linhas
        let rl = "import io\nfn main() { io.write(\"/tmp/ayize_test_rl.txt\", \"a\\nb\\nc\")?  return io.read_lines(\"/tmp/ayize_test_rl.txt\")?.len() }";
        assert_eq!(run_str(rl).unwrap(), Value::Int(3));
    }

    #[test]
    fn import_json_parse_e_round_trip() {
        use std::rc::Rc;
        // objeto → mapa; acesso por chave
        let o = "import json\nfn main() { let v = json.parse(\"{\\\"a\\\": 1, \\\"b\\\": 2}\")?  return v[\"b\"] }";
        assert_eq!(run_str(o).unwrap(), Value::Int(2));
        // array aninhado → lista; indexação
        let a = "import json\nfn main() { let v = json.parse(\"{\\\"t\\\": [10, 20]}\")?  return v[\"t\"][1] }";
        assert_eq!(run_str(a).unwrap(), Value::Int(20));
        // round-trip compacto
        let rt = "import json\nfn main() { return json.to_string(json.parse(\"[1,2,3]\")?) }";
        assert_eq!(
            run_str(rt).unwrap(),
            Value::Str(Rc::new("[1,2,3]".to_string()))
        );
    }

    #[test]
    fn import_csv_registos_como_mapas() {
        use std::rc::Rc;
        // parse_with_header → lista de mapas; acesso por nome de coluna
        let h = "import csv\nfn main() { let rs = csv.parse_with_header(\"a,b\\n1,2\\n\")?  return rs[0][\"b\"] }";
        assert_eq!(run_str(h).unwrap(), Value::Str(Rc::new("2".to_string())));
        // parse low-level
        let p = "import csv\nfn main() { return csv.parse(\"a,b\\nc,d\\n\")?.len() }";
        assert_eq!(run_str(p).unwrap(), Value::Int(2));
        // write cita campos com vírgula
        let w = "import csv\nfn main() { return csv.write([[\"x\", \"a,b\"]]) }";
        assert_eq!(
            run_str(w).unwrap(),
            Value::Str(Rc::new("x,\"a,b\"\n".to_string()))
        );
    }

    #[test]
    fn maps_literal_indexacao_e_metodos() {
        use std::rc::Rc;
        // literal + indexação por chave
        let idx = "fn main() { let m = {\"a\": \"1\", \"b\": \"2\"}  return m[\"b\"] }";
        assert_eq!(run_str(idx).unwrap(), Value::Str(Rc::new("2".to_string())));
        // .len / .contains / .get(missing) = nil
        assert_eq!(
            run_str("fn main() { return {\"a\": 1, \"b\": 2}.len() }").unwrap(),
            Value::Int(2)
        );
        assert_eq!(
            run_str("fn main() { return {\"a\": 1}.contains(\"a\") }").unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            run_str("fn main() { return {\"a\": 1}.get(\"x\") }").unwrap(),
            Value::Nil
        );
        // chave em falta com [] é erro (E0553, distinto do E0547 de `match`)
        let bad = "fn main() { let m = {\"a\": 1}  return m[\"x\"] }";
        assert!(run_str_display(bad).unwrap_err().contains("E0553"));
        // for-in itera as chaves (ordem de inserção)
        let it = "fn main() { let m = {\"x\": 1, \"y\": 2}  let mut s = \"\"  for k in m { s = s + k }  return s }";
        assert_eq!(run_str(it).unwrap(), Value::Str(Rc::new("xy".to_string())));
    }

    #[test]
    fn import_random_rng_mutavel() {
        // Seed determinística → valor reprodutível (objeto opaco com estado).
        let rng = "import random\nfn main() { let r = random.Rng(42)  return r.range(0, 100) }";
        assert_eq!(run_str(rng).unwrap(), Value::Int(42));
        // shuffle muta a lista no lugar (preserva o comprimento).
        let sh = "import random\nfn main() { let r = random.Rng(7)  let mut d = [1, 2, 3, 4, 5]  r.shuffle(d)  return d.len() }";
        assert_eq!(run_str(sh).unwrap(), Value::Int(5));
    }

    #[test]
    fn import_regex_objeto_opaco() {
        use std::rc::Rc;
        // compilar → find
        let find = "import regex\nfn main() { let re = regex.new(\"[0-9]+\")?  return re.find(\"ab12cd\") }";
        assert_eq!(
            run_str(find).unwrap(),
            Value::Str(Rc::new("12".to_string()))
        );
        // is_match ancorado
        let m = "import regex\nfn main() { let re = regex.new(\"^a+$\")?  return re.is_match(\"aaa\") }";
        assert_eq!(run_str(m).unwrap(), Value::Bool(true));
        // padrão inválido → Err (recuperável)
        let bad = "import regex\nfn main() { return is_err(regex.new(\"(ab\")) }";
        assert_eq!(run_str(bad).unwrap(), Value::Bool(true));
    }

    #[test]
    fn import_time_objetos_opacos() {
        // Duration como objeto opaco: construtor + método de instância.
        let ms = "import time\nfn main() { return time.Duration.from_secs(2).millis() }";
        assert_eq!(run_str(ms).unwrap(), Value::Int(2000));
        // add entre dois Duration (ambos objetos opacos)
        let add = "import time\nfn main() { let a = time.Duration.from_secs(1)  let b = time.Duration.from_millis(500)  return a.add(b).millis() }";
        assert_eq!(run_str(add).unwrap(), Value::Int(1500));
        // unix_secs é um inteiro positivo
        let now = "import time\nfn main() { return time.unix_secs() > 0 }";
        assert_eq!(run_str(now).unwrap(), Value::Bool(true));
    }

    #[test]
    fn import_path_funcoes_puras() {
        use std::rc::Rc;
        let base = "import path\nfn main() { return path.basename(path.join(\"a\", \"b.csv\")) }";
        assert_eq!(
            run_str(base).unwrap(),
            Value::Str(Rc::new("b.csv".to_string()))
        );
        // ext de um caminho
        let ext = "import path\nfn main() { return path.ext(\"x/y.json\") }";
        assert_eq!(
            run_str(ext).unwrap(),
            Value::Str(Rc::new("json".to_string()))
        );
        // is_absolute
        let abs = "import path\nfn main() { return path.is_absolute(\"/etc\") }";
        assert_eq!(run_str(abs).unwrap(), Value::Bool(true));
    }

    #[test]
    fn escapes_de_string() {
        use std::rc::Rc;
        // \t entre a e b → comprimento 3
        assert_eq!(
            run_str("fn main() { return \"a\\tb\".len() }").unwrap(),
            Value::Int(3)
        );
        // \" vira aspas literais
        assert_eq!(
            run_str("fn main() { return \"x\\\"y\" }").unwrap(),
            Value::Str(Rc::new("x\"y".to_string()))
        );
        // \n numa interpolação
        assert_eq!(
            run_str("fn main() { let n = 2  return \"v=${n}\\n\" }").unwrap(),
            Value::Str(Rc::new("v=2\n".to_string()))
        );
    }

    #[test]
    fn metodos_de_string() {
        assert_eq!(
            run_str("fn main() { return \"Olá\".upper() }").unwrap(),
            Value::Str(std::rc::Rc::new("OLÁ".to_string()))
        );
        assert_eq!(
            run_str("fn main() { return \"a,b,c\".split(\",\").len() }").unwrap(),
            Value::Int(3)
        );
        assert_eq!(
            run_str("fn main() { return \"hello\".contains(\"ell\") }").unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            run_str("fn main() { return \"  x  \".trim() }").unwrap(),
            Value::Str(std::rc::Rc::new("x".to_string()))
        );
        // "A".bytes() = [65]
        assert_eq!(
            run_str("fn main() { return \"A\".bytes()[0] }").unwrap(),
            Value::Int(65)
        );
    }

    #[test]
    fn import_hash_sha256_vector_oficial() {
        // sha256("abc") = ba7816bf...20015ad (vector oficial NIST).
        let src = "import hash\nfn main() { return hash.sha256_hex(\"abc\".bytes()) }";
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(
            run_str(src).unwrap(),
            Value::Str(std::rc::Rc::new(expected.to_string()))
        );
    }

    #[test]
    fn metodo_builtin_len() {
        // `.len()` em lista, string e tuplo.
        assert_eq!(
            run_str("fn main() { return [1, 2, 3].len() }").unwrap(),
            Value::Int(3)
        );
        assert_eq!(
            run_str("fn main() { return \"café\".len() }").unwrap(),
            Value::Int(4)
        );
        assert_eq!(
            run_str("fn main() { return (1, 2).len() }").unwrap(),
            Value::Int(2)
        );
    }

    #[test]
    fn import_crypto_devolve_result_e_len() {
        // A ponte crypto: nativas falíveis devolvem Ok/Err, o `?` desempacota, e
        // `.len()` conta os bytes gerados pelo CSPRNG.
        let src = "import crypto\nfn main() { let k = crypto.rand_bytes(16)?  return k.len() }";
        assert_eq!(run_str(src).unwrap(), Value::Int(16));
    }

    #[test]
    fn import_de_modulo_desconhecido_e_erro() {
        let src = "import inexistente\nfn main() -> int { return 0 }";
        let err = run_str(src).unwrap_err();
        assert!(err.contains("E0426"), "veio: {err}");
        assert!(err.contains("inexistente"));
    }

    #[test]
    fn tuplos_literal_e_indexacao() {
        // Tuplo, lista de tuplos e indexação aninhada.
        let src = "fn main() { let kv = [(\"a\", 10), (\"b\", 20)]  return kv[1][1] + kv[0][1] }";
        assert_eq!(run_str(src).unwrap(), Value::Int(30)); // 20 + 10
    }

    #[test]
    fn interpolacao_de_string_avalia_expressoes() {
        // `${...}` é avaliado e convertido para texto (não impresso literalmente).
        let src = "fn main() { let x = 6  let y = 7  return \"=> ${x * y} fim\" }";
        assert_eq!(run_str_display(src).unwrap(), "Str(\"=> 42 fim\")");
    }

    #[test]
    fn let_destructuring_de_tuplo_e_lista() {
        // `let (a, b) = ...` desempacota tuplos (de funções) e listas.
        let src = "fn par() { return (7, 9) } \
                   fn main() { let (a, b) = par() \
                   let (x, y, z) = [1, 2, 3] return a + b + x + y + z }";
        assert_eq!(run_str_display(src).unwrap(), "Int(22)");
    }

    #[test]
    fn let_destructuring_aridade_errada_falha_limpo() {
        // Número de nomes diferente do tamanho do valor → erro claro (não silêncio).
        let src = "fn main() { let (a, b) = [1, 2, 3] return a }";
        let err = run_str_display(src).unwrap_err();
        assert!(err.contains("E0552"), "veio: {err}");
        assert!(err.contains("destructuring mismatch"));
    }

    #[test]
    fn interpolacao_com_aspas_aninhadas() {
        // Aspas DENTRO de `${...}` não terminam a string exterior: indexação de mapa
        // com chave string e chamada com argumento string interpolam corretamente.
        let src = "fn nome() { return \"Ayize\" } \
                   fn main() { let m = { \"k\": \"v\" } \
                   return \"${m[\"k\"]}-${nome()}\" }";
        assert_eq!(run_str_display(src).unwrap(), "Str(\"v-Ayize\")");
    }

    #[test]
    fn pesos_safetensors_round_trip_de_dentro_do_az() {
        // Passo 7 da pipeline: gravar/carregar pesos (safetensors) na superfície .az.
        // Treina, grava, carrega num modelo fresco e a inferência fica IDÊNTICA.
        let path = std::env::temp_dir().join("ayize_st_roundtrip.safetensors");
        let p = path.display().to_string();
        let src = format!(
            "import gpt \
             fn main() {{ \
                 let seq = [0, 1, 2, 0, 1, 2, 0, 1, 2] \
                 let m = gpt.new(3, 16, 9, 32, 2, 5) \
                 train m {{ data: seq, steps: 200, lr: 0.02 }} \
                 m.save(\"{p}\") \
                 let fresh = gpt.new(3, 16, 9, 32, 2, 999) \
                 fresh.load(\"{p}\") \
                 return m.generate([0, 1], 4, 0.0, 0) == fresh.generate([0, 1], 4, 0.0, 0) \
             }}"
        );
        let out = run_str_display(&src);
        let _ = std::fs::remove_file(&path);
        assert_eq!(out.unwrap(), "Bool(true)");
    }

    #[test]
    fn finetuning_stage3_de_dentro_do_az() {
        // Passo 8 (classificação) + passo 9 (instrução) da pipeline Raschka, ambos
        // chamados a partir de .az — fecha o Stage 3 na superfície da linguagem.
        let src = "import gpt \
            fn main() { \
                let clf = gpt.classifier(4, 16, 3, 32, 2, 2, 7) \
                let exemplos = [([0, 2, 2], 0), ([0, 3, 2], 0), ([1, 2, 2], 1), ([1, 3, 2], 1)] \
                let r = train clf { data: exemplos, steps: 400, lr: 0.02 } \
                let model = gpt.new(4, 16, 8, 32, 2, 5) \
                let ri = model.finetune_instructions([([0, 1], [2, 3])], 500, 0.02) \
                let resp = model.generate([0, 1], 2, 0.0, 0) \
                return [r.accuracy, clf.predict([1, 2, 2]), resp[2], resp[3]] \
            }";
        // exatidão 1.0, predict=1, e a geração reproduz a resposta [2, 3]
        assert_eq!(
            run_str_display(src).unwrap(),
            "List([Float(1), Int(1), Int(2), Int(3)])"
        );
    }

    #[test]
    fn recursao_infinita_e_erro_limpo_nao_stack_overflow() {
        // Hardening H2: corre na stack grande; o limite de profundidade dispara
        // antes do overflow do SO → [E0522], em vez de abortar o processo.
        let src = "fn r(n) { return 1 + r(n) } fn main() { return r(0) }";
        let err = run_str_display(src).unwrap_err();
        assert!(err.contains("E0522"), "veio: {err}");
        assert!(err.contains("recursion limit"));
    }

    #[test]
    fn recursao_infinita_em_spawn_e_parallel_nao_aborta_o_processo() {
        // Paridade com main(): o limite dispara também nas threads de tarefa/worker.
        // Um overflow do SO abortaria todo o binário de testes, por isso basta chegar
        // ao fim; no parallel o erro propaga-se e verifica-se o código.
        let _ = run_str_display(
            "fn r(n) { return 1 + r(n) } fn w(c) { c <- r(0) } \
             fn main() { let c = chan(1) spawn w(c) return <- c }",
        );
        let err = run_str_display(
            "import parallel fn r(n) { return 1 + r(n) } \
             fn main() { return parallel.map([1, 2], r) }",
        )
        .unwrap_err();
        assert!(err.contains("E0522"), "veio: {err}");
    }

    #[test]
    fn spawn_go_tarefa_paralela_com_resultado_e_recursao() {
        // `spawn go <chamada>` lança numa OS-thread real (M:N) e devolve uma `Task`;
        // `.wait()` junta o resultado. A função recursiva é capturada por snapshot e
        // reconstruída (tie-the-knot) no worker — `fib` corre lá com paridade de stack.
        let src = "fn fib(n) { if n < 2 { return n } return fib(n-1) + fib(n-2) } \
                   fn main() { let t = spawn go fib(20) return t.wait() }";
        assert_eq!(run_str_display(src).unwrap(), "Int(6765)");
    }

    #[test]
    fn spawn_go_isola_variaveis_livres_por_copia() {
        // Variável livre capturada por valor (snapshot Send); o worker vê o valor no
        // momento do `spawn go`, sem partilhar `Rc` com a thread principal.
        let src = "fn dobro(x) { return x * 2 } \
                   fn main() { let k = 21 let t = spawn go dobro(k) return t.wait() }";
        assert_eq!(run_str_display(src).unwrap(), "Int(42)");
    }

    #[test]
    fn erro_de_runtime_traz_traceback_com_funcao_e_linha() {
        // Um erro lançado no fundo de chamadas aninhadas reporta o CAMINHO completo
        // (função + linha), não só a causa — "most recent call last" como o Python.
        let src = "\
fn divide(a, b) {
    return a / b
}
fn calcula(x) {
    return divide(x, 0) + 1
}
fn main() {
    return calcula(10) + 1
}";
        let err = run_str_display(src).unwrap_err();
        assert!(err.contains("E0501"), "veio: {err}");
        assert!(
            err.contains("traceback (most recent call last):"),
            "veio: {err}"
        );
        // a ordem e as linhas exactas: main(8) → calcula(5) → divide(2)
        assert!(err.contains("main (line 8)"), "veio: {err}");
        assert!(err.contains("calcula (line 5)"), "veio: {err}");
        assert!(err.contains("divide (line 2)"), "veio: {err}");
        let i_main = err.find("main (line 8)").unwrap();
        let i_div = err.find("divide (line 2)").unwrap();
        assert!(i_main < i_div, "a moldura mais interna deve vir por último");
    }

    #[test]
    fn recursao_legitima_profunda_funciona() {
        // ~5000 de profundidade (< 10000) corre sem problemas na stack grande.
        let src = "fn soma(n) { if n <= 0 { return 0 } return n + soma(n - 1) } fn main() { return soma(5000) }";
        // 5000*5001/2 = 12502500
        assert_eq!(run_str_display(src).unwrap(), "Int(12502500)");
    }

    #[test]
    fn analyse_apanha_conformancia_em_falta() {
        let src =
            "contract Stringer { fn to_string(self) -> string } type Bad : Stringer { x: int }";
        let diags = analyse(src).unwrap();
        assert!(diags.iter().any(|d| d.code == "E0560"), "diags: {diags:?}");
    }

    #[test]
    fn conformances_lista_satisfacao_implicita() {
        let src = "contract Stringer { fn to_string(self) -> string } \
                   type User { name: string  fn to_string(self) -> string { return self.name } }";
        let conf = conformances(src).unwrap();
        assert_eq!(conf.len(), 1);
        assert_eq!(conf[0].0, "User");
        assert_eq!(conf[0].1, vec!["Stringer"]); // satisfaz mesmo sem o declarar
    }

    #[test]
    fn docs_extrai_outline_com_doc_comments() {
        let src = "/// Soma a e b.\nfn add(a, b) { return a + b }\nfn main() -> int { return 0 }";
        let outline = docs(src).unwrap();
        assert_eq!(outline.len(), 2);
        assert_eq!(outline[0].name, "add");
        assert_eq!(outline[0].params, vec!["a", "b"]);
        assert_eq!(outline[0].doc.as_deref(), Some("Soma a e b."));
        assert_eq!(outline[1].name, "main");
        assert_eq!(outline[1].doc, None); // sem doc-comment
    }

    #[test]
    fn corre_ficheiro_fib() {
        // o caminho é relativo à raiz do crate (CARGO_MANIFEST_DIR aponta para crates/ayize-driver)
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/fib.az");
        assert_eq!(run_file(path).unwrap(), Value::Int(55));
    }

    #[test]
    fn corre_ficheiro_factorial() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/factorial.az");
        assert_eq!(run_file(path).unwrap(), Value::Int(720));
    }

    #[test]
    fn programa_limpo_nao_tem_diagnosticos() {
        let src = "fn add(a: int, b: int) -> int { return a + b } fn main() -> int { return add(1, 2) }";
        assert!(analyse(src).unwrap().is_empty());
    }

    #[test]
    fn analise_apanha_nome_desconhecido() {
        let src = "fn main() { return desconhecido }";
        let diags = analyse(src).unwrap();
        assert!(diags.iter().any(|d| d.code == "E0425"));
    }

    #[test]
    fn analise_apanha_variavel_local_nao_usada_e0431() {
        // Estilo Go: ligação local não usada → ERRO E0431 (bloqueia run/check).
        let diags = analyse("fn main() -> int { let x = 1  return 0 }").unwrap();
        assert!(diags.iter().any(|d| d.code == "E0431" && d.is_error()), "diags: {diags:?}");
        // `_`-prefixo é a escotilha de fuga: sem erro.
        assert!(analyse("fn main() -> int { let _x = 1  return 0 }").unwrap().iter().all(|d| !d.is_error()));
    }

    #[test]
    fn analise_param_nao_usado_nao_bloqueia() {
        // Parâmetro não usado é tolerado (Go): no máximo um aviso, nunca erro.
        let diags = analyse("fn f(a: int, b: int) -> int { return a } fn main() -> int { return f(1, 2) }").unwrap();
        assert!(diags.iter().all(|d| !d.is_error()), "diags: {diags:?}");
    }

    #[test]
    fn analise_apanha_import_nao_usado_e0432() {
        // Estilo Go: import nunca referenciado (`math.`) → ERRO E0432.
        let diags = analyse("import math\nfn main() -> int { return 0 }").unwrap();
        assert!(diags.iter().any(|d| d.code == "E0432" && d.is_error()), "diags: {diags:?}");
        // import usado (`math.sqrt`) → sem erro.
        let ok = analyse("import math\nfn main() -> float { return math.sqrt(4.0) }").unwrap();
        assert!(ok.iter().all(|d| !d.is_error()), "diags: {ok:?}");
    }

    #[test]
    fn analise_e0510_traz_span_do_statement() {
        // Fase 3 dos spans: o E0510 do typeck chega ao driver com o span REAL do
        // statement — o renderer da CLI (fmt_source_context) põe o caret na linha certa.
        let src = "fn main() {\n    let t: int = nil\n    return t\n}";
        let diags = analyse(src).unwrap();
        let d = diags
            .iter()
            .find(|d| d.code == "E0510")
            .expect("esperava E0510 com `let t: int = nil`");
        let (start, end) = (
            d.span_start.expect("E0510 sem span_start"),
            d.span_end.expect("E0510 sem span_end"),
        );
        assert_eq!(&src[start..end], "let t: int = nil");
        let ctx = ayize_lexer::fmt_source_context(src, start, end, "t.az");
        assert!(ctx.contains("line 2"), "caret na linha errada: {ctx}");
        assert!(ctx.contains("let t: int = nil"), "sem a linha do fonte: {ctx}");
        assert!(ctx.contains('^'), "sem caret: {ctx}");
    }

    #[test]
    fn analise_apanha_retorno_em_falta() {
        let src = "fn f() -> int { let x = 1 } fn main() -> int { return 0 }";
        let diags = analyse(src).unwrap();
        assert!(diags.iter().any(|d| d.code == "E0317"));
    }
}
