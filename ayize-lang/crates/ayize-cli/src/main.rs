//! A toolchain `ayize` — CLI estilo cargo (Parte 12).
//!
//! Comandos reais: `run`, `check`, `fmt`, `test`, `new`, `add`, `repl`, `serve`,
//! `completions`. Assenta no `ayize-driver`.

mod doc_i18n;
mod bench_cmd;
mod bench_compare;
mod bench_env;
mod bench_init;
mod bench_report;
mod bench_run;
mod ci;
mod dap;
mod doctor;
mod extension;
mod fix;
mod fmt;
mod pkg;
mod testproc;

use ayize_driver::{analyse, analyse_program, run_file_diag, DriverError};
use ayize_interp::TestOutcomeV2;
use ayize_sema::Diagnostic;
use ayize_stdlib::testkit::Selection;
use clap::{Parser, Subcommand};
use pkg::Project;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "ayize", version, about = "A toolchain da linguagem Ayize")]
struct Cli {
    /// Edição da linguagem (AEP-0038). Omissa: a do `Ayize.toml` do projecto (sem campo, a
    /// mais antiga suportada) ou, fora de um projecto, a mais recente.
    #[arg(long, global = true, value_name = "EDITION")]
    edition: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

/// As flags dos comandos que resolvem dependências (AEP-0068 §3).
#[derive(clap::Args, Clone, Copy, Default)]
struct DepFlags {
    /// Não usa a rede para as dependências: só `vendor/` e a cache. Falha se faltar alguma.
    #[arg(long)]
    offline: bool,
    /// Não muda o `Ayize.lock`: falha se ele não existir ou não corresponder ao `Ayize.toml`.
    #[arg(long)]
    locked: bool,
}

/// `-p`: o membro de um workspace em que o comando trabalha (AEP-0068 §7).
#[derive(clap::Args, Clone, Default)]
struct PkgFlag {
    /// O membro do workspace, pelo nome do pacote. Funciona a partir de qualquer pasta do workspace.
    #[arg(short = 'p', long = "package", value_name = "MEMBRO")]
    package: Option<String>,
}

impl DepFlags {
    fn any(self) -> bool {
        self.offline || self.locked
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Cria um novo projecto Ayize. Com --lib, cria uma biblioteca (módulo importável).
    New {
        /// A pasta do projecto (`.` é a actual). O nome é o último segmento do caminho.
        #[arg(value_name = "CAMINHO")]
        nome: String,
        /// Cria uma biblioteca (`src/<nome>.az` com `pub`-by-default) em vez de um binário.
        #[arg(long)]
        lib: bool,
    },
    /// Adiciona uma dependência ao projecto. Local: `ayize add <nome> --path <dir>`.
    /// Git: `ayize add <nome> --git <url> [--tag vX.Y.Z | --rev <sha>]` ou
    /// `ayize add <nome> <url>@<tag>`. Só com o endereço, `ayize add github.com/u/axum[@v1.2.0]`,
    /// o nome vem do `Ayize.toml` do pacote. Actualiza `Ayize.toml` + `Ayize.lock`.
    Add {
        /// O nome da dependência, ou o endereço do repositório (`github.com/u/axum[@v1.2.0]`).
        nome: String,
        /// `<url>@<tag>` (forma curta para uma dependência git), em alternativa às flags.
        spec: Option<String>,
        /// Caminho local para o pacote (uma directoria com `Ayize.toml`).
        #[arg(long)]
        path: Option<String>,
        /// URL git da dependência.
        #[arg(long)]
        git: Option<String>,
        /// Tag git (semver), ex.: `v1.2.0`.
        #[arg(long)]
        tag: Option<String>,
        /// Commit git exacto (full ou short SHA).
        #[arg(long)]
        rev: Option<String>,
        /// Não usa a rede: a versão pedida tem de já estar na cache.
        #[arg(long)]
        offline: bool,
        #[command(flatten)]
        pkg: PkgFlag,
    },
    /// Tira uma dependência do `Ayize.toml` e volta a resolver. Avisa se algum ficheiro ainda a importa.
    Remove {
        nome: String,
        #[command(flatten)]
        pkg: PkgFlag,
    },
    /// Corre um ficheiro .az (chama main()). Sem ficheiro, usa o entrypoint do Ayize.toml.
    Run {
        ficheiro: Option<String>,
        /// Tenta o backend compilado (JIT LLVM) para o subset numérico; cai no
        /// interpretador se o programa estiver fora do subset. (Requer build `--features jit`.)
        #[arg(long)]
        jit: bool,
        /// Mede onde o programa gasta o tempo e escreve as pilhas em SAIDA
        /// (omissão: `perfil.folded`, ou `perfil.pb` com `--profile-format=pprof`).
        #[arg(long, value_name = "SAIDA", num_args = 0..=1, require_equals = true,
              conflicts_with = "jit")]
        profile: Option<Option<std::path::PathBuf>>,
        /// O formato do `--profile`: `folded` (`flamegraph.pl`, `inferno`, speedscope) ou
        /// `pprof` (`go tool pprof`).
        #[arg(long, value_enum, value_name = "FORMATO", default_value_t = ProfileFormat::Folded,
              requires = "profile")]
        profile_format: ProfileFormat,
        /// Amostras por segundo do `--profile`.
        #[arg(long, value_name = "HZ", default_value_t = 100, requires = "profile",
              value_parser = clap::value_parser!(u32).range(1..=1000))]
        profile_hz: u32,
        /// Regista o que cada tarefa fez ao longo do tempo (a correr, à espera de quê) e os
        /// `trace.span`, em JSON, para o Perfetto (https://ui.perfetto.dev).
        #[arg(long, value_name = "SAIDA", num_args = 0..=1, require_equals = true,
              default_missing_value = "traco.json", conflicts_with = "jit")]
        trace: Option<std::path::PathBuf>,
        /// No fim, escreve em stderr o tempo de arranque e de execução, o CPU, o pico de memória e o
        /// tempo do colector de ciclos.
        #[arg(long, conflicts_with = "jit")]
        time: bool,
        /// Autoriza este programa a carregar uma biblioteca nativa com `ffi.open`, além das que o
        /// `[ffi] allow` do `Ayize.toml` já autoriza. Várias: `--allow-ffi=z,./libgeo.so`.
        #[arg(long, value_name = "BIBLIOTECA", require_equals = true, value_delimiter = ',')]
        allow_ffi: Vec<String>,
        #[command(flatten)]
        deps: DepFlags,
        #[command(flatten)]
        pkg: PkgFlag,
    },
    /// Analisa os `.az` (nomes, tipos, retornos e `import`) sem os correr. Sem argumento, todos os de `src/`
    /// e `tests/` do projecto.
    Check {
        /// Um ficheiro `.az` ou uma pasta.
        #[arg(value_name = "FICHEIRO|PASTA")]
        alvo: Option<String>,
        /// `json` escreve um objecto por linha no stdout, com um resumo no fim.
        #[arg(long, value_enum, value_name = "FORMATO", default_value_t = OutputFormat::Text)]
        format: OutputFormat,
        #[command(flatten)]
        deps: DepFlags,
        #[command(flatten)]
        pkg: PkgFlag,
    },
    /// Reescreve os `.az` na forma canónica. Sem argumento, todos os de `src/` e `tests/` do projecto. Um
    /// ficheiro com erros de sintaxe fica como estava.
    Fmt {
        /// Um ficheiro `.az` ou uma pasta.
        #[arg(value_name = "FICHEIRO|PASTA")]
        alvo: Option<String>,
        /// Não escreve: falha se algum ficheiro não estiver formatado.
        #[arg(long)]
        check: bool,
        #[command(flatten)]
        pkg: PkgFlag,
    },
    /// Migra `type` de registo (deprecado, W0021) para `struct` + `impl`, preservando
    /// os spans (reescrita textual, não reimpressão), e as formas que devolvem listas de
    /// bytes (W0028) para `bytes`. Troca `finetune m { ... }` por `train m { ... }` (W0030).
    /// Com `--check`, só mostra o diff.
    Fix {
        ficheiro: Option<String>,
        /// Acrescenta `return nil` aos corpos que acabam numa chamada e devolviam `nil` antes de a última
        /// expressão passar a ser o valor (AEP-0056). Para programas escritos antes disso.
        #[arg(long)]
        return_nil: bool,
        /// Não escreve: mostra o diff do que seria reescrito (dry-run).
        #[arg(long)]
        check: bool,
    },
    /// Corre os testes: as funções `fn test_*()` e as suites `test.describe`/`test.it`. Sem
    /// argumento, os de todos os ficheiros de `src/` e `tests/` do projecto. Não corre a `main()`.
    Test {
        /// Ficheiros `.az` ou pastas.
        #[arg(value_name = "FICHEIRO|PASTA")]
        alvos: Vec<String>,
        /// Só os testes cujo nome, com os `describe`, tenha este texto. Repetida: qualquer um deles.
        #[arg(long, value_name = "TEXTO")]
        filter: Vec<String>,
        /// Só os testes com esta etiqueta (`test.it(…, tags: ["…"])`). Repetida: qualquer uma delas.
        #[arg(long, value_name = "ETIQUETA")]
        tag: Vec<String>,
        /// Só a parte I de N. As partes não se sobrepõem, e juntas são todos os testes.
        #[arg(long, value_name = "I/N", value_parser = parse_shard)]
        shard: Option<(u32, u32)>,
        /// Só os casos `@model`: as verificações do contrato de um modelo. É um erro não haver nenhum.
        #[arg(long)]
        model: bool,
        /// Corre até N ficheiros ao mesmo tempo. Por omissão, tantos quantos os núcleos.
        #[arg(long, short = 'j', value_name = "N", value_parser = clap::value_parser!(u16).range(1..=1024))]
        jobs: Option<u16>,
        /// Reprova um teste que demore mais do que isto (`500ms`, `30s`, `2m`). Por omissão, não há limite.
        #[arg(long, value_name = "TEMPO", value_parser = ayize_stdlib::testkit::parse_duration)]
        timeout: Option<std::time::Duration>,
        /// Pára no primeiro teste que falhe.
        #[arg(long)]
        fail_fast: bool,
        /// Repete até N vezes um teste que falhe. Se passar, conta como instável (flaky), não como falha.
        #[arg(long, value_name = "N", default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..=100))]
        retries: u32,
        /// Volta a correr os testes sempre que um ficheiro `.az` muda. Ctrl-C para sair.
        #[arg(long)]
        watch: bool,
        /// Falha um teste que deixe contentores vivos em ciclos (inalcançáveis) quando acaba
        /// (AEP-0032; erro E0584). Liga o colector de ciclos mesmo com `AYIZE_GC=0`.
        #[arg(long)]
        leaks: bool,
        /// Corre até N tarefas `spawn` ao mesmo tempo, em vários núcleos (como o `AYIZE_PROCS`), para
        /// apanhar testes que dependem da ordem das tarefas.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..=1024))]
        procs: Option<u16>,
        /// Autoriza este programa a carregar uma biblioteca nativa com `ffi.open`, além das que o
        /// `[ffi] allow` do `Ayize.toml` já autoriza. Várias: `--allow-ffi=z,./libgeo.so`.
        #[arg(long, value_name = "BIBLIOTECA", require_equals = true, value_delimiter = ',')]
        allow_ffi: Vec<String>,
        /// Não encontrar nenhum teste deixa de ser um erro.
        #[arg(long)]
        allow_empty: bool,
        /// Quem chama é o `ayize test` da raiz do workspace (ver `NO_MATCH`).
        #[arg(long, hide = true, requires = "package")]
        member: bool,
        #[command(flatten)]
        deps: DepFlags,
        #[command(flatten)]
        pkg: PkgFlag,
    },
    /// O processo de um ficheiro do `ayize test` (ver `testproc`).
    #[command(name = testproc::WORKER, hide = true)]
    TestFile { dir: std::path::PathBuf },
    /// Serve documentação no browser.
    /// `ayize serve doc`         — documentação da linguagem (referência + stdlib).
    /// `ayize serve dev`         — internals Rust (como a Ayize é construída).
    /// `ayize serve dev --az`    — internals com exemplos .az lado a lado.
    Serve {
        /// O que servir: `doc` (linguagem) ou `dev` (internals Rust).
        what: String,
        /// Porta do servidor local (default 8099).
        #[arg(long, default_value_t = 8099)]
        port: u16,
        /// (apenas `dev`) Mostra exemplos .az lado a lado com o código Rust.
        #[arg(long)]
        az: bool,
    },
    /// Imprime um script de auto-completar para o shell (`bash`, `zsh` ou `fish`).
    Completions { shell: String },
    /// Abre um REPL interativo (read-eval-print) com estado persistente.
    Repl,
    /// Depurador nativo. `ayize debug --dap` fala o Debug Adapter Protocol no
    /// stdin/stdout (é o que o VSCode/Antigravity lança): breakpoints de linha,
    /// step in/over/out, pilha, variáveis e as tarefas `spawn` como threads.
    Debug {
        /// Fala DAP no stdio (o único modo, por agora).
        #[arg(long)]
        dap: bool,
    },
    /// Constrói um executável self-contained em `./build/<name>` (não precisa do
    /// código-fonte para correr — embebe o programa e as dependências resolvidas).
    /// Com `--native`, compila para um binário nativo (AOT, AEP-0019 Fase 3), só para o subset compilável.
    Build {
        /// Compila um ficheiro `.az` para um binário nativo (AOT) em vez do bundle.
        /// Só o subset compilável (numérico/controlo/struct/tuplo) com `main` a devolver
        /// um escalar (int/float/bool). Requer build `--features jit` (LLVM 18).
        #[arg(long)]
        native: bool,
        /// Ficheiro `.az` a compilar (só com `--native`). Default: o entrypoint do projecto.
        ficheiro: Option<String>,
        /// Caminho de saída do binário (só com `--native`). Default: o nome-base da fonte.
        #[arg(long, short = 'o')]
        output: Option<String>,
        /// Para que CPU gerar código (só com `--native`): `base` corre em qualquer máquina da mesma
        /// arquitectura; `native` usa as instruções desta, e o binário pode não correr noutra.
        #[arg(long, value_enum, default_value = "base", requires = "native")]
        cpu: CpuArg,
        /// Gera o executável para outro alvo, em `build/<alvo>/`: `linux-x64`, `linux-arm64`,
        /// `macos-arm64`, `macos-x64`, `windows-x64`, `wasm` (ver `ayize toolchain`). Com `--native`, os de Linux
        /// geram-se em qualquer máquina, os de macOS só num Mac, e os de Windows ainda não.
        #[arg(long, value_name = "ALVO", conflicts_with = "all_targets")]
        target: Option<String>,
        /// Gera um executável para cada alvo instalado.
        #[arg(long)]
        all_targets: bool,
        #[command(flatten)]
        deps: DepFlags,
        #[command(flatten)]
        pkg: PkgFlag,
    },
    /// Instala, lista e remove o que o `ayize build --target` usa: runtimes e bibliotecas nativas.
    Toolchain {
        #[command(subcommand)]
        cmd: ToolchainCmd,
    },
    /// Constrói e instala o executável em `~/.ayize/bin/<name>` (estilo `go install`).
    Install {
        /// Caminho de um projecto a instalar (default: o projecto actual).
        path: Option<String>,
        #[command(flatten)]
        deps: DepFlags,
    },
    /// Sobe a versão mínima de cada dependência, no `Ayize.toml`, para a compatível mais alta; mostra
    /// o que mudou e actualiza o `Ayize.lock`.
    Update {
        // aceite só para o erro dizer porquê.
        #[arg(long, hide = true)]
        offline: bool,
        #[command(flatten)]
        pkg: PkgFlag,
    },
    /// Apaga `build/` e `ayize_modules/` do projecto. Não toca na cache nem em `vendor/`.
    Clean,
    /// Corre `fmt --check`, `lint` e `test`, sempre com `--locked`, e mostra o detalhe do que falhou.
    Ci {
        /// Não usa a rede para as dependências: só `vendor/` e a cache. Falha se faltar alguma.
        #[arg(long)]
        offline: bool,
        #[command(flatten)]
        pkg: PkgFlag,
    },
    /// Copia as dependências git (pelo `Ayize.lock`) para `vendor/` e verifica o hash do
    /// conteúdo de cada cópia: a partir daí, `run`/`build` resolvem-nas sem `git` nem rede.
    Vendor {
        #[command(flatten)]
        deps: DepFlags,
    },
    /// Imprime o grafo de dependências resolvidas (indentado), estilo `cargo tree`.
    Tree {
        #[command(flatten)]
        deps: DepFlags,
    },
    /// Verifica a instalação (backend nativo, staticlibs do runtime, linker C, git, dylibs) e diz
    /// o comando para resolver o que falta (AEP-0034).
    Doctor,
    /// "Publica" o pacote (modelo Go, sem registo central): valida build+testes+manifesto
    /// e cria uma tag git anotada `vX.Y.Z`. Com `--push`, empurra as tags.
    Publish {
        /// A tag a criar (default: `v<version>` do manifesto).
        #[arg(long)]
        tag: Option<String>,
        /// Empurra as tags para o remote (`git push --tags`).
        #[arg(long)]
        push: bool,
    },
    /// Corre as funções de benchmark `fn bench_*()` de um ficheiro `.az`; com
    /// `ayize bench train`, o benchmark de treino de referência (ADR-0010); com
    /// `ayize bench compare`, a suite contra Rust, Go e Python (LE-020); com `ayize bench init`,
    /// cria uma suite no projecto; com `ayize bench cmd "a" "b"`, compara comandos quaisquer; com
    /// `ayize bench report r.json`, mostra um resultado; com `ayize bench claims`, verifica as afirmações de `docs/claims.toml` contra os resultados versionados.
    Bench {
        /// Ficheiro `.az`, ou `train`, `compare`, `cmd`, `report`, `init` ou `claims`.
        ficheiro: Option<String>,
        /// [cmd] os comandos a comparar, cada um entre aspas; o primeiro compara-se com os outros.
        /// [report] um JSON do `ayize bench`, ou dois para os comparar.
        #[arg(value_name = "COMANDO|JSON")]
        comandos: Vec<String>,
        #[command(flatten)]
        opts: Box<BenchArgs>,
    },
    /// Linter estático: avisos de imports/variáveis não usados, código morto, shadowing. Sem argumento, em
    /// todos os `.az` de `src/` e `tests/` do projecto.
    Lint {
        /// Um ficheiro `.az` ou uma pasta.
        #[arg(value_name = "FICHEIRO|PASTA")]
        alvo: Option<String>,
        /// `json` escreve um objecto por linha no stdout, com um resumo no fim.
        #[arg(long, value_enum, value_name = "FORMATO", default_value_t = OutputFormat::Text)]
        format: OutputFormat,
        #[command(flatten)]
        deps: DepFlags,
        #[command(flatten)]
        pkg: PkgFlag,
    },
    /// Gera a referência da API (stdlib + pacote actual) em markdown e HTML.
    Doc {
        /// Diretório de saída (default: `./doc`).
        #[arg(long, default_value = "doc")]
        out: String,
    },
}

/// As opções de `ayize bench`. Cada uma diz entre parênteses rectos a que modos se aplica; sem nada,
/// é a de `ayize bench <ficheiro>`. Usá-la noutro modo é um erro ([`BenchArgs::reject_foreign`]).
#[derive(clap::Args)]
struct BenchArgs {
    /// Só os benchmarks cujo nome contém este texto.
    #[arg(long)]
    filter: Option<String>,
    /// Tamanhos para os benchmarks que recebem um, separados por vírgulas (por omissão 100,1000,10000).
    #[arg(long, value_delimiter = ',')]
    sizes: Vec<i64>,
    /// Milissegundos medidos por benchmark, em cada processo (por omissão 100).
    #[arg(long)]
    target_ms: Option<u64>,
    /// Guarda o resultado com este nome, em `.ayize/bench/<nome>.json`.
    #[arg(long)]
    save_baseline: Option<String>,
    /// Compara com o resultado guardado com este nome; exit 1 se algum benchmark piorou.
    #[arg(long)]
    baseline: Option<String>,
    /// Corre os mesmos benchmarks noutro binário `ayize`, em rondas alternadas, e compara; exit 1 se algum piorou.
    #[arg(long, value_name = "BINARIO", conflicts_with_all = ["baseline", "save_baseline"])]
    base_ayize: Option<String>,
    /// [report] o formato (por omissão `text`).
    #[arg(long, value_enum)]
    format: Option<bench_report::Format>,
    /// Quanto pode piorar em relação à baseline, em percentagem (por omissão 5).
    #[arg(long)]
    threshold: Option<f64>,
    /// [ficheiro, compare, cmd] processos por benchmark, ou rondas por implementação ou comando (por omissão 10).
    #[arg(long)]
    rounds: Option<usize>,
    /// [ficheiro, train, compare, cmd] grava o JSON neste ficheiro; [report] grava o relatório.
    #[arg(long)]
    out: Option<String>,
    /// [compare] suites a correr, separadas por vírgulas: `cpu`, `conc`, `net` ou `all`.
    #[arg(long, value_delimiter = ',')]
    suite: Vec<String>,
    /// [compare] referências: `rust`, `go`, `python` (por omissão as três) e `numpy`.
    #[arg(long, value_delimiter = ',')]
    against: Vec<String>,
    /// [compare] o Python das referências `python` e `numpy` (por omissão `python3`).
    #[arg(long)]
    python: Option<String>,
    /// [compare] só estes workloads (por nome).
    #[arg(long, value_delimiter = ',')]
    workloads: Vec<String>,
    /// [compare, init] directório da suite (por omissão `bench`; no repositório da Ayize, o compare usa
    /// `docs/language-engineering/benchmarks`).
    #[arg(long)]
    dir: Option<String>,
    /// [claims] ficheiro de afirmações (por omissão `docs/claims.toml`).
    #[arg(long)]
    file: Option<String>,
    /// [train] preset da configuração: `tiny` (CI), `small` (~12 M parâmetros) ou `gpt2-124m`.
    #[arg(long)]
    preset: Option<String>,
    /// [train] número de passos cronometrados (substitui o do preset).
    #[arg(long)]
    steps: Option<usize>,
    /// [train] pico do device em TFLOP/s, para calcular o MFU (sem ele, `mfu` é null).
    #[arg(long)]
    peak_tflops: Option<f64>,
    /// Interno: mede uma ronda neste processo e escreve-a neste ficheiro.
    #[arg(long, hide = true)]
    worker: Option<String>,
    /// Interno: o número da ronda do `--worker`.
    #[arg(long, hide = true, default_value_t = 0)]
    worker_round: usize,
    #[command(flatten)]
    deps: DepFlags,
}

impl BenchArgs {
    /// Recusa as opções de outro modo: ignorá-las deixava quem as passou a julgar que valeram.
    fn reject_foreign(&self, mode: &str) -> Result<(), String> {
        const FILE: &str = "<file>";
        let given: [(&str, bool, &[&str]); 19] = [
            ("--filter", self.filter.is_some(), &[FILE]),
            ("--sizes", !self.sizes.is_empty(), &[FILE]),
            ("--target-ms", self.target_ms.is_some(), &[FILE]),
            ("--save-baseline", self.save_baseline.is_some(), &[FILE]),
            ("--baseline", self.baseline.is_some(), &[FILE]),
            ("--base-ayize", self.base_ayize.is_some(), &[FILE]),
            ("--format", self.format.is_some(), &["report"]),
            ("--threshold", self.threshold.is_some(), &[FILE]),
            ("--rounds", self.rounds.is_some(), &[FILE, "compare", "cmd"]),
            ("--out", self.out.is_some(), &[FILE, "train", "compare", "cmd", "report"]),
            ("--suite", !self.suite.is_empty(), &["compare"]),
            ("--against", !self.against.is_empty(), &["compare"]),
            ("--workloads", !self.workloads.is_empty(), &["compare"]),
            ("--python", self.python.is_some(), &["compare"]),
            ("--dir", self.dir.is_some(), &["compare", "init"]),
            ("--file", self.file.is_some(), &["claims"]),
            ("--preset", self.preset.is_some(), &["train"]),
            ("--steps", self.steps.is_some(), &["train"]),
            ("--peak-tflops", self.peak_tflops.is_some(), &["train"]),
        ];
        match given.iter().find(|(_, set, modes)| *set && !modes.contains(&mode)) {
            None => Ok(()),
            Some((flag, _, modes)) => {
                let modes: Vec<String> = modes.iter().map(|m| format!("`ayize bench {m}`")).collect();
                Err(format!("{flag} does not apply here: it can only apply to {}", modes.join(" and ")))
            }
        }
    }
}

fn cmd_bench(ficheiro: Option<String>, comandos: Vec<String>, o: BenchArgs) -> ExitCode {
    let mode = ficheiro.as_deref().filter(|m| matches!(*m, "compare" | "cmd" | "report" | "init" | "claims" | "train")).unwrap_or("<file>");
    if let Err(e) = o.reject_foreign(mode) {
        eprintln!("error: {e}");
        return ExitCode::FAILURE;
    }
    if let Some(extra) = comandos.first().filter(|_| !matches!(mode, "cmd" | "report")) {
        eprintln!("error: unexpected argument `{extra}`; to compare commands: ayize bench cmd \"a\" \"b\"");
        return ExitCode::FAILURE;
    }
    if o.deps.any() && mode != "<file>" {
        eprintln!("error: --offline/--locked only apply to the benchmarks of a project");
        return ExitCode::FAILURE;
    }
    match mode {
        "compare" => bench_compare::cmd_compare(bench_compare::CompareOpts {
            dir: o.dir,
            suites: o.suite,
            against: o.against,
            python: o.python.unwrap_or_else(|| "python3".into()),
            workloads: o.workloads,
            rounds: o.rounds.unwrap_or(10),
            out: o.out,
        }),
        "cmd" => bench_cmd::cmd_commands(&comandos, o.rounds.unwrap_or(10), o.out.as_deref()),
        "report" => bench_report::cmd_report(&comandos, o.format.unwrap_or(bench_report::Format::Text), o.out.as_deref()),
        "init" => bench_init::cmd_init(o.dir.as_deref()),
        "claims" => bench_compare::cmd_claims(o.file.as_deref()),
        "train" => cmd_bench_train(o.preset.as_deref(), o.steps, o.peak_tflops, o.out.as_deref()),
        _ => with_deps(ficheiro.is_none(), o.deps, |_| with_entry(ficheiro, |path| {
            let opts = bench_run::Opts {
                filter: o.filter,
                sizes: o.sizes,
                target_ms: o.target_ms.unwrap_or(100),
                rounds: o.rounds.unwrap_or(10),
                out: o.out,
                save_baseline: o.save_baseline,
                baseline: o.baseline,
                threshold_pct: o.threshold.unwrap_or(5.0),
                base_ayize: o.base_ayize,
            };
            match o.worker {
                Some(result) => bench_run::worker(path, &opts, o.worker_round, &result),
                None => bench_run::cmd_bench(path, opts),
            }
        })),
    }
}

/// Conta os bytes vivos do processo: `live_bytes`/`peak_bytes` de `runtime.stats()` (AEP-0032).
#[global_allocator]
static GLOBAL: ayize_interp::mem::Counting = ayize_interp::mem::Counting;

/// Um `println!` que não consegue escrever entra em pânico, e isso não é um bug nosso.
///
/// PORQUÊ: `ayize run x.az | head -1` fecha a saída a meio, e o programa acabava a dizer «internal
/// interpreter error (this is a bug)». Quem lê já tem o que queria: sai-se em silêncio, com o código
/// que a shell dá a um `yes` ou `cat` na mesma situação (128 + SIGPIPE). Trata-se aqui, e não
/// repondo o SIGPIPE, porque esse mataria um servidor cujo cliente fechasse a ligação. Qualquer outra
/// falha (disco cheio) diz qual foi. A mensagem é a da `std`; `tests/closed_output.rs` guarda-a.
fn output_failure(panic: Option<&String>) {
    use std::io::Write;
    let Some(why) = panic.and_then(|m| m.strip_prefix("failed printing to ")) else { return };
    // 32 = EPIPE; em Windows, 109 e 232 (`ERROR_BROKEN_PIPE`, `ERROR_NO_DATA`).
    if ["(os error 32)", "(os error 109)", "(os error 232)"].iter().any(|c| why.ends_with(c)) {
        std::process::exit(141);
    }
    let _ = writeln!(std::io::stderr(), "ayize: cannot write to {why}");
    std::process::exit(1);
}

fn main() -> ExitCode {
    let process_start = ayize_interp::timing::Start::now();
    ayize_interp::mem::mark_installed();
    if let Err(e) = ayize_interp::mem::init_limit_from_env() {
        eprintln!("ayize: {e}");
        return ExitCode::FAILURE;
    }
    // Hardening (H1): silencia o printer de panic do Rust para que NENHUM detalhe
    // interno (`crates/...:linha`) vaze para o utilizador. Os erros do programa
    // Ayize chegam sempre por `RuntimeError` com código; um panic é um bug NOSSO
    // e é reportado de forma limpa (ver `cmd_run`).
    std::panic::set_hook(Box::new(|p| {
        output_failure(p.payload().downcast_ref::<String>());
        // Em WebAssembly um pânico não se apanha: sem isto, o programa parava sem dizer porquê.
        if cfg!(panic = "abort") {
            eprintln!("[E0500] internal interpreter error (this is a bug; please report)");
            std::process::exit(1);
        }
    }));
    // Auto-detecção de bundle (deno-compile style): se o binário em execução tem
    // um payload anexado, corre o programa embebido em vez de fazer parse da CLI.
    // Assim `./build/<name>` (e `~/.ayize/bin/<name>`) correm standalone.
    match pkg::payload::detect_self() {
        Ok(Some(payload)) => return run_embedded(payload),
        Ok(None) => {}
        Err(e) => {
            eprintln!("error: this executable is damaged: {e}");
            return ExitCode::FAILURE;
        }
    }
    // `ayize` sem argumentos entra no REPL — como `python` ou `node`.
    // Assim o utilizador pode experimentar a linguagem sem subcomandos.
    if std::env::args().len() == 1 {
        return cmd_repl();
    }
    let mut cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => return unparsed(&e),
    };
    // Antes de tudo o que depende da pasta: a edição, o `[ffi]` e o ficheiro de entrada são os do membro.
    if let Err(e) = enter_member(&mut cli.cmd) {
        eprintln!("ayize: {e}");
        return ExitCode::FAILURE;
    }
    EDITION_FLAG.store(cli.edition.is_some(), std::sync::atomic::Ordering::Relaxed);
    match resolve_edition(cli.edition.as_deref()) {
        Ok(e) => ayize_sema::edition::set_current(e),
        Err(e) => {
            eprintln!("ayize: {e}");
            return ExitCode::FAILURE;
        }
    }
    match cli.cmd {
        Cmd::New { nome, lib } => report("new", cmd_new(&nome, lib)),
        Cmd::Remove { nome, .. } => report("remove", cmd_remove(&nome)),
        Cmd::Clean => report("clean", cmd_clean()),
        Cmd::Ci { offline, .. } => match ci::run(cli.edition.as_deref(), offline) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::FAILURE,
            Err(e) => report("ci", Err(e)),
        },
        Cmd::Add { nome, spec, path, git, tag, rev, offline, .. } => {
            pkg::git::set_offline(offline);
            cmd_add(&nome, spec, path, git, tag, rev)
        }
        Cmd::Run { ficheiro, jit, profile, profile_format, profile_hz, trace, time, allow_ffi, deps, .. } => {
            if time {
                ayize_interp::timing::start(process_start);
            }
            let profile = profile.map(|out| {
                let format = match profile_format {
                    ProfileFormat::Folded => ayize_interp::profile::Format::Folded,
                    ProfileFormat::Pprof => ayize_interp::profile::Format::Pprof,
                };
                Profile { out: out.unwrap_or_else(|| profile_format.default_file().into()), hz: profile_hz, format }
            });
            with_project_run(ficheiro, jit, profile.as_ref(), trace.as_deref(), allow_ffi, deps)
        }
        Cmd::Check { alvo, format, deps, .. } => with_deps(true, deps, |d| cmd_check(alvo.as_deref(), format, d)),
        Cmd::Fmt { alvo, check, .. } => cmd_fmt(alvo.as_deref(), check),
        Cmd::Fix { ficheiro, return_nil, check } => with_entry(ficheiro, |p| cmd_fix(p, check, return_nil)),
        Cmd::TestFile { dir } => testproc::worker(&dir),
        Cmd::Test { alvos, filter, tag, shard, model, jobs, timeout, fail_fast, retries, watch, leaks, procs, allow_ffi, allow_empty, member, deps, .. } => {
            if alvos.is_empty() {
                match workspace_here() {
                    Ok(Some(ws)) => return cmd_test_members(ws, model, allow_empty, fail_fast, watch),
                    Ok(None) => {}
                    Err(e) => return report("test", Err(e)),
                }
            }
            // As dependências vêm do lock, como no `run`: um clone limpo também testa.
            let deps = match resolve_deps(deps) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("ayize: {e}");
                    return ExitCode::FAILURE;
                }
            };
            if let Err(e) = set_ffi_policy(allow_ffi, deps.as_ref()) {
                eprintln!("ayize: {e}");
                return ExitCode::FAILURE;
            }
            ayize_interp::gc::set_leak_check(leaks);
            let run = testproc::RunOptions {
                procs,
                jobs: jobs.map_or_else(|| testproc::RunOptions::default().jobs, usize::from),
                select: Selection { filters: filter, tags: tag, shard, models: model },
                timeout,
                fail_fast,
                retries,
            };
            cmd_test(&alvos, &TestOptions { run, allow_empty, member }, watch)
        }
        Cmd::Serve { what, port, az } => cmd_serve(&what, port, az),
        Cmd::Completions { shell } => cmd_completions(&shell),
        Cmd::Repl => cmd_repl(),
        Cmd::Debug { dap } => {
            if dap {
                if let Err(e) = set_ffi_policy(Vec::new(), None) {
                    eprintln!("ayize: {e}");
                    return ExitCode::FAILURE;
                }
                dap::cmd_debug_dap(|p| cmd_run(p, false, None, None))
            } else {
                eprintln!("ayize debug: only the editor mode exists for now — run `ayize debug --dap` from a debugger (the VSCode extension does it)");
                ExitCode::FAILURE
            }
        }
        Cmd::Toolchain { cmd } => cmd_toolchain(cmd),
        Cmd::Build { native, ficheiro, output, cpu, target, all_targets, deps, .. } => {
            let what = match target {
                Some(t) => BuildFor::Target(t),
                None if all_targets => BuildFor::AllTargets,
                None => BuildFor::Host,
            };
            if native {
                with_deps(false, deps, |_| cmd_build_native(ficheiro, output, cpu.into(), what))
            } else {
                cmd_build(what, deps)
            }
        }
        Cmd::Install { path, deps } => cmd_install(path, deps),
        Cmd::Update { offline, .. } => cmd_update(offline),
        Cmd::Vendor { deps } => cmd_vendor(deps),
        Cmd::Tree { deps } => cmd_tree(deps),
        Cmd::Doctor => doctor::cmd_doctor(),
        Cmd::Publish { tag, push } => cmd_publish(tag, push),
        Cmd::Bench { ficheiro, comandos, opts } => cmd_bench(ficheiro, comandos, *opts),
        Cmd::Lint { alvo, format, deps, .. } => with_deps(true, deps, |d| cmd_lint(alvo.as_deref(), format, d)),
        Cmd::Doc { out } => cmd_doc(&out),
    }
}

/// Corre um programa embebido (o payload deste executável), a partir da memória: não escreve no disco.
fn run_embedded(payload: pkg::payload::Payload) -> ExitCode {
    let files = payload.files.into_iter().map(|f| (f.name, f.data)).collect();
    let entry = ayize_interp::sources::mount(files, payload.deps.into_iter().collect(), &payload.entry);
    // A lista que o projecto tinha no `ayize build`. Os caminhos relativos contam a partir da pasta do
    // executável: a do projecto pode já não existir, e a actual é de quem o corre.
    let allow = payload
        .manifest
        .as_deref()
        .and_then(|b| std::str::from_utf8(b).ok())
        .and_then(|s| pkg::Manifest::parse(s).ok())
        .map(|m| m.ffi_allow)
        .unwrap_or_default();
    let base = std::env::current_exe().ok().and_then(|p| p.parent().map(Into::into)).unwrap_or_default();
    ayize_ffi::policy::set(ayize_ffi::policy::Policy { base, allow, needs: Vec::new(), bundled: true });
    cmd_run(&entry.to_string_lossy(), false, None, None)
}

/// Os valores do `--cpu`.
#[derive(Clone, Copy, clap::ValueEnum)]
enum CpuArg {
    Base,
    Native,
}

impl From<CpuArg> for ayize_target::Cpu {
    fn from(c: CpuArg) -> Self {
        match c {
            CpuArg::Base => ayize_target::Cpu::Base,
            CpuArg::Native => ayize_target::Cpu::Native,
        }
    }
}

/// Os valores do `--profile-format`.
#[derive(Clone, Copy, clap::ValueEnum)]
enum ProfileFormat {
    Folded,
    Pprof,
}

impl ProfileFormat {
    fn default_file(self) -> &'static str {
        match self {
            ProfileFormat::Folded => "perfil.folded",
            ProfileFormat::Pprof => "perfil.pb",
        }
    }
}

/// Os valores do `--format` do `check` e do `lint`.
#[derive(Clone, Copy, PartialEq, clap::ValueEnum)]
enum OutputFormat {
    Text,
    Json,
}

/// O que o `ayize run --profile` pediu.
struct Profile {
    out: std::path::PathBuf,
    hz: u32,
    format: ayize_interp::profile::Format,
}

/// `ayize run` com consciência de projecto: se corre o entry de um projecto (sem
/// ficheiro explícito), resolve as dependências (lock+cache) e exporta o
/// `AYIZE_MODULE_PATH` para o interpretador antes de correr.
fn with_project_run(
    ficheiro: Option<String>,
    jit: bool,
    profile: Option<&Profile>,
    trace: Option<&std::path::Path>,
    allow_ffi: Vec<String>,
    flags: DepFlags,
) -> ExitCode {
    let resolved = if ficheiro.is_none() || flags.any() { resolve_deps(flags) } else { Ok(None) };
    let resolved = match resolved {
        Ok(r) => r,
        Err(e) => {
            eprintln!("ayize: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = set_ffi_policy(allow_ffi, resolved.as_ref()) {
        eprintln!("ayize: {e}");
        return ExitCode::FAILURE;
    }
    with_entry(ficheiro, |p| cmd_run(p, jit, profile, trace))
}

/// O `--edition` foi dado: vale para todos os membros.
static EDITION_FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Passa para a pasta do membro que o comando escolhe: o do `-p` ou, na raiz de um workspace, o único
/// programa para o `run` e o `build`. Os caminhos já escritos nas flags continuam a contar a partir de onde
/// se chamou.
fn enter_member(cmd: &mut Cmd) -> Result<(), String> {
    use std::path::PathBuf;
    let (flag, target, program) = match &*cmd {
        Cmd::Run { pkg, ficheiro, .. } | Cmd::Build { pkg, ficheiro, .. } => (pkg, ficheiro.as_ref(), true),
        Cmd::Check { pkg, alvo, .. } | Cmd::Lint { pkg, alvo, .. } | Cmd::Fmt { pkg, alvo, .. } => {
            (pkg, alvo.as_ref(), false)
        }
        Cmd::Test { pkg, alvos, .. } => (pkg, alvos.first(), false),
        Cmd::Add { pkg, .. } | Cmd::Remove { pkg, .. } | Cmd::Update { pkg, .. } | Cmd::Ci { pkg, .. } => (pkg, None, false),
        _ => return Ok(()),
    };
    if let (Some(p), Some(t)) = (&flag.package, target) {
        return Err(format!("choose a member (`-p {p}`) or a path (`{t}`), not both"));
    }
    if target.is_some() || (flag.package.is_none() && !program) {
        return Ok(());
    }
    let project = match pkg::find_project_root() {
        Some(root) => Project::open(&root)?,
        None if flag.package.is_some() => return Err("not inside a project (no Ayize.toml)".to_string()),
        None => return Ok(()),
    };
    let here = std::env::current_dir().map_err(|e| e.to_string())?;
    match &flag.package {
        Some(name) => project.enter(name)?,
        None if project.all() => project.enter(project.only_program()?)?,
        None => return Ok(()),
    }
    let from_here = |p: &mut PathBuf| *p = here.join(&p);
    match cmd {
        Cmd::Run { profile, profile_format, trace, .. } => {
            if let Some(out) = profile {
                from_here(out.get_or_insert_with(|| profile_format.default_file().into()));
            }
            trace.iter_mut().for_each(from_here);
        }
        Cmd::Build { output: Some(o), .. } => *o = here.join(&*o).to_string_lossy().into_owned(),
        // No `Ayize.toml`, o caminho conta a partir da pasta do membro.
        Cmd::Add { path: Some(p), .. } if std::path::Path::new(&*p).is_relative() => {
            let member = std::env::current_dir().and_then(|d| d.canonicalize()).map_err(|e| e.to_string())?;
            let dir = here.join(&*p).canonicalize().map_err(|_| format!("there is no folder `{p}`"))?;
            *p = pkg::workspace::relative(&member, &dir);
        }
        _ => {}
    }
    Ok(())
}

/// O que fazer com argumentos que não são os de nenhum comando: uma extensão com esse nome, ou o erro do clap,
/// que sugere o comando parecido. Os comandos do `ayize` ganham sempre.
fn unparsed(e: &clap::Error) -> ExitCode {
    use clap::{error::{ContextKind, ContextValue, ErrorKind}, CommandFactory};
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let builtin = args.first().is_some_and(|a| a == "help" || Cli::command().find_subcommand(a).is_some());
    if !builtin {
        if let Some(code) = extension::run(&args) {
            return code;
        }
    }
    if let (ErrorKind::InvalidSubcommand, Some(ContextValue::String(name))) = (e.kind(), e.get(ContextKind::InvalidSubcommand)) {
        if extension::find(name.as_ref()).is_some() {
            eprintln!("ayize: `{name}` is an extension, and would not receive the flags before its name\n  hint: write `ayize {name}` first");
            return ExitCode::from(2);
        }
    }
    e.exit()
}

/// O workspace, se se está na raiz dele e o comando é para todos os membros.
fn workspace_here() -> Result<Option<Project>, String> {
    let Some(root) = pkg::find_project_root() else { return Ok(None) };
    Ok(Some(Project::open(&root)?).filter(Project::all))
}

/// Resolve as dependências do projecto onde se está e diz ao interpretador onde estão
/// (`AYIZE_MODULE_PATH`). `None` fora de um projecto, ou se ele não tiver dependências. Na raiz de um
/// workspace, as de todos os membros.
fn resolve_deps(flags: DepFlags) -> Result<Option<pkg::Resolution>, String> {
    let Some(root) = pkg::find_project_root() else { return Ok(None) };
    let project = Project::open(&root)?;
    if !project.has_deps() {
        return Ok(None);
    }
    pkg::git::set_offline(flags.offline);
    let res = pkg::resolve_and_lock(&project, flags.locked).map_err(|e| format!("dependency resolution failed: {e}"))?;
    let res = match project.current() {
        Some(m) if !project.all() => res.scope(&m.manifest.name),
        _ => res,
    };
    std::env::set_var(pkg::MODULE_PATH_ENV, pkg::module_path_env(&res));
    Ok(Some(res))
}

/// Corre um comando que não precisa sempre das dependências: resolve-as antes se `needed`, ou se uma das
/// flags pedir uma garantia sobre elas (que assim vale também com um ficheiro explícito).
fn with_deps(needed: bool, flags: DepFlags, run: impl FnOnce(Option<&pkg::Resolution>) -> ExitCode) -> ExitCode {
    let mut deps = None;
    if needed || flags.any() {
        deps = match resolve_deps(flags) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("ayize: {e}");
                return ExitCode::FAILURE;
            }
        };
    }
    run(deps.as_ref())
}

/// Fixa que bibliotecas nativas o programa pode carregar (AEP-0037): as do `[ffi] allow` do projecto
/// onde se está, como a edição, mais as do `--allow-ffi`. As dependências só contribuem com o que
/// pedem, para a mensagem de erro dizer quem pediu.
fn set_ffi_policy(flag: Vec<String>, deps: Option<&pkg::Resolution>) -> Result<(), String> {
    for f in &flag {
        ayize_ffi::policy::check_entry(f).map_err(|e| format!("--allow-ffi: {e}"))?;
    }
    let mut allow = flag;
    let cwd = std::env::current_dir().unwrap_or_default();
    let root = pkg::find_project_root();
    if let Some(root) = &root {
        allow.extend(pkg::manifest::read_ffi_allow(&root.join("Ayize.toml"))?);
    }
    ayize_ffi::policy::set(ayize_ffi::policy::Policy {
        base: root.unwrap_or(cwd),
        allow,
        needs: deps.map(pkg::Resolution::ffi_needs).unwrap_or_default(),
        bundled: false,
    });
    Ok(())
}

/// Mostra as bibliotecas nativas que as dependências pedem e o projecto ainda não autorizou, com a
/// linha a copiar. Só mostra: autorizar é uma decisão de quem corre o programa.
fn print_ffi_requests(root: &std::path::Path, res: &pkg::Resolution) {
    let Ok(m) = pkg::Manifest::load(&root.join("Ayize.toml")) else { return };
    let missing: Vec<_> = res.ffi_needs().into_iter().filter(|(_, lib)| !m.ffi_allow.contains(lib)).collect();
    if missing.is_empty() {
        return;
    }
    let mut allow = m.ffi_allow;
    for (pkg, lib) in &missing {
        println!("note: package `{pkg}` asks to load the native library `{lib}`, which can crash or corrupt the process");
        if !allow.contains(lib) {
            allow.push(lib.clone());
        }
    }
    println!("  it is not allowed yet. To allow it, set in Ayize.toml:\n      [ffi]\n      allow = {allow:?}");
}

#[cfg(target_family = "wasm")]
fn cmd_repl() -> ExitCode {
    eprintln!("ayize: this WebAssembly runtime has no program inside, and it has no REPL\n  fix: build one with `ayize build --target wasm`");
    ExitCode::FAILURE
}

/// `ayize repl` — loop interativo read-eval-print com readline completo (rustyline).
/// Arrow keys, histórico persistente (~/.ayize/repl_history), Ctrl-R, etc.
#[cfg(not(target_family = "wasm"))]
fn cmd_repl() -> ExitCode {
    use rustyline::{DefaultEditor, error::ReadlineError};

    if let Err(e) = set_ffi_policy(Vec::new(), None) {
        eprintln!("ayize: {e}");
        return ExitCode::FAILURE;
    }
    let g = ayize_interp::repl_env();
    let base = std::env::current_dir().ok();
    println!(
        "Ayize {} — REPL.  :help · :quit · ↑↓ histórico · Ctrl-R pesquisa",
        env!("CARGO_PKG_VERSION")
    );

    let history_path = dirs_home().map(|h| h.join(".ayize").join("repl_history"));
    let mut rl = DefaultEditor::new().expect("rustyline");
    if let Some(ref hp) = history_path {
        let _ = rl.load_history(hp);
    }

    let mut buffer = String::new();
    loop {
        let prompt = if buffer.is_empty() { "ayize> " } else { "  ...  " };
        match rl.readline(prompt) {
            Ok(line) => {
                if !line.trim().is_empty() {
                    let _ = rl.add_history_entry(line.as_str());
                }
                if buffer.is_empty() {
                    match line.trim() {
                        ":quit" | ":q" | ":exit" => break,
                        ":help" => {
                            println!("  Código Ayize directo — sem fn main() necessário:");
                            println!("    let x = 42            variável");
                            println!("    fn dobro(n: int) -> int {{ return n * 2 }}   função");
                            println!("    dobro(x)                      avalia");
                            println!("    import math           stdlib");
                            println!("    train clf {{ ... }}    AI-native");
                            println!("  ↑↓ histórico  Ctrl-R pesquisa  :quit  Ctrl-D EOF");
                            continue;
                        }
                        "" => continue,
                        _ => {}
                    }
                }
                buffer.push_str(&line);
                buffer.push('\n');
                if ayize_interp::needs_more(&buffer) { continue; }
                let input = std::mem::take(&mut buffer);
                let errors = ayize_driver::signature_errors(&input);
                if !errors.is_empty() {
                    for d in &errors {
                        let ctx = ayize_lexer::fmt_source_context(&input, d.span_start.unwrap_or(0), d.span_end.unwrap_or(0), "<repl>");
                        eprintln!("{ctx}\n[{}] {}", d.code, d.msg);
                    }
                    continue;
                }
                match ayize_interp::repl_eval(&g, &input, base.as_deref()) {
                    Ok(Some(v)) => println!("{}", ayize_interp::value::display(&v)),
                    Ok(None) => {}
                    Err(e) => eprintln!("{e}"),
                }
            }
            Err(ReadlineError::Interrupted) => {
                buffer.clear();
                eprintln!("^C");
            }
            Err(ReadlineError::Eof) => { println!(); break; }
            Err(_) => break,
        }
    }
    if let Some(ref hp) = history_path {
        let _ = std::fs::create_dir_all(hp.parent().unwrap());
        let _ = rl.save_history(hp);
    }
    ExitCode::SUCCESS
}

fn dirs_home() -> Option<std::path::PathBuf> {
    ayize_target::home_dir()
}


/// Documentação da linguagem, embebida no binário (servida por `ayize serve doc`).
const DOC_HTML: &str = include_str!("../doc/index.html");

/// Documentação de internals Rust, embebida no binário (servida por `ayize serve dev`).
const DEV_HTML: &str = include_str!("../doc/dev.html");

/// Estilo e comportamento partilhados pelas duas páginas.
const DOC_CSS: &str = include_str!("../doc/doc.css");
const DOC_JS: &str = include_str!("../doc/doc.js");
const DOC_SEARCH: &str = include_str!("../doc/search.js");

/// Resposta HTTP completa a um pedido da documentação. `request` é o início do pedido
/// (basta a primeira linha), `html` a página servida em `/`.
///
/// A versão mostrada na página vem do binário (`{{VERSION}}`): escrita à mão no HTML,
/// ficava para trás a cada release.
fn doc_response(request: &str, html: &str, az: bool) -> String {
    let target = request.split_whitespace().nth(1).unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let (status, mime, body) = match path {
        // `--az`: o doc.js lê o parâmetro e mostra o painel .az.
        "/" | "/index.html" if az && query.is_empty() => {
            return "HTTP/1.1 302 Found\r\nLocation: /?az=1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
        }
        "/" | "/index.html" => ("200 OK", "text/html", html.replace("{{VERSION}}", env!("CARGO_PKG_VERSION"))),
        "/doc.css" => ("200 OK", "text/css", DOC_CSS.to_string()),
        "/doc.js" => ("200 OK", "text/javascript", DOC_JS.to_string()),
        "/search.js" => ("200 OK", "text/javascript", DOC_SEARCH.to_string()),
        // `/en/`: a documentação da linguagem noutro idioma. Os internals só existem em português.
        p if html == DOC_HTML && doc_i18n::page(html, p.trim_matches('/')).is_some() => {
            if !p.ends_with('/') {
                return format!("HTTP/1.1 302 Found\r\nLocation: {p}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
            let page = doc_i18n::page(html, p.trim_matches('/')).unwrap_or(html);
            ("200 OK", "text/html", page.replace("{{VERSION}}", env!("CARGO_PKG_VERSION")))
        }
        _ => ("404 Not Found", "text/plain", "404: a documentação está em /\n".to_string()),
    };
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// `ayize serve doc|dev [--port N] [--az]`
///
/// Serve documentação num servidor HTTP local mínimo (sem dependências) e mantém-se
/// a correr até Ctrl-C. O conteúdo está embebido no binário — funciona em qualquer
/// instalação sem precisar do repositório.
///
/// - `doc` → documentação da linguagem (referência + stdlib).
/// - `dev` → internals Rust (como a Ayize é construída), com código real dos crates.
/// - `dev --az` → igual mas com o painel de exemplos .az activo por defeito
///   (redirecciona `/` para `/?az=1`).
fn cmd_serve(what: &str, port: u16, az: bool) -> ExitCode {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let (html, label, az) = match what {
        "doc" => (DOC_HTML, "linguagem", false),
        "dev" => (DEV_HTML, "internals Rust", az),
        other => {
            eprintln!("ayize serve: '{other}' não reconhecido. Use `doc` ou `dev`.");
            eprintln!("  ayize serve doc              — documentação da linguagem");
            eprintln!("  ayize serve dev              — internals Rust");
            eprintln!("  ayize serve dev --az         — internals com exemplos .az");
            return ExitCode::FAILURE;
        }
    };

    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("ayize serve: não foi possível ligar 127.0.0.1:{port}: {e}");
            return ExitCode::FAILURE;
        }
    };

    let az_suffix = if az { "?az=1" } else { "" };
    println!("Ayize {label}  →  http://127.0.0.1:{port}/{az_suffix}   (Ctrl-C para parar)");

    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        // Uma thread por ligação: os browsers abrem ligações de reserva sem mandar nada, e
        // uma dessas prenderia as outras. O prazo de leitura liberta-as.
        std::thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
            let mut buf = [0u8; 2048];
            let Ok(n) = stream.read(&mut buf) else { return };
            if n > 0 {
                let request = String::from_utf8_lossy(&buf[..n]);
                let _ = stream.write_all(doc_response(&request, html, az).as_bytes());
            }
        });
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
    local subs="new add remove run repl debug check fmt fix test bench lint doc build install update vendor clean tree doctor publish serve ci completions help"
    if [ "$COMP_CWORD" -eq 1 ]; then
        COMPREPLY=( $(compgen -W "$subs --help --version" -- "$cur") )
        return 0
    fi
    case "${COMP_WORDS[1]}" in
        new)         COMPREPLY=( $(compgen -W "--lib" -- "$cur") ) ;;
        add)         COMPREPLY=( $(compgen -W "--path --git --tag --rev --offline -p" -- "$cur") ) ;;
        run)         COMPREPLY=( $(compgen -W "--jit --profile --profile-format --profile-hz --trace --time --offline --locked -p" -- "$cur") $(compgen -f -X '!*.az' -- "$cur") ) ;;
        build)       COMPREPLY=( $(compgen -W "--native -o --output --target --all-targets --cpu --offline --locked -p" -- "$cur") $(compgen -f -X '!*.az' -- "$cur") ) ;;
        remove|update) COMPREPLY=( $(compgen -W "-p" -- "$cur") ) ;;
        fmt)         COMPREPLY=( $(compgen -W "--check -p" -- "$cur") $(compgen -f -X '!*.az' -- "$cur") ) ;;
        fix)         COMPREPLY=( $(compgen -W "--check" -- "$cur") $(compgen -f -X '!*.az' -- "$cur") ) ;;
        ci)          COMPREPLY=( $(compgen -W "--offline -p" -- "$cur") ) ;;
        install|vendor|tree) COMPREPLY=( $(compgen -W "--offline --locked" -- "$cur") ) ;;
        check|lint)  COMPREPLY=( $(compgen -W "--format --offline --locked -p" -- "$cur") $(compgen -f -X '!*.az' -- "$cur") ) ;;
        test)        COMPREPLY=( $(compgen -W "--offline --locked -p" -- "$cur") $(compgen -f -X '!*.az' -- "$cur") ) ;;
        bench)       COMPREPLY=( $(compgen -W "--offline --locked" -- "$cur") $(compgen -f -X '!*.az' -- "$cur") ) ;;
        publish)     COMPREPLY=( $(compgen -W "--tag --push" -- "$cur") ) ;;
        doc)         COMPREPLY=( $(compgen -W "--out" -- "$cur") ) ;;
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
subs=('new:criar projecto' 'add:adicionar dependência' 'remove:tirar dependência' 'run:correr .az' 'repl:REPL interativo' 'debug:depurador (DAP)' 'check:analisar' 'fmt:formatar' 'fix:migrar type→struct+impl' 'test:correr testes' 'ci:fmt --check, lint e test' 'bench:benchmarks' 'lint:linter' 'doc:gerar referência' 'build:executável self-contained' 'install:instalar' 'update:subir versões das deps' 'vendor:copiar deps para vendor/' 'clean:apagar build/ e ayize_modules/' 'tree:grafo de deps' 'doctor:verificar a instalação' 'publish:tag git' 'serve:servir doc' 'completions:gerar auto-completar')
if (( CURRENT == 2 )); then
    _describe 'comando' subs
    return
fi
case ${words[2]} in
    new)         _arguments '--lib[criar biblioteca]' ;;
    add)         _arguments '-p[membro do workspace]:membro:' '--path[caminho local]:dir:_files -/' '--git[url git]:' '--tag[tag semver]:' '--rev[commit]:' '--offline[sem rede]' ;;
    run)         _arguments '-p[membro do workspace]:membro:' '--jit[backend JIT]' '--offline[sem rede]' '--locked[lock fixo]' '*:ficheiro:_files -g "*.az"' ;;
    build)       _arguments '-p[membro do workspace]:membro:' '--native[binário nativo AOT]' '-o[output]:bin:_files' '--output[output]:bin:_files' '--target[alvo]:alvo:(linux-x64 linux-arm64 macos-arm64 macos-x64 windows-x64 wasm)' '--all-targets[todos os alvos instalados]' '--cpu[CPU]:cpu:(base native)' '--offline[sem rede]' '--locked[lock fixo]' '*:ficheiro:_files -g "*.az"' ;;
    fmt)         _arguments '-p[membro do workspace]:membro:' '--check[so verifica]' '*:ficheiro:_files -g "*.az"' ;;
    remove|update) _arguments '-p[membro do workspace]:membro:' ;;
    fix)         _arguments '--check[só mostra o diff]' '*:ficheiro:_files -g "*.az"' ;;
    ci)          _arguments '-p[membro do workspace]:membro:' '--offline[sem rede]' ;;
    install|vendor|tree) _arguments '--offline[sem rede]' '--locked[lock fixo]' ;;
    check|lint)  _arguments '-p[membro do workspace]:membro:' '--format[formato]:formato:(text json)' '--offline[sem rede]' '--locked[lock fixo]' '*:ficheiro:_files -g "*.az"' ;;
    test)        _arguments '-p[membro do workspace]:membro:' '--offline[sem rede]' '--locked[lock fixo]' '*:ficheiro:_files -g "*.az"' ;;
    bench)       _arguments '--offline[sem rede]' '--locked[lock fixo]' '*:ficheiro:_files -g "*.az"' ;;
    publish)     _arguments '--tag[tag]:' '--push[empurra]' ;;
    doc)         _arguments '--out[diretório]:dir:_files -/' ;;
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
complete -c ayize -n __fish_use_subcommand -a debug       -d 'depurador (DAP)'
complete -c ayize -n __fish_use_subcommand -a check       -d 'analisar'
complete -c ayize -n __fish_use_subcommand -a fmt         -d 'formatar'
complete -c ayize -n __fish_use_subcommand -a fix         -d 'migrar type→struct+impl'
complete -c ayize -n __fish_use_subcommand -a test        -d 'correr testes'
complete -c ayize -n __fish_use_subcommand -a ci          -d 'fmt --check, lint e test'
complete -c ayize -n __fish_use_subcommand -a bench       -d 'benchmarks'
complete -c ayize -n __fish_use_subcommand -a lint        -d 'linter estático'
complete -c ayize -n __fish_use_subcommand -a doc         -d 'gerar referência'
complete -c ayize -n __fish_use_subcommand -a build       -d 'executável self-contained'
complete -c ayize -n __fish_use_subcommand -a install     -d 'instalar binário'
complete -c ayize -n __fish_use_subcommand -a update      -d 'subir versões das deps'
complete -c ayize -n __fish_use_subcommand -a vendor      -d 'copiar deps para vendor/'
complete -c ayize -n __fish_use_subcommand -a remove      -d 'tirar dependência'
complete -c ayize -n __fish_use_subcommand -a clean       -d 'apagar build/ e ayize_modules/'
complete -c ayize -n __fish_use_subcommand -a doctor      -d 'verificar a instalação'
complete -c ayize -n __fish_use_subcommand -a tree        -d 'grafo de deps'
complete -c ayize -n __fish_use_subcommand -a publish     -d 'criar tag git'
complete -c ayize -n __fish_use_subcommand -a serve       -d 'servir doc'
complete -c ayize -n __fish_use_subcommand -a completions -d 'gerar auto-completar'
complete -c ayize -n '__fish_seen_subcommand_from new' -l lib    -d 'criar biblioteca'
complete -c ayize -n '__fish_seen_subcommand_from add' -l path   -d 'caminho local'
complete -c ayize -n '__fish_seen_subcommand_from add' -l git    -d 'url git'
complete -c ayize -n '__fish_seen_subcommand_from add' -l tag    -d 'tag semver'
complete -c ayize -n '__fish_seen_subcommand_from add' -l rev    -d 'commit'
complete -c ayize -n '__fish_seen_subcommand_from add run test check lint ci build install vendor tree bench' -l offline -d 'sem rede'
complete -c ayize -n '__fish_seen_subcommand_from run test check lint build install vendor tree bench' -l locked -d 'não muda o Ayize.lock'
complete -c ayize -n '__fish_seen_subcommand_from add remove update run build check lint fmt test ci' -s p -l package -d 'membro do workspace' -x
complete -c ayize -n '__fish_seen_subcommand_from check lint' -l format -d 'text ou json' -xa 'text json'
complete -c ayize -n '__fish_seen_subcommand_from run' -l jit   -d 'backend JIT'
complete -c ayize -n '__fish_seen_subcommand_from build' -l native -d 'binário nativo AOT'
complete -c ayize -n '__fish_seen_subcommand_from build' -s o -l output -d 'output' -r
complete -c ayize -n '__fish_seen_subcommand_from build' -l target -d 'alvo' -xa 'linux-x64 linux-arm64 macos-arm64 macos-x64 windows-x64 wasm'
complete -c ayize -n '__fish_seen_subcommand_from build' -l all-targets -d 'todos os alvos instalados'
complete -c ayize -n '__fish_seen_subcommand_from fmt' -l check -d 'so verifica'
complete -c ayize -n '__fish_seen_subcommand_from fix' -l check -d 'só mostra o diff'
complete -c ayize -n '__fish_seen_subcommand_from publish' -l tag  -d 'tag'
complete -c ayize -n '__fish_seen_subcommand_from publish' -l push -d 'empurra tags'
complete -c ayize -n '__fish_seen_subcommand_from doc' -l out   -d 'diretório'
complete -c ayize -n '__fish_seen_subcommand_from serve' -a doc
complete -c ayize -n '__fish_seen_subcommand_from completions' -a 'bash zsh fish'
complete -c ayize -n '__fish_seen_subcommand_from run check test fmt fix bench lint' -a '(__fish_complete_suffix .az)'
"#;

/// Os `.az` de uma pasta, recursivamente, pela ordem do caminho (o `read_dir` não tem ordem). Ficam de
/// fora as dependências, os artefactos, o que está escondido e as ligações simbólicas.
fn collect_az(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("could not read `{}`: {e}", dir.display());
    let mut entries = std::fs::read_dir(dir).map_err(fail)?.collect::<Result<Vec<_>, _>>().map_err(fail)?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let kind = e.file_type().map_err(fail)?;
        if kind.is_dir() && !name.starts_with('.') && !["ayize_modules", "vendor", "build"].contains(&name.as_str()) {
            collect_az(&e.path(), out)?;
        } else if kind.is_file() && name.ends_with(".az") {
            out.push(e.path());
        }
    }
    Ok(())
}

/// Os ficheiros `.az` de um projecto: `src/` (ou a pasta do ficheiro de entrada) e `tests/`.
fn project_sources(root: &std::path::Path) -> Result<Vec<std::path::PathBuf>, String> {
    let mut files = Vec::new();
    for dir in ["src", "tests"] {
        if root.join(dir).is_dir() {
            collect_az(&root.join(dir), &mut files)?;
        }
    }
    // um projecto pode ter a entrada fora de `src/`.
    let entry = root.join(pkg::Manifest::load_project(&root.join("Ayize.toml"))?.entry_file());
    if entry.is_file() && !files.contains(&entry) {
        files.insert(0, entry);
    }
    Ok(files)
}

struct TestOptions {
    run: testproc::RunOptions,
    /// Não encontrar testes é sucesso.
    allow_empty: bool,
    /// Um membro, a pedido da raiz do workspace.
    member: bool,
}

/// O código com que o `ayize test` de um membro diz à raiz do workspace que o `--filter` e o `--tag` não
/// escolheram nenhum teste dele: só é um erro se não escolherem nenhum em todo o workspace.
const NO_MATCH: u8 = 3;

/// `ayize test` na raiz de um workspace: um `ayize test -p` por membro, com as mesmas opções. Num processo só
/// dele, cada um tem a sua pasta, as suas dependências e o seu `[ffi] allow`, como se se lá estivesse.
fn cmd_test_members(ws: Project, model: bool, allow_empty: bool, fail_fast: bool, watch: bool) -> ExitCode {
    let root = ws.root.clone();
    // A lista de membros pode mudar entre duas voltas; se a nova não se ler, vigia-se a que havia.
    let ws = std::cell::RefCell::new(ws);
    repeat(
        watch,
        || {
            let mut files = vec![root.join("Ayize.toml")];
            ws.borrow().members.iter().for_each(|m| package_files(&m.dir, &mut files));
            stamps(files)
        },
        || {
            let result = Project::open(&root).and_then(|now| {
                *ws.borrow_mut() = now;
                test_members(&ws.borrow(), model, allow_empty, fail_fast)
            });
            report("test", result)
        },
    )
}

/// Como se escreve um caso do `ayize test --model`.
const MODEL_HINT: &str = "write a `@model fn name() -> ModelCase` in a test file";

fn test_members(ws: &Project, model: bool, allow_empty: bool, fail_fast: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("could not find the ayize executable: {e}"))?;
    let (mut ran, mut unmatched, mut failed) = (0, 0, None::<Vec<&str>>);
    let mut members = ws.members.iter();
    for m in members.by_ref() {
        let name = m.manifest.name.as_str();
        // Um ficheiro que não se lê conta: é o processo do membro que diz porquê.
        let has_tests = project_sources(&m.dir)?
            .iter()
            .any(|f| ayize_driver::scan_tests(&f.to_string_lossy()).map_or(true, |(run, has)| match model {
                true => !run.models.is_empty(),
                false => has || run.is_suite || run.ignored_main,
            }));
        if !has_tests {
            eprintln!("{name}: no {}", if model { "model cases" } else { "tests" });
            continue;
        }
        eprintln!("{name}:");
        let status = std::process::Command::new(&exe)
            // É a raiz que vigia: um membro à espera de mudanças não deixava correr os outros.
            .args(std::env::args_os().skip(1).filter(|a| a != "--watch"))
            .args(["--member", "-p", name])
            .status()
            .map_err(|e| format!("could not start `{}`: {e}", exe.display()))?;
        if status.code() == Some(i32::from(NO_MATCH)) {
            unmatched += 1;
            continue;
        }
        ran += 1;
        if !status.success() {
            failed.get_or_insert_with(Vec::new).push(name);
            if fail_fast {
                break;
            }
        }
    }
    if let Some(failed) = failed {
        let left: Vec<&str> = members.map(|m| m.manifest.name.as_str()).collect();
        let left = if left.is_empty() { String::new() } else { format!("\n  hint: `--fail-fast` left out: {}", left.join(", ")) };
        return Err(format!("failed in: {}{left}", failed.join(", ")));
    }
    if ran > 0 || allow_empty {
        return Ok(());
    }
    Err(if unmatched > 0 {
        "no test in this workspace matches the `--filter` and `--tag` given".to_string()
    } else if model {
        format!("no model cases found in this workspace\n  hint: {MODEL_HINT}")
    } else {
        "no tests found in this workspace\n  hint: write `fn test_*()`; `--allow-empty` accepts a run without tests".to_string()
    })
}

/// `I/N`, com `1 <= I <= N`.
fn parse_shard(s: &str) -> Result<(u32, u32), String> {
    let parts = s.split_once('/').and_then(|(i, n)| Some((i.parse().ok()?, n.parse().ok()?)));
    match parts {
        Some((i, n)) if (1..=n).contains(&i) => Ok((i, n)),
        _ => Err("write it as I/N, with I from 1 to N, e.g. `1/4`".to_string()),
    }
}

/// Os ficheiros de `ayize test`, sem repetidos e pela ordem pedida. Sem `targets`, os do projecto.
fn test_files(targets: &[String]) -> Result<Vec<std::path::PathBuf>, String> {
    if targets.is_empty() {
        return project_sources(std::path::Path::new(""));
    }
    let mut files = Vec::new();
    for t in targets.iter().map(std::path::Path::new) {
        if t.is_dir() {
            collect_az(t, &mut files)?;
        } else {
            files.push(t.to_path_buf());
        }
    }
    let mut seen = std::collections::HashSet::new();
    files.retain(|f| seen.insert(f.canonicalize().unwrap_or_else(|_| f.clone())));
    Ok(files)
}

fn cmd_test(targets: &[String], opts: &TestOptions, watch: bool) -> ExitCode {
    if targets.is_empty() {
        // Da raiz, para que os caminhos que os testes abrem não dependam de onde se chama.
        let root = pkg::find_project_root().ok_or_else(|| {
            "no file given and no Ayize.toml here or above\n  \
             → pass a file or a folder (e.g. `ayize test tests/`) or run inside a project"
                .to_string()
        });
        let entered = root.and_then(|r| std::env::set_current_dir(&r).map_err(|e| format!("could not enter `{}`: {e}", r.display())));
        if let Err(e) = entered {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }
    let what = if targets.is_empty() { "this project".to_string() } else { targets.join(", ") };
    repeat(watch, || watched(targets), || match test_files(targets) {
        Ok(files) => run_test_files(&files, &what, opts),
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    })
}

/// Corre uma vez; com `watch`, volta a correr sempre que `state` muda, até ao Ctrl-C.
fn repeat(watch: bool, state: impl Fn() -> Stamps, run: impl Fn() -> ExitCode) -> ExitCode {
    loop {
        // Antes de correr: o que mudar durante os testes também conta.
        let before = watch.then(&state);
        let code = run();
        let Some(before) = before else { return code };
        eprintln!("\nwaiting for changes (Ctrl-C to stop)");
        while state() == before {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        if stderr_is_tty() {
            eprint!("\x1b[2J\x1b[H");
        }
    }
}

type Stamps = Vec<(std::path::PathBuf, Option<(std::time::SystemTime, u64)>)>;

/// A data e o tamanho de cada ficheiro.
fn stamps(mut files: Vec<std::path::PathBuf>) -> Stamps {
    files.sort();
    files.dedup();
    let stamp = |f: &std::path::Path| std::fs::metadata(f).and_then(|m| Ok((m.modified()?, m.len()))).ok();
    files.into_iter().map(|f| { let s = stamp(&f); (f, s) }).collect()
}

/// O `Ayize.toml` de um pacote e os `.az` de `src/` e `tests/` (os testes importam-nos).
fn package_files(root: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
    files.push(root.join("Ayize.toml"));
    for dir in ["src", "tests"].map(|d| root.join(d)).iter().filter(|d| d.is_dir()) {
        // Uma pasta que desapareça a meio da leitura vê-se na volta seguinte.
        let _ = collect_az(dir, files);
    }
}

/// O que o `--watch` vigia: os `.az` pedidos e os ficheiros do projecto.
fn watched(targets: &[String]) -> Stamps {
    let mut files = test_files(targets).unwrap_or_default();
    if let Some(root) = pkg::find_project_root() {
        package_files(&root, &mut files);
    }
    // Um ficheiro solto importa os módulos da sua pasta.
    for dir in targets.iter().map(std::path::Path::new).filter(|t| !t.is_dir()).filter_map(|t| t.parent()) {
        let dir = if dir.as_os_str().is_empty() { std::path::Path::new(".") } else { dir };
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            files.extend(Some(e.path()).filter(|p| p.extension().is_some_and(|x| x == "az")));
        }
    }
    stamps(files)
}

/// Corre os testes de cada ficheiro e escreve o relatório. Um ficheiro que não
/// carrega é uma falha, e os outros correm na mesma.
fn run_test_files(files: &[std::path::PathBuf], what: &str, opts: &TestOptions) -> ExitCode {
    let start = std::time::Instant::now();
    let mut results: Vec<TestOutcomeV2> = Vec::new();
    // (primeiro resultado do ficheiro, caminho): os cabeçalhos do relatório.
    let mut headers: Vec<(usize, String)> = Vec::new();
    let mut broken = 0usize;
    let (mut filtered, mut other_shards, mut stopped) = (0usize, 0usize, false);
    let not_run = testproc::run_files(files, &opts.run, |file, run| {
        let path = file.to_string_lossy();
        let mut file_run = match run {
            Ok(r) => r,
            Err(e) => {
                // os erros de sintaxe já trazem o ficheiro; os de carregamento (E0426, …) não.
                let msg = fmt_driver_error(&path, DriverError::Parse(e));
                eprintln!("{}", if msg.contains(&*path) { msg } else { format!("{path}: {msg}") });
                broken += 1;
                return;
            }
        };
        file_run.print_output();
        filtered += file_run.filtered;
        other_shards += file_run.other_shards;
        stopped |= file_run.stopped;
        let run = file_run.run;
        let models = opts.run.select.models;
        if run.ignored_main && !models {
            eprintln!(
                "warning: {path}: `fn main()` is not run by `ayize test`\n  hint: move its `test.*` calls to the \
                 top level of a file without `main`, or into a `fn test_*()`"
            );
        }
        if run.is_suite && !models && run.outcomes.is_empty() && file_run.filtered + file_run.other_shards == 0 && !file_run.stopped {
            eprintln!("{path}: imports a test module but registers no tests");
            broken += 1;
        }
        if !run.outcomes.is_empty() {
            headers.push((results.len(), path.into_owned()));
            results.extend(run.outcomes);
        }
    });
    stopped |= not_run > 0;

    if results.is_empty() && broken == 0 {
        let select = &opts.run.select;
        if let (Some((i, n)), true) = (select.shard, other_shards > 0) {
            // Com mais partes do que testes, há partes vazias: os testes correm nas outras.
            eprintln!("no tests in shard {i}/{n} ({other_shards} in the others)");
            return ExitCode::SUCCESS;
        }
        if filtered > 0 && opts.member {
            eprintln!("no test matches ({filtered} test(s) left out)");
            return ExitCode::from(NO_MATCH);
        }
        if filtered > 0 {
            let flag = |name: &str, xs: &[String]| xs.iter().map(|x| format!(" {name} \"{x}\"")).collect::<String>();
            let flags = flag("--filter", &select.filters) + &flag("--tag", &select.tags);
            eprintln!("no test in {what} matches{flags} ({filtered} test(s) left out)");
            if !select.filters.is_empty() {
                eprintln!("  → `--filter` looks for the text, as written, in the full name of the test (e.g. `suite › test`)");
            }
            if !select.tags.is_empty() {
                eprintln!("  → a test gets a tag with `test.it(name, f, tags: [\"…\"])`, or from its `test.describe`");
            }
        } else if select.models {
            eprintln!("no model cases found in {what}");
            if !opts.allow_empty {
                eprintln!("  → {MODEL_HINT}");
            }
        } else {
            eprintln!("no tests found in {what}");
            if !opts.allow_empty {
                eprintln!("  → write `fn test_*()`, or `import test` and call `test.it(…)` at the top level of a file");
                eprintln!("    (`--allow-empty` accepts a run without tests)");
            }
        }
        return if opts.allow_empty { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    if results.is_empty() {
        return ExitCode::FAILURE;
    }

    let tty = stderr_is_tty();
    let green  = |s: &str| if tty { format!("\x1b[32m{s}\x1b[0m") } else { s.to_string() };
    let red    = |s: &str| if tty { format!("\x1b[31m{s}\x1b[0m") } else { s.to_string() };
    let yellow = |s: &str| if tty { format!("\x1b[33m{s}\x1b[0m") } else { s.to_string() };
    let dim    = |s: &str| if tty { format!("\x1b[2m{s}\x1b[0m")  } else { s.to_string() };
    let bold   = |s: &str| if tty { format!("\x1b[1m{s}\x1b[0m")  } else { s.to_string() };

    let mut n_passed = 0usize;
    let mut n_failed = 0usize;
    let mut n_skipped = 0usize;
    let mut n_flaky = 0usize;
    let mut failures: Vec<&TestOutcomeV2> = Vec::new();

    for (i, r) in results.iter().enumerate() {
        if files.len() > 1 {
            if let Some((_, path)) = headers.iter().find(|(first, _)| *first == i) {
                eprintln!("{}", bold(path));
            }
        }
        // As verificações de um modelo só dizem alguma coisa com o nome dele por cima.
        let suite = |r: &TestOutcomeV2| (r.kind == "model").then(|| r.path.first().cloned()).flatten();
        if let Some(name) = suite(r).filter(|_| i == 0 || suite(&results[i - 1]) != suite(r) || headers.iter().any(|(first, _)| *first == i)) {
            eprintln!("{}", bold(&name));
        }
        let label = r.path.last().cloned().unwrap_or_default();
        let indent = "  ".repeat(r.path.len().saturating_sub(1));
        let timing = if r.duration_ms > 0 { dim(&format!(" ({} ms)", r.duration_ms)) } else { String::new() };

        match r.kind.as_str() {
            "skip" | "todo" => {
                n_skipped += 1;
                eprintln!("{indent}{} {label}", yellow("⟳"));
            }
            _ => {
                if let Some(f) = &r.flaky {
                    n_passed += 1;
                    n_flaky += 1;
                    eprintln!("{indent}{} {label}{timing}", yellow(&format!("⚠      flaky, passed on attempt {}:", f.attempt)));
                    continue;
                }
                let fuzz_info = r.fuzz_cases.map(|n| dim(&format!(" [{n} cases]"))).unwrap_or_default();
                if r.passed {
                    n_passed += 1;
                    let note = r.note.as_ref().map(|n| dim(&format!("  {n}"))).unwrap_or_default();
                    eprintln!("{indent}{} {label}{note}{fuzz_info}{timing}",
                        match r.kind.as_str() {
                            "fuzz" => green("✓ fuzz"),
                            "e2e"  => green("✓ e2e "),
                            _      => green("✓     "),
                        });
                } else {
                    n_failed += 1;
                    failures.push(r);
                    eprintln!("{indent}{} {label}{timing}",
                        match r.kind.as_str() {
                            "fuzz" => red("✗ fuzz"),
                            "e2e"  => red("✗ e2e "),
                            _      => red("✗     "),
                        });
                }
            }
        }
    }

    // Um teste instável passou, mas a primeira falha dele não se esconde.
    if n_flaky > 0 {
        eprintln!("\n{}", bold("── Flaky ─────────────────────────────────────────────"));
        for (r, f) in results.iter().filter_map(|r| r.flaky.as_ref().map(|f| (r, f))) {
            eprintln!("\n  {} {}", yellow("FLAKY"), bold(&r.path.join(" › ")));
            for line in f.error.lines() {
                eprintln!("    {line}");
            }
        }
    }

    // Mostrar falhas com contexto completo
    if !failures.is_empty() {
        eprintln!("\n{}", bold("── Failures ──────────────────────────────────────────"));
        for r in &failures {
            let path_str = r.path.join(" › ");
            eprintln!("\n  {} {}", red("FAIL"), bold(&path_str));
            if let Some(e) = &r.error {
                for line in e.lines() {
                    eprintln!("    {line}");
                }
            }
        }
    }

    // Sumário final
    let total = results.len();
    let summary = format!("\n{} test(s) in {} ms: {} passed",
        total, start.elapsed().as_millis(), n_passed);
    let summary = if n_flaky > 0 { format!("{summary} ({n_flaky} {})", yellow("flaky")) } else { summary };
    let summary = if n_failed > 0 {
        format!("{summary}, {} {}", n_failed, red("failed"))
    } else {
        summary
    };
    let summary = if n_skipped > 0 {
        format!("{summary}, {} {}", n_skipped, yellow("skipped"))
    } else {
        summary
    };
    let summary = if broken > 0 { format!("{summary}, {broken} file(s) not tested") } else { summary };
    let left_out = filtered + other_shards;
    let summary = if left_out > 0 { format!("{summary}, {left_out} not selected") } else { summary };
    let summary = match (stopped, not_run) {
        (false, _) => summary,
        (true, 0) => format!("{summary}; stopped at the first failure"),
        (true, n) => format!("{summary}; stopped at the first failure, {n} file(s) not run"),
    };
    let ok = n_failed == 0 && broken == 0;
    eprintln!("{}", if ok { green(&summary) } else { red(&summary) });
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Resolve o ficheiro-alvo e despacha. Sem `ficheiro` explícito, descobre o
/// entrypoint do projecto via `Ayize.toml` (como o `cargo` faz com o `Cargo.toml`).
/// A edição do processo (AEP-0038): `--edition` > `edition` do `Ayize.toml` do projecto
/// (sem campo: a mais antiga) > fora de um projecto, a mais recente.
fn resolve_edition(flag: Option<&str>) -> Result<ayize_sema::edition::Edition, String> {
    use ayize_sema::edition::Edition;
    if let Some(f) = flag {
        return Edition::parse(f);
    }
    match pkg::find_project_root() {
        Some(root) => Ok(pkg::manifest::read_edition(&root.join("Ayize.toml"))?.unwrap_or(Edition::OLDEST)),
        None => Ok(Edition::LATEST),
    }
}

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
    let m = pkg::Manifest::load_project(manifest)?;
    let entry = m.entry_file();
    if !std::path::Path::new(&entry).exists() {
        return Err(format!("entrypoint `{entry}` (from Ayize.toml) does not exist"));
    }
    Ok(entry)
}

/// O resultado de tentar o caminho compilado (JIT).
// Sem a feature `jit`, `Ran` nunca é construído (o JIT está desligado) — isso é
// esperado, não um defeito.
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
enum JitOutcome {
    /// O JIT compilou e executou; o `main` devolveu este valor ESCALAR (já formatado,
    /// ex.: `55` ou `6.0`), igual ao que o interpretador mostraria.
    Ran(String),
    /// O JIT compilou e executou um `main` de retorno UNIDADE (ex.: `fn main() {
    /// print(...) }`): os `print` já escreveram a saída durante a execução; não há valor
    /// para imprimir.
    RanUnit,
    /// Fora do caminho compilado — cair no interpretador (com a razão). NADA executou.
    Fallback(String),
    /// O JIT EXECUTOU `main` e um erro de runtime disparou DEPOIS de efeitos observáveis
    /// (prints, ficheiros, `os.exec`, HTTP, SQL). Re-executar no interpretador duplicaria esses
    /// efeitos (auditoria H1) — reporta-se o erro e sai-se com falha. `code` é o E05xx, se conhecido.
    FailedAfterEffects(i64),
    /// O JIT correu `main` até ao fim e ela devolveu um `Err` (E0524), com esta mensagem.
    MainErr(String),
}

#[cfg(feature = "jit")]
fn try_jit(src: &str) -> JitOutcome {
    use ayize_compiler::llvm::{jit_run, JitRun};
    match jit_run(src) {
        JitRun::Ran(v) => v.display().map_or(JitOutcome::RanUnit, JitOutcome::Ran),
        JitRun::NotCompiled => JitOutcome::Fallback("programa fora do subset compilável".to_string()),
        // Erro SEM efeitos antes: o programa é determinista até ao erro, por isso re-executar no
        // interpretador é inofensivo e dá a mensagem/localização exactas.
        JitRun::RuntimeError { effects: false, .. } => {
            JitOutcome::Fallback("erro de runtime no código compilado, sem efeitos prévios".to_string())
        }
        JitRun::Failed(m) => JitOutcome::MainErr(m),
        JitRun::RuntimeError { code, effects: true } => JitOutcome::FailedAfterEffects(code),
    }
}

#[cfg(not(feature = "jit"))]
fn try_jit(_src: &str) -> JitOutcome {
    JitOutcome::Fallback("binário sem suporte JIT (rebuild com `--features jit`)".to_string())
}

/// Mensagem de um erro de runtime do JIT depois de efeitos (sem re-execução no interpretador).
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
fn jit_failed_msg(path: &str, code: i64) -> String {
    let what = if code > 0 {
        format!("[E{code:04}] runtime error")
    } else {
        "runtime error (integer overflow, division by zero or index out of bounds)".to_string()
    };
    format!(
        "{path}: {what} in JIT-compiled code.\n\
         The program had already produced effects (output, files, processes, network or SQL), so it \
         was NOT re-run in the interpreter (that would repeat them). Run without `--jit` to see the \
         exact location."
    )
}

fn cmd_run(path: &str, jit: bool, profile: Option<&Profile>, trace: Option<&std::path::Path>) -> ExitCode {
    let src = match ayize_interp::sources::read(std::path::Path::new(path)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    // Análise estática primeiro: recusa correr se houver ERROS (avisos não bloqueiam).
    match analyse_program(path.as_ref(), &src) {
        Ok(diags) => {
            let erros: Vec<_> = diags.iter().filter(|d| d.is_error()).collect();
            if !erros.is_empty() {
                for d in erros.iter().take(MAX_SHOWN_DIAGS) {
                    eprintln!("{}", fmt_diag_python(path, &src, d));
                }
                note_hidden_diags(erros.len());
                eprintln!("\n{path}: {} error(s) — cannot run the program (set AYIZE_LANG=pt for Portuguese messages).", erros.len());
                return ExitCode::FAILURE;
            }
            // Mostrar avisos mas não bloquear
            let avisos: Vec<_> = diags.iter().filter(|d| d.is_warning()).collect();
            for d in avisos.iter().take(MAX_SHOWN_DIAGS) {
                eprintln!("{}", fmt_diag_python(path, &src, d));
            }
            note_hidden_diags(avisos.len());
        }
        Err(e) => {
            // Erros de parse/lex já trazem contexto de linha (ver analyse_inner).
            eprintln!("{}", fmt_driver_error(path, e));
            return ExitCode::FAILURE;
        }
    }
    // Caminho compilado (opt-in): tenta o JIT; cai no interpretador se fora do subset.
    // Os diagnósticos em stderr são CONTRATO do teste jit_equivalence (deteta cobertura
    // do JIT pelo banner) — não remover.
    if jit {
        match try_jit(&src) {
            JitOutcome::Ran(value) => {
                eprintln!("[compilado e executado via LLVM JIT]");
                println!("{value}");
                return ExitCode::SUCCESS;
            }
            JitOutcome::RanUnit => {
                // `main` de retorno unidade: os `print` já escreveram a saída ao executar.
                eprintln!("[compilado e executado via LLVM JIT]");
                return ExitCode::SUCCESS;
            }
            JitOutcome::Fallback(reason) => {
                eprintln!("[jit: {reason} — a interpretar]");
            }
            JitOutcome::MainErr(msg) => {
                let e = ayize_interp::RunError { code: "E0524".to_string(), msg, span: (0, 0), trace: Vec::new() };
                eprintln!("[compilado e executado via LLVM JIT]\n{}", fmt_runtime_error(path, &src, &e));
                return ExitCode::FAILURE;
            }
            JitOutcome::FailedAfterEffects(code) => {
                eprintln!("{}", jit_failed_msg(path, code));
                return ExitCode::FAILURE;
            }
        }
    }
    if let Some(Profile { out, hz, format }) = profile {
        if let Err(e) = ayize_interp::profile::start(out, *hz, *format) {
            eprintln!("error creating the profile '{}': {e}", out.display());
            return ExitCode::FAILURE;
        }
    }
    if let Some(out) = trace {
        if let Err(e) = ayize_interp::trace::start(out) {
            eprintln!("error creating the trace '{}': {e}", out.display());
            return ExitCode::FAILURE;
        }
    }
    let result = run_file_diag(path);
    let measured_ok = ayize_interp::modules::report_measurements();
    match result {
        Ok(out) => {
            // `run_file_diag` rende agora com `value::display` (nil minúsculo).
            if out != "nil" { println!("{out}"); }
            if measured_ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
        Err(e) => {
            eprintln!("{}", fmt_runtime_error(path, &src, &e));
            ExitCode::FAILURE
        }
    }
}

/// Ficheiros que se analisam com as mesmas dependências e a mesma edição.
struct Sources {
    /// `None`: as que já estão em vigor.
    member: Option<pkg::workspace::Member>,
    files: Vec<std::path::PathBuf>,
}

impl Sources {
    /// Põe em vigor as dependências e a edição do membro. Só vê as que ele declara: o que passa na raiz do
    /// workspace também passa na pasta dele.
    fn enter(&self, deps: Option<&pkg::Resolution>) {
        let Some(m) = &self.member else { return };
        if let Some(res) = deps {
            std::env::set_var(pkg::MODULE_PATH_ENV, pkg::module_path_env(&res.scope(&m.manifest.name)));
        }
        if !EDITION_FLAG.load(std::sync::atomic::Ordering::Relaxed) {
            // um nome desconhecido já foi recusado ao ler o manifesto.
            let edition = m.manifest.edition.as_deref().and_then(|e| ayize_sema::edition::Edition::parse(e).ok());
            ayize_sema::edition::set_current(edition.unwrap_or(ayize_sema::edition::Edition::OLDEST));
        }
    }
}

/// Os ficheiros do `check`, do `lint` e do `fmt`: os do projecto (na raiz de um workspace, os de cada
/// membro), os de uma pasta, ou um só. Não haver nenhum é um erro: um caminho enganado não pode passar por
/// «sem problemas».
fn source_files(target: Option<&str>, cmd: &str) -> Result<Vec<Sources>, String> {
    use std::path::{Path, PathBuf};
    let enter = |root: &Path| std::env::set_current_dir(root).map_err(|e| format!("could not enter `{}`: {e}", root.display()));
    let one = |files| vec![Sources { member: None, files }];
    let groups = match target {
        Some(t) => {
            let mut files = Vec::new();
            if Path::new(t).is_dir() {
                collect_az(Path::new(t), &mut files)?;
            } else {
                files.push(PathBuf::from(t));
            }
            match workspace_here()? {
                None => one(files),
                Some(ws) => by_member(&ws, files),
            }
        }
        None => {
            let root = pkg::find_project_root().ok_or_else(|| {
                format!(
                    "no file given and no Ayize.toml here or above\n  \
                     → pass a file or a folder (e.g. `ayize {cmd} src/`) or run inside a project"
                )
            })?;
            enter(&root)?;
            match workspace_here()? {
                None => one(project_sources(Path::new(""))?),
                Some(ws) => {
                    let mut groups = Vec::new();
                    for m in ws.members {
                        let files = project_sources(m.dir.strip_prefix(&ws.root).unwrap_or(&m.dir))?;
                        groups.push(Sources { member: Some(m), files });
                    }
                    groups
                }
            }
        }
    };
    if groups.iter().all(|g| g.files.is_empty()) {
        return Err(format!("no .az files in {}", target.unwrap_or("this project")));
    }
    Ok(groups)
}

/// Separa ficheiros dados na raiz de um workspace pelo membro a que pertencem.
fn by_member(ws: &Project, files: Vec<std::path::PathBuf>) -> Vec<Sources> {
    let mut groups: Vec<Sources> = Vec::new();
    for f in files {
        let full = f.canonicalize().unwrap_or_else(|_| f.clone());
        // o mais fundo: a raiz também pode ser um pacote.
        let member = ws.members.iter().filter(|m| full.starts_with(&m.dir)).max_by_key(|m| m.dir.components().count());
        let same = |g: &&mut Sources| g.member.as_ref().map(|m| &m.dir) == member.map(|m| &m.dir);
        match groups.iter_mut().find(same) {
            Some(g) => g.files.push(f),
            None => groups.push(Sources { member: member.cloned(), files: vec![f] }),
        }
    }
    groups
}

/// O que um comando encontrou num ficheiro.
#[derive(Default)]
struct Found {
    errors: usize,
    warnings: usize,
}

/// Corre `each` em todos os ficheiros: um com erros não pára os outros. Com mais do que um, acaba com
/// `summary(ficheiros, erros, avisos)`. Sai com 1 se algum tiver erros.
fn for_each_source(
    target: Option<&str>,
    cmd: &str,
    deps: Option<&pkg::Resolution>,
    each: impl Fn(&str, bool) -> Found,
    summary: impl Fn(usize, &Found),
) -> ExitCode {
    let groups = match source_files(target, cmd) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let count: usize = groups.iter().map(|g| g.files.len()).sum();
    let mut total = Found::default();
    for g in &groups {
        g.enter(deps);
        for f in &g.files {
            let found = each(&f.to_string_lossy(), count > 1);
            total.errors += found.errors;
            total.warnings += found.warnings;
        }
    }
    if count > 1 {
        summary(count, &total);
    }
    if total.errors > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

/// Lê e analisa um ficheiro, com os `import`. O que impede a análise (leitura, sintaxe) sai já no stderr.
fn analyse_source(path: &str) -> Option<(String, Vec<Diagnostic>)> {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading '{path}': {e}");
            return None;
        }
    };
    match ayize_driver::analyse_file(path, &src) {
        Ok(diags) => Some((src, diags)),
        Err(e) => {
            eprintln!("{}", fmt_driver_error(path, e));
            None
        }
    }
}

/// `--format json` (AEP-0068 §6): um objecto por linha no stdout, e o resumo no fim. Tudo o resto vai para
/// o stderr. `schema` só sobe quando um campo muda de sentido ou desaparece.
fn report_json(target: Option<&str>, cmd: &str, deps: Option<&pkg::Resolution>) -> ExitCode {
    use ayize_stdlib::json::{to_string, Json};
    let line = |kind: &str, fields: Vec<(&str, Json)>| {
        let mut all = vec![("type".to_string(), Json::Str(kind.into()))];
        all.extend(fields.into_iter().map(|(k, v)| (k.to_string(), v)));
        println!("{}", to_string(&Json::Object(all)));
    };
    let count = |n: usize| Json::Int(n as i64);
    let groups = match source_files(target, cmd) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let (mut errors, mut warnings) = (0, 0);
    for g in &groups {
        g.enter(deps);
        for f in &g.files {
            let path = f.to_string_lossy();
            let (src, diags) = json_diagnostics(&path);
            for d in diags {
                // Sem posição real, os quatro campos são `null`.
                let [l, c, el, ec] = match d.span {
                    Some(s) => {
                        let (a, b) = (ayize_lexer::line_col(&src, s.start), ayize_lexer::line_col(&src, s.end));
                        [a.0, a.1, b.0, b.1].map(count)
                    }
                    None => [Json::Null, Json::Null, Json::Null, Json::Null],
                };
                let text = |s: Option<String>| s.map_or(Json::Null, Json::Str);
                line("diagnostic", vec![
                    ("file", Json::Str(path.to_string())),
                    ("severity", Json::Str(if d.error { "error" } else { "warning" }.into())),
                    ("code", text(d.code)),
                    ("message", Json::Str(d.message)),
                    ("line", l),
                    ("column", c),
                    ("end_line", el),
                    ("end_column", ec),
                    ("hint", text(d.hint)),
                ]);
                if d.error { errors += 1 } else { warnings += 1 }
            }
        }
    }
    line("summary", vec![
        ("schema", Json::Int(1)),
        ("command", Json::Str(cmd.into())),
        ("ok", Json::Bool(errors == 0)),
        ("files", count(groups.iter().map(|g| g.files.len()).sum())),
        ("errors", count(errors)),
        ("warnings", count(warnings)),
    ]);
    if errors > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

struct JsonDiagnostic {
    error: bool,
    code: Option<String>,
    message: String,
    span: Option<std::ops::Range<usize>>,
    hint: Option<String>,
}

/// A fonte e os diagnósticos de um ficheiro. O que impede a análise (leitura, sintaxe) também é um
/// diagnóstico: quem só lê o stdout não o pode perder.
fn json_diagnostics(path: &str) -> (String, Vec<JsonDiagnostic>) {
    let fatal = |message: &str, span| {
        // Alguns erros do parser trazem o código no texto (`E0618: …`), e os internos entre parênteses.
        let bare = message.trim_start_matches('[');
        let (code, rest) = bare.split_at_checked(5).unwrap_or(("", bare));
        let coded = code.starts_with('E') && code[1..].bytes().all(|b| b.is_ascii_digit());
        let (code, message) =
            if coded { (Some(code.to_string()), rest.trim_start_matches([']', ':', ' '])) } else { (None, message) };
        vec![JsonDiagnostic { error: true, code, message: message.to_string(), span, hint: None }]
    };
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => return (String::new(), fatal(&format!("cannot read the file: {e}"), None)),
    };
    let diags = match ayize_driver::analyse_file(path, &src) {
        Ok(diags) => diags
            .iter()
            .map(|d| JsonDiagnostic {
                error: d.is_error(),
                code: Some(d.code.to_string()),
                message: d.msg.clone(),
                span: d.span_start.zip(d.span_end).filter(|(a, b)| b > a).map(|(a, b)| a..b),
                hint: diag_hint(d),
            })
            .collect(),
        Err(e) => match ayize_driver::syntax_error(&src) {
            Some(s) => fatal(&s.msg, Some(s.span).filter(|s| !s.is_empty())),
            None => fatal(&fmt_driver_error(path, e), None),
        },
    };
    (src, diags)
}

/// `ayize check [ficheiro|pasta]`
fn cmd_check(target: Option<&str>, format: OutputFormat, deps: Option<&pkg::Resolution>) -> ExitCode {
    if format == OutputFormat::Json {
        return report_json(target, "check", deps);
    }
    for_each_source(target, "check", deps, check_file, |files, t| {
        if t.errors + t.warnings == 0 {
            eprintln!("✓ {files} files: no problems");
        } else {
            eprintln!("\n{files} files: {} error(s), {} warning(s)", t.errors, t.warnings);
        }
    })
}

fn check_file(path: &str, many: bool) -> Found {
    let Some((src, diags)) = analyse_source(path) else { return Found { errors: 1, warnings: 0 } };
    for d in diags.iter().take(MAX_SHOWN_DIAGS) {
        eprintln!("{}", fmt_diag_python(path, &src, d));
    }
    note_hidden_diags(diags.len());
    let errors = diags.iter().filter(|d| d.is_error()).count();
    if diags.is_empty() && !many {
        eprintln!("✓ {path}: no problems");
    } else if errors > 0 {
        eprintln!("\n{path}: {errors} error(s) — static analysis failed.");
    }
    Found { errors, warnings: diags.len() - errors }
}

// ── Formatação de erros ao estilo Python ──────────────────────────────────────
//
// Formato:
//   File "path/to/file.az", line N[, in fn_name]
//     código da linha problemática
//     ^^^^^
//   [Exxxx] ErrorType: mensagem
//   hint: sugestão (quando disponível)

/// Formata um Diagnostic (sema) com contexto de código-fonte Python-style.
/// `true` se stderr for um terminal interactivo (suporta ANSI).
fn stderr_is_tty() -> bool {
    // Verifica se fd 2 é um TTY — sem dependências externas.
    #[cfg(unix)]
    { libc_isatty(2) }
    #[cfg(not(unix))]
    { false }
}
#[cfg(unix)]
fn libc_isatty(fd: i32) -> bool {
    extern "C" { fn isatty(fd: i32) -> i32; }
    unsafe { isatty(fd) != 0 }
}

fn color(text: &str, code: &str) -> String {
    if stderr_is_tty() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// Quantos diagnósticos se imprimem por ficheiro (o resto é contado, como no rustc/Go).
/// Sem tecto, um ficheiro hostil gerava milhares de diagnósticos (auditoria 2026-12).
const MAX_SHOWN_DIAGS: usize = 50;

fn note_hidden_diags(total: usize) {
    if total > MAX_SHOWN_DIAGS {
        eprintln!("… and {} more diagnostic(s) not shown", total - MAX_SHOWN_DIAGS);
    }
}

fn fmt_diag_python(file: &str, src: &str, d: &Diagnostic) -> String {
    let sev_label = if d.is_error() {
        color("error", "31")   // vermelho
    } else {
        color("warning", "33") // amarelo
    };
    // Caret só com um span REAL (fase 2 dos spans: a análise produz posições
    // exactas; end > start distingue-as do 0..0 sintético). Sem span, a mensagem
    // sai sem contexto — nunca se adivinha a posição por busca textual.
    let context = match (d.span_start, d.span_end) {
        (Some(start), Some(end)) if end > start => {
            format!("{}\n", ayize_lexer::fmt_source_context(src, start, end, file))
        }
        _ => String::new(),
    };
    // A sugestão ESTRUTURADA da análise (ex.: did-you-mean do E0425) tem
    // precedência sobre as dicas estáticas por código.
    let hint = diag_hint(d).map(|h| format!("\n  hint: {h}")).unwrap_or_default();
    format!("{context}[{}] {sev_label}: {}{hint}", d.code, d.msg)
}

/// Dicas contextuais para diagnósticos comuns.
/// Devolve `true` se AYIZE_LANG=pt (mensagens em português).
fn use_pt() -> bool {
    std::env::var("AYIZE_LANG").map(|v| v == "pt").unwrap_or(false)
}

/// A sugestão de um diagnóstico: a da análise, ou a dica estática do código.
fn diag_hint(d: &Diagnostic) -> Option<String> {
    d.hint.clone().or_else(|| hint_for_diag(d).map(str::to_string))
}

fn hint_for_diag(d: &Diagnostic) -> Option<&'static str> {
    let msg = &d.msg;
    if d.code == "E0427" {
        return runtime_hint_for_code(d.code, msg); // a mesma a correr
    }
    if use_pt() {
        if msg.contains("is never used") && d.code == "E0431" {
            return Some("usa o valor, ou muda o nome para `_nome` para suprimir este aviso");
        }
        if msg.contains("is never used") && d.code == "E0432" {
            return Some("remove a linha `import ...` ou usa o módulo no código");
        }
        if d.code == "W0021" {
            return Some("`ayize fix <ficheiro>` reescreve `type` de registo em `struct` + `impl` automaticamente");
        }
    } else {
        if msg.contains("is never used") && d.code == "E0431" {
            return Some("use the value, or prefix the name with `_` to suppress this warning");
        }
        if msg.contains("is never used") && d.code == "E0432" {
            return Some("remove the `import ...` line or use the module in the code");
        }
        if d.code == "W0021" {
            return Some("`ayize fix <file>` rewrites record `type` into `struct` + `impl` automatically");
        }
    }
    None
}

/// Formata um DriverError (parse/lex) com contexto Python-style.
fn fmt_driver_error(file: &str, e: DriverError) -> String {
    match e {
        // O contexto já vem formatado em analyse_inner (inclui "File ... line N\n  code\n  ^^^")
        // Só precisamos de substituir "<source>" pelo path real
        DriverError::Parse(s) | DriverError::Lex(s) => s.replace("<source>", file),
    }
}

/// Formata um erro de runtime (run_file_display) com contexto Python-style.
///
/// O erro vem no formato:
///   "[Exxxx] mensagem\n  traceback (most recent call last):\n    fn_name (line N)"
///
/// Transforma em Python-style com a linha do código extraída do source.
fn fmt_runtime_error(file: &str, src: &str, e: &ayize_interp::RunError) -> String {
    // Um erro de sintaxe ao carregar não tem código nem traceback: o texto já traz o contexto.
    if e.code.is_empty() {
        return e.msg.replace("<source>", file);
    }
    let mut out = String::from("Traceback (most recent call last):\n");

    // O frame mais interno com posição conhecida dá o nome da função (para o cabeçalho
    // estilo Python). O caret vem do SPAN estruturado do erro — o ponto exacto,
    // não a heurística do primeiro `.` da linha (apagada).
    let inner_fn: Option<&str> = e.trace.iter().rev().find(|(_, l, _)| *l > 0).map(|(n, _, _)| n.as_str());

    // As funções que saíram pela cauda, antes da que falhou (AEP-0059).
    if let [.., (note, 0, _), _] = &e.trace[..] {
        if note.starts_with('…') {
            out.push_str(&format!("  {note}\n"));
        }
    }

    let (s, e_end) = e.span;
    if e_end > s {
        // Contexto de fonte + caret vindos do span real (o mesmo renderer dos
        // erros estáticos: File/linha/coluna/caret sublinhando o intervalo exacto).
        let ctx = ayize_lexer::fmt_source_context(src, s, e_end, file);
        // fmt_source_context já traz "File ...\n  linha\n  caret"; anexa o `, in fn`
        // ao cabeçalho se soubermos a função.
        if let Some(f) = inner_fn {
            out.push_str(&ctx.replacen('\n', &format!(", in {f}\n"), 1));
        } else {
            out.push_str(&ctx);
        }
        if !out.ends_with('\n') {
            out.push('\n');
        }
    } else {
        // Sem span (erro fora de fonte): só o ficheiro.
        out.push_str(&format!("  File \"{file}\"\n"));
    }

    out.push_str(&format!("[{}] {}", e.code, e.msg));

    // Dica contextual — chaveada no CÓDIGO do erro (não no texto da mensagem).
    if let Some(hint) = runtime_hint_for_code(&e.code, &e.msg) {
        out.push_str(&format!("\n  hint: {hint}"));
    }
    out
}

/// Dicas contextuais para erros de runtime — chaveadas no CÓDIGO do erro (estável),
/// não em `msg.contains(...)` (que quebra ao reformular a mensagem ou em PT). O único
/// olhar à mensagem é para escolher QUAL lista de métodos mostrar no "has no method"
/// — selecção de dados, não reconstrução de estrutura (ver [`method_receiver`]).
fn runtime_hint_for_code(code: &str, msg: &str) -> Option<&'static str> {
    let pt = use_pt();
    match code {
        // "has no method" — o tipo do receptor está na mensagem; escolhe a lista. Os
        // objectos da stdlib e o `bytes` já listam os métodos deles na própria mensagem.
        "E0542" if msg.contains("no method `fold`") =>
            Some(if pt { "usa `reduce(f, inicial)`: é a mesma operação" }
                 else   { "use `reduce(f, init)`: it is the same operation" }),
        "E0542" | "E0543" => match method_receiver(msg) {
            Some("map") =>
                Some(if pt { "métodos de mapa disponíveis: get, keys, values, len, remove" }
                     else   { "available map methods: get, keys, values, len, remove" }),
            Some("list") =>
                Some(if pt { "métodos de lista disponíveis: len, push, pop, map, filter, find, sort, contains, join" }
                     else   { "available list methods: len, push, pop, map, filter, find, sort, contains, join" }),
            Some("string") =>
                Some(if pt { "métodos de string: len, trim, upper, lower, split, contains, starts_with, ends_with, replace, to_int, to_float" }
                     else   { "string methods: len, trim, upper, lower, split, contains, starts_with, ends_with, replace, to_int, to_float" }),
            Some("result") =>
                Some(if pt { "métodos de Result: map, and_then, map_err, is_ok, is_err, unwrap_or; para chegar ao valor usa `match` ou `?`" }
                     else   { "Result methods: map, and_then, map_err, is_ok, is_err, unwrap_or; to reach the value use `match` or `?`" }),
            _ => None,
        },
        // Um módulo que não existe: a mensagem já diz onde se procurou.
        "E0426" if msg.starts_with("module `") => None,
        // Um ficheiro com o nome do módulo que queria importar: ganha o que está ao lado, ele próprio.
        "E0427" if msg.ends_with(" imports itself") =>
            Some(if pt { "um módulo ao lado do ficheiro é encontrado primeiro: para importar outro com este nome, muda o nome deste ficheiro; senão, tira o `import`" }
                 else   { "a module next to the file is found first: to import another one with this name, rename this file; otherwise, remove the `import`" }),
        // Nome desconhecido em runtime.
        "E0420" | "E0425" | "E0426" =>
            Some(if pt { "verifica se a variável foi declarada com `let nome = valor` antes de ser usada" }
                 else   { "check that the variable was declared with `let name = value` before use" }),
        // Valor não-chamável.
        "E0530" =>
            Some(if pt { "apenas funções e closures podem ser chamadas com `(...)` — verifica o tipo do valor" }
                 else   { "only functions and closures can be called with `(...)` — check the value's type" }),
        // Índice fora dos limites.
        // (numa fatia `b[a..c]` e no `at` de `u16.from_be` os negativos não contam do fim)
        "E0502" if msg.contains("slice ") || msg.contains(" byte(s) at index ") => None,
        "E0502" =>
            Some(if pt { "índices de lista começam em 0; usa índices negativos para contar do fim (-1 = último)" }
                 else   { "list indices start at 0; use negative indices to count from the end (-1 = last)" }),
        _ => None,
    }
}

/// O tipo do receptor numa mensagem E0542 (``list has no method `m` ``) ou E0543
/// (``cannot call method `m` on result``). Lê a posição e não procura a palavra na mensagem
/// inteira: `Ok(1).map(f)` tem `map` no nome do método e recebia a dica dos mapas.
fn method_receiver(msg: &str) -> Option<&str> {
    match msg.split_once(" has no method ") {
        Some((recv, _)) => Some(recv),
        None => msg.split_once("` on ")?.1.split_whitespace().next(),
    }
}

/// `ayize fmt [ficheiro|pasta] [--check]`. Com vários ficheiros, só nomeia os que mudou.
fn cmd_fmt(target: Option<&str>, check: bool) -> ExitCode {
    for_each_source(target, "fmt", None, |path, many| fmt_file(path, check, many), |files, t| {
        if t.errors > 0 {
            // Os que falharam ficam como estavam, com ou sem `--check`.
            eprintln!("\n{files} files: {} failed", t.errors);
        } else {
            println!("✓ {files} files formatted");
        }
    })
}

fn fmt_file(path: &str, check: bool, many: bool) -> Found {
    let failed = Found { errors: 1, warnings: 0 };
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading '{path}': {e}");
            return failed;
        }
    };
    let formatted = match fmt::format_program(&src) {
        Ok(f) => f,
        Err(e) => {
            // Um erro de sintaxe sai como no `check`, com o ficheiro e a linha.
            match analyse(&src) {
                Err(syntax) => eprintln!("{}", fmt_driver_error(path, syntax)),
                Ok(_) => eprintln!("{path}: {e}"),
            }
            return failed;
        }
    };
    if check {
        if formatted != src {
            eprintln!("{path}: not formatted (run `ayize fmt {path}`)");
            return failed;
        }
        return Found::default();
    }
    if formatted != src {
        if let Err(e) = std::fs::write(path, &formatted) {
            eprintln!("error writing '{path}': {e}");
            return failed;
        }
    }
    if formatted != src || !many {
        println!("formatted: {path}");
    }
    Found::default()
}

/// `ayize fix <ficheiro> [--check]` — migra `type` de registo (W0021) para
/// `struct` + `impl`, e as formas que devolvem listas de bytes (W0028) para `bytes`.
/// Reescrita TEXTUAL preservando spans (não passa pelo formatador). Com `--check`, mostra
/// o diff sem escrever. O resultado é re-parseado antes de ser escrito (aborta sem tocar
/// no ficheiro se partir).
fn cmd_fix(path: &str, check: bool, return_nil: bool) -> ExitCode {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading '{path}': {e}");
            return ExitCode::FAILURE;
        }
    };
    let done = fix::rewrite_source(&src)
        .and_then(|(s, types)| fix::rewrite_finetune(&s).map(|(s, trains)| (s, types, trains)))
        .and_then(|(s, types, trains)| {
            fix::rewrite_bytes(&s).map(|(s, bytes, manual)| (s, types, trains, bytes, manual))
        })
        .and_then(|(s, types, trains, bytes, manual)| {
            let (s, nils) = if return_nil { fix::return_nil(&s)? } else { (s, 0) };
            let (s, sigs, left) = fix::rewrite_signatures(&s)?;
            let (s, nums) = fix::rewrite_numbers(&s)?;
            let (s, mixed) = fix::rewrite_mixed(&s)?;
            Ok((s, types, trains, bytes, manual, nils, sigs + mixed, left, nums))
        });
    let (fixed, types, trains, bytes, manual, nils, sigs, left, nums) = match done {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    if manual > 0 {
        eprintln!("{path}: {manual} byte-list form(s) left for you to migrate by hand (see W0028 in `ayize check {path}`)");
    }
    if left > 0 {
        eprintln!("{path}: {left} type(s) left for you to write (see E0626 in `ayize check {path}`)");
    }
    if types + trains + bytes + nils + sigs + nums == 0 {
        println!("{path}: nothing to migrate automatically");
        return ExitCode::SUCCESS;
    }
    let mut what = Vec::new();
    if types > 0 {
        what.push(format!("{types} record `type` → `struct` + `impl`"));
    }
    if trains > 0 {
        what.push(format!("{trains} `finetune` → `train`"));
    }
    if bytes > 0 {
        what.push(format!("{bytes} byte list(s) → `bytes`"));
    }
    if nils > 0 {
        what.push(format!("{nils} `return nil`"));
    }
    if sigs > 0 {
        what.push(format!("{sigs} missing type(s) written"));
    }
    if nums > 0 {
        what.push(format!("{nums} statement(s) mixing int and float"));
    }
    let what = what.join(", ");
    if check {
        print!("{}", fix::diff_lines(&src, &fixed, path));
        eprintln!("{path}: would migrate {what} (run `ayize fix {path}`)");
        return ExitCode::FAILURE;
    }
    if let Err(e) = std::fs::write(path, fixed) {
        eprintln!("error writing '{path}': {e}");
        return ExitCode::FAILURE;
    }
    println!("fixed: {path} ({what})");
    ExitCode::SUCCESS
}

/// `ayize new <nome> [--lib]` — cria a estrutura de um projecto/pacote:
///   <nome>/Ayize.toml      (manifesto: [package] + [dependencies])
///   <nome>/src/main.az     (binário)  ou  <nome>/src/<nome>.az (biblioteca)
///   <nome>/.gitignore      (ignora build/, ayize_modules/ e as baselines do bench)
/// Um binário tem `entry = "src/main.az"` e corre com `ayize run`. Uma biblioteca
/// tem `lib = "src/<nome>.az"` e importa-se noutro projecto via `ayize add`.
fn cmd_new(target: &str, lib: bool) -> Result<(), String> {
    use std::fs;
    let dir = std::path::Path::new(target);
    // o nome é o último segmento; em `.`, o da pasta actual.
    let full = std::env::current_dir().map(|d| d.join(dir)).map_err(|e| e.to_string())?;
    let full = if dir.is_dir() { full.canonicalize().map_err(|e| format!("{target}: {e}"))? } else { full };
    let name = full.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    pkg::manifest::check_name(&name, lib).map_err(|e| {
        let fixed = name.replace(['-', ' ', '.'], "_");
        match pkg::manifest::check_name(&fixed, lib) {
            Ok(()) => format!("{e}\n  hint: ayize new {fixed}{}", if lib { " --lib" } else { "" }),
            Err(_) => e,
        }
    })?;
    if lib && ayize_interp::modules::MODULE_NAMES.contains(&name.as_str()) {
        return Err(format!("`{name}` is a stdlib module: `import {name}` would never load this library\n  hint: choose another name"));
    }
    let source = if lib { format!("src/{name}.az") } else { "src/main.az".to_string() };
    for f in ["Ayize.toml", source.as_str()] {
        if dir.join(f).exists() {
            return Err(format!("{} already exists; nothing was changed", dir.join(f).display()));
        }
    }
    let write = |file: &str, text: &str| fs::write(dir.join(file), text).map_err(|e| format!("could not write {file}: {e}"));
    fs::create_dir_all(dir.join("src")).map_err(|e| format!("could not create `{target}`: {e}"))?;
    let kind = if lib { "lib" } else { "entry" };
    let edition = ayize_sema::edition::Edition::LATEST;
    write("Ayize.toml", &format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"{edition}\"\n{kind} = \"{source}\"\n\n\
         # Dependências: `ayize add <nome> --git <url>` ou `ayize add <nome> --path <dir>`.\n[dependencies]\n"
    ))?;
    if lib {
        // Biblioteca: as funções de topo ficam acessíveis por `<nome>.funcao(...)`.
        write(&source, &format!(
            "// Biblioteca `{name}`. As funções de topo deste ficheiro são a API\n\
             // pública do módulo — importa-as noutro projecto com `import {name}`.\n\n\
             fn saudar(quem: string) -> string {{\n    return \"olá, ${{quem}}, de {name}!\"\n}}\n"
        ))?;
        println!("library '{name}' created  (entry: {source})");
    } else {
        write(&source, "fn main() {\n    print(\"Olá, Ayize!\")\n}\n")?;
        let cd = if target == "." { String::new() } else { format!("cd {target} && ") };
        println!("project '{name}' created  (run: {cd}ayize run)");
    }
    if let Some((root, member)) = workspace_above(dir) {
        println!("  to make it part of the workspace, add \"{member}\" to `members` in {}", root.join("Ayize.toml").display());
    }
    const IGNORE: [&str; 3] = ["/build/", "/ayize_modules/", "/.ayize/"];
    match fs::read_to_string(dir.join(".gitignore")) {
        Err(_) => write(".gitignore", &(IGNORE.join("\n") + "\n"))?,
        Ok(text) => {
            let has = |want: &str| text.lines().any(|l| l.trim().trim_matches('/') == want.trim_matches('/'));
            let missing: Vec<_> = IGNORE.into_iter().filter(|w| !has(w)).collect();
            if !missing.is_empty() {
                println!("  add to .gitignore: {}", missing.join(" "));
            }
        }
    }
    Ok(())
}

/// A raiz de workspace acima de `dir` que ainda não o lista, se houver, e o caminho de `dir` a partir dela.
fn workspace_above(dir: &std::path::Path) -> Option<(std::path::PathBuf, String)> {
    let dir = dir.canonicalize().ok()?;
    let (root, listed) = dir.ancestors().skip(1).find_map(|d| {
        let content = std::fs::read_to_string(d.join("Ayize.toml")).ok()?;
        Some((d, pkg::manifest::workspace_members(&content).ok()??))
    })?;
    let there = listed.iter().any(|m| root.join(m).canonicalize().is_ok_and(|m| m == dir));
    (!there).then(|| (root.to_path_buf(), pkg::workspace::relative(root, &dir)))
}

/// Escreve o erro de um comando, com o nome dele, e devolve o código de saída.
fn report(cmd: &str, r: Result<(), String>) -> ExitCode {
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ayize {cmd}: {e}");
            ExitCode::FAILURE
        }
    }
}

/// O membro cujo `Ayize.toml` o `add` e o `remove` alteram: o da pasta onde se está.
fn editable(project: &Project) -> Result<usize, String> {
    let here = project.current().map(|m| &m.dir);
    project.members.iter().position(|m| Some(&m.dir) == here).ok_or_else(|| {
        let names: Vec<&str> = project.members.iter().map(|m| m.manifest.name.as_str()).collect();
        format!("this is the root of a workspace, and it has no [package]\n  hint: choose a member with `-p`: {}", names.join(", "))
    })
}

/// `ayize remove <nome>`: tira a dependência do manifesto e volta a resolver. Como o `add`, só escreve
/// depois de a resolução passar.
fn cmd_remove(name: &str) -> Result<(), String> {
    let root = pkg::find_project_root().ok_or("not inside a project (no Ayize.toml)")?;
    let project = Project::open(&root)?;
    let member = editable(&project)?;
    let content = pkg::manifest::read(&root.join("Ayize.toml"))?;
    let me = &project.members[member].manifest;
    if !me.dependencies.iter().any(|d| d.name == name) {
        let via = pkg::resolve::resolve_project(&project, pkg::Mode::Normal).ok().and_then(|res| {
            res.scope(&me.name).deps.iter().find(|(_, d)| d.children.iter().any(|c| c == name)).map(|(n, _)| n.clone())
        });
        return Err(match via {
            Some(v) => format!("`{name}` is not in Ayize.toml: it is a dependency of `{v}`"),
            None => format!("`{name}` is not a dependency of this project"),
        });
    }
    let (_, changes) = pkg::apply_manifests(&project, &[(member, pkg::remove_dep(&content, name)?)], pkg::Mode::Normal)?;
    println!("removed `{name}`");
    for (_, line) in changes.iter().filter(|(n, _)| n != name) {
        println!("  {line}");
    }
    // Um ficheiro que não passa no parser não impede a remoção; o `ayize check` di-lo.
    for f in project_sources(&root)? {
        let imports = std::fs::read_to_string(&f)
            .ok()
            .and_then(|src| Some((ayize_lexer::tokenize(&src).ok()?, src)))
            .and_then(|(t, src)| ayize_parser::Parser::new(t).with_src(&src).parse_script().ok())
            .is_some_and(|p| p.imports.iter().any(|i| i.module == name));
        if imports {
            eprintln!("warning: {} still imports it", f.strip_prefix(&root).unwrap_or(&f).display());
        }
    }
    Ok(())
}

/// `ayize clean`: apaga o que o ayize volta a criar no projecto. A cache é comum a todos os projectos, e o
/// `vendor/` pode ser a única cópia: ficam.
fn cmd_clean() -> Result<(), String> {
    /// O tamanho em bytes, sem seguir ligações simbólicas.
    fn size(p: &std::path::Path) -> u64 {
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() => std::fs::read_dir(p).map(|d| d.flatten().map(|e| size(&e.path())).sum()).unwrap_or(0),
            Ok(m) => m.len(),
            Err(_) => 0,
        }
    }
    let root = pkg::find_project_root().ok_or("not inside a project (no Ayize.toml)")?;
    // na raiz de um workspace, também o de cada membro.
    let mut places = vec![(root.clone(), String::new())];
    if let Some(ws) = workspace_here()? {
        let members = ws.members.into_iter().filter(|m| m.dir != ws.root);
        places.extend(members.map(|m| (m.dir.clone(), format!("{}/", pkg::workspace::relative(&ws.root, &m.dir)))));
    }
    let mut removed = Vec::new();
    let mut bytes = 0;
    for (dir, prefix) in &places {
        for name in ["build", "ayize_modules"] {
            let p = dir.join(name);
            let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
            bytes += size(&p);
            // o `remove_dir_all` não segue as ligações que encontra lá dentro.
            let done = if meta.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            done.map_err(|e| format!("could not remove {prefix}{name}: {e}"))?;
            removed.push(format!("{prefix}{name}"));
        }
    }
    if removed.is_empty() {
        println!("nothing to clean");
    } else {
        println!("removed {}  ({:.1} MB)", removed.join(", "), bytes as f64 / 1e6);
    }
    Ok(())
}

/// `ayize add` — instala uma dependência (local ou git) e fixa-a no lockfile.
/// Formas:
///   `ayize add <nome> --path <dir>`                       (local)
///   `ayize add <nome> --git <url> [--tag vX.Y.Z|--rev sha]` (git)
///   `ayize add <nome> <url>@<tag>`                        (git, forma curta)
///   `ayize add github.com/u/axum[@vX.Y.Z]`                (git, o nome vem do pacote)
/// Passos: (1) escreve a dependência em `Ayize.toml [dependencies]`; (2) resolve
/// o grafo (fetch git → cache), escreve `Ayize.lock` e materializa `ayize_modules/`.
fn cmd_add(
    nome: &str,
    spec: Option<String>,
    path: Option<String>,
    git: Option<String>,
    tag: Option<String>,
    rev: Option<String>,
) -> ExitCode {
    use std::path::Path;

    let manifest = Path::new("Ayize.toml");
    if !manifest.exists() {
        eprintln!("ayize add: no Ayize.toml here — run inside a project (`ayize new`)");
        return ExitCode::FAILURE;
    }

    // Só o endereço: o nome é o que o pacote declara, e passa a ser um `--git` como os outros.
    let named;
    let (nome, git, tag) = if nome.contains('/') {
        if spec.is_some() || path.is_some() || git.is_some() {
            eprintln!("ayize add: `{nome}` already says where the package is; drop the other source, or write a name first");
            return ExitCode::FAILURE;
        }
        let source = pkg::split_source(nome).and_then(|(url, version)| {
            let tag = match (version, tag) {
                (Some(_), Some(_)) => return Err("the version is written twice: after the `@` and in --tag".to_string()),
                (Some(_), None) if rev.is_some() => return Err("pick either `@<version>` or --rev, not both".to_string()),
                (None, None) if rev.is_none() => Some(pkg::newest_tag(&url)?),
                (v, t) => v.or(t),
            };
            let name = pkg::declared_name(&url, tag.as_deref(), rev.as_deref())?;
            Ok((name, url, tag))
        });
        match source {
            Ok((name, url, tag)) => {
                named = name;
                (named.as_str(), Some(url), tag)
            }
            Err(e) => {
                eprintln!("ayize add: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        (nome, git, tag)
    };

    // Determina a forma da dependência e a linha TOML a escrever.
    // Forma curta `<url>@<tag>` (no argumento posicional `spec`).
    let (dep_line, kind_msg) = match (&path, &git, &spec) {
        (Some(p), None, None) => {
            // valida o pacote local.
            if !Path::new(p).join("Ayize.toml").is_file() {
                eprintln!("ayize add: `{p}` is not a package (no Ayize.toml inside)");
                return ExitCode::FAILURE;
            }
            (format!("{nome} = {{ path = \"{p}\" }}"), format!("path = \"{p}\""))
        }
        (None, Some(url), None) => {
            let pin = match (&tag, &rev) {
                (Some(_), Some(_)) => {
                    eprintln!("ayize add: pick either --tag or --rev, not both");
                    return ExitCode::FAILURE;
                }
                (None, Some(r)) => format!("rev = \"{r}\""),
                (Some(t), None) => format!("tag = \"{t}\""),
                // sem versão: procura a mais alta e escreve-a, para o manifesto dizer o que se usa.
                (None, None) => match pkg::newest_tag(url) {
                    Ok(t) => format!("tag = \"{t}\""),
                    Err(e) => {
                        eprintln!("ayize add: {e}");
                        return ExitCode::FAILURE;
                    }
                },
            };
            (format!("{nome} = {{ git = \"{url}\", {pin} }}"), format!("git = \"{url}\", {pin}"))
        }
        (None, None, Some(s)) => {
            // `<url>@<tag>`
            match s.rsplit_once('@') {
                Some((url, t)) if !url.is_empty() && !t.is_empty() => (
                    format!("{nome} = {{ git = \"{url}\", tag = \"{t}\" }}"),
                    format!("git = \"{url}\", tag = \"{t}\""),
                ),
                _ => {
                    eprintln!("ayize add: spec must be `<url>@<tag>` (got `{s}`)");
                    return ExitCode::FAILURE;
                }
            }
        }
        _ => {
            eprintln!(
                "ayize add: say where `{nome}` comes from: --path <dir>, --git <url> or <url>@<tag> (one of them)\n  \
                 hint: with the address alone, the name comes from the package: ayize add github.com/<user>/{nome}"
            );
            return ExitCode::FAILURE;
        }
    };

    // Resolve primeiro e só depois escreve: uma versão que não existe não estraga o manifesto.
    let result = Project::open(Path::new(".")).and_then(|project| {
        let member = editable(&project)?;
        let content = manifest_add_dep(&pkg::manifest::read(manifest)?, nome, &dep_line);
        let (res, changes) = pkg::apply_manifests(&project, &[(member, content)], pkg::Mode::Normal)?;
        Ok((res.scope(&project.members[member].manifest.name), changes))
    });
    match result {
        Ok((res, changes)) => {
            println!("added '{nome}'  ({kind_msg})  →  import {nome}");
            for (_, line) in changes.iter().filter(|(name, _)| name != nome) {
                println!("  {line}");
            }
            print_ffi_requests(Path::new("."), &res);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ayize add: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Insere/atualiza uma linha de dependência completa (`<nome> = { ... }`) na secção
/// `[dependencies]` do manifesto (escrita mínima, sem reescrever o TOML inteiro).
/// Se a secção não existir, acrescenta-a no fim. Se a dependência já existir,
/// substitui a linha.
fn manifest_add_dep(content: &str, nome: &str, dep_line: &str) -> String {
    let dep_line = dep_line.to_string();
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

// ── Build / install (executável self-contained) ─────────────────────────────

/// Junta a `files` os `.az` da pasta de `entry` (os que ela pode importar pelo nome), sob `prefix`.
/// Devolve o caminho que `entry` tem no payload.
fn collect_dir(
    entry: &std::path::Path,
    prefix: &str,
    files: &mut Vec<pkg::payload::PayloadFile>,
) -> Result<String, String> {
    let fail = |p: &std::path::Path, e: std::io::Error| format!("could not read `{}`: {e}", p.display());
    let name = |p: &std::path::Path| format!("{prefix}/{}", p.file_name().unwrap_or_default().to_string_lossy());
    files.push(pkg::payload::PayloadFile { name: name(entry), data: std::fs::read(entry).map_err(|e| fail(entry, e))? });
    let dir = entry.parent().unwrap_or(std::path::Path::new("."));
    let mut siblings = Vec::new();
    for e in std::fs::read_dir(dir).map_err(|e| fail(dir, e))? {
        let p = e.map_err(|e| fail(dir, e))?.path();
        if p.extension().is_some_and(|x| x == "az") && p.file_name() != entry.file_name() && p.is_file() {
            siblings.push(p);
        }
    }
    siblings.sort(); // o `read_dir` não tem ordem, e o mesmo projecto tem de dar o mesmo executável
    for p in siblings {
        files.push(pkg::payload::PayloadFile { name: name(&p), data: std::fs::read(&p).map_err(|e| fail(&p, e))? });
    }
    Ok(name(entry))
}

/// Reúne o payload de um projecto: os ficheiros do programa e os de cada dependência (git/path, também
/// as transitivas, resolvidas pelo lock+cache), cada pacote na sua pasta, e o manifesto.
fn collect_payload(root: &std::path::Path, flags: DepFlags) -> Result<(String, pkg::payload::Payload), String> {
    let manifest_path = root.join("Ayize.toml");
    let project = Project::open(root)?;
    let manifest = pkg::Manifest::load_project(&manifest_path)?;
    let mut files = Vec::new();
    let entry = collect_dir(&root.join(manifest.entry_file()), "app", &mut files)?;
    let mut deps = Vec::new();
    if project.has_deps() {
        pkg::git::set_offline(flags.offline);
        let res = pkg::resolve_and_lock(&project, flags.locked)?.scope(&manifest.name);
        for (i, (name, path)) in res.module_paths().into_iter().enumerate() {
            let path = collect_dir(&path, &format!("deps/{i}"), &mut files).map_err(|e| format!("module `{name}`: {e}"))?;
            deps.push((name, path));
        }
    }
    let payload = pkg::payload::Payload { entry, files, deps, manifest: std::fs::read(manifest_path).ok() };
    Ok((manifest.name, payload))
}

/// Recusa um programa que declara bibliotecas nativas (`[ffi]`) para um alvo que não as carrega. Sem isto,
/// o executável era gerado e só falhava na máquina de destino.
fn check_features(triple: &str, payload: &pkg::payload::Payload) -> Result<(), String> {
    let allow = match payload.manifest.as_deref().map(String::from_utf8_lossy) {
        Some(s) => pkg::Manifest::parse(&s)?.ffi_allow,
        None => Vec::new(),
    };
    check_ffi(triple, &allow)
}

fn check_ffi(triple: &str, allow: &[String]) -> Result<(), String> {
    if allow.is_empty() {
        return Ok(());
    }
    ayize_target::supports(triple, ayize_target::Feature::Ffi)
        .map_err(|e| format!("{e}\n  Ayize.toml allows native libraries: {}", allow.join(", ")))
}

/// Que runtimes o `ayize build` usa.
enum BuildFor {
    /// Este `ayize`, para esta máquina.
    Host,
    Target(String),
    AllTargets,
}

impl BuildFor {
    /// Os alvos pedidos: nenhum para esta máquina; com `--all-targets`, os que têm o pacote instalado.
    fn targets(&self, kind: pkg::toolchain::Kind) -> Result<Vec<&'static ayize_target::Target>, String> {
        match self {
            BuildFor::Host => Ok(Vec::new()),
            BuildFor::Target(t) => Ok(vec![ayize_target::parse(t)?]),
            BuildFor::AllTargets => {
                let v: Vec<_> =
                    ayize_target::build_targets().filter(|t| pkg::toolchain::installed(t, kind).is_some()).collect();
                if v.is_empty() {
                    let flag = if kind == pkg::toolchain::Kind::Native { " --native" } else { "" };
                    return Err(format!("no targets are installed\n  fix: ayize toolchain add <target>{flag}"));
                }
                Ok(v)
            }
        }
    }

    /// Constrói para cada alvo. Um que falha não impede os outros; no fim diz-se quais falharam.
    fn each(
        &self,
        targets: Vec<&'static ayize_target::Target>,
        build: impl Fn(&'static ayize_target::Target) -> Result<(), String>,
    ) -> Result<(), String> {
        let failed: Vec<_> = targets.into_iter().filter_map(|t| build(t).err().map(|e| (t.name(), e))).collect();
        match failed.as_slice() {
            [] => Ok(()),
            [(_, e)] if matches!(self, BuildFor::Target(_)) => Err(e.clone()),
            many => {
                for (t, e) in many {
                    eprintln!("{t}: {e}");
                }
                Err(format!("failed for: {}", many.iter().map(|(t, _)| *t).collect::<Vec<_>>().join(", ")))
            }
        }
    }
}

/// Gera um executável: o `runtime` com o programa dentro.
fn write_bundle(
    runtime: Vec<u8>,
    triple: &str,
    name: &str,
    payload: &pkg::payload::Payload,
    dir: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let bytes = pkg::payload::bundle(runtime, payload, name)?;
    let out = dir.join(format!("{name}{}", ayize_target::exe_suffix(triple)));
    pkg::payload::write_executable(&bytes, &out)?;
    Ok(out)
}

/// O próprio `ayize`, como runtime para esta máquina.
fn host_runtime() -> Result<Vec<u8>, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate the ayize runtime: {e}"))?;
    std::fs::read(&exe).map_err(|e| format!("could not read runtime `{}`: {e}", exe.display()))
}

/// `ayize build` — produz `./build/<name>`, ou `./build/<alvo>/<name>` com `--target` e `--all-targets`.
fn cmd_build(target: BuildFor, deps: DepFlags) -> ExitCode {
    match build(target, deps) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ayize build: {e}");
            ExitCode::FAILURE
        }
    }
}

fn build(what: BuildFor, deps: DepFlags) -> Result<(), String> {
    // O nome do alvo primeiro: um erro de escrita não deve esperar pela resolução das dependências.
    let targets = what.targets(pkg::toolchain::Kind::Runtime)?;
    let root = pkg::find_project_root().ok_or("not inside a project (no Ayize.toml)")?;
    let (name, payload) = collect_payload(&root, deps)?;
    let dir = root.join("build");
    if let BuildFor::Host = what {
        let triple = ayize_target::host_triple();
        check_features(triple, &payload)?;
        let out = write_bundle(host_runtime()?, triple, &name, &payload, &dir)?;
        println!("built {name} → {}", out.display());
        return Ok(());
    }
    what.each(targets, |t| {
        check_features(t.triple, &payload)?;
        let out = write_bundle(pkg::toolchain::runtime(t)?, t.triple, &name, &payload, &dir.join(t.name()))?;
        println!("built {name} for {} → {}", t.name(), out.display());
        Ok(())
    })
}

#[derive(Subcommand)]
enum ToolchainCmd {
    /// Instala o que um alvo precisa, da release desta versão ou de um ficheiro.
    Add {
        /// O alvo: `linux-x64`, `linux-arm64`, `macos-arm64`, `macos-x64`, `windows-x64`, `wasm`, ou o triple.
        #[arg(required_unless_present = "file")]
        target: Option<String>,
        /// As bibliotecas do `ayize build --native --target`, em vez do runtime do `build --target`.
        #[arg(long, conflicts_with = "file")]
        native: bool,
        /// Um pacote `.aytc` já descarregado (não usa a rede; a verificação é a mesma).
        #[arg(long)]
        file: Option<std::path::PathBuf>,
    },
    /// Mostra os alvos, e a versão dos que estão instalados.
    List,
    /// Remove o que está instalado para um alvo.
    Remove { target: String },
}

fn cmd_toolchain(cmd: ToolchainCmd) -> ExitCode {
    let run = || -> Result<(), String> {
        match cmd {
            ToolchainCmd::Add { target, native, file } => {
                use pkg::toolchain::Kind;
                let target = target.map(|t| ayize_target::parse(&t)).transpose()?;
                let (t, kind) = match (file, target) {
                    (Some(f), t) => pkg::toolchain::add_file(&f, t)?,
                    (None, Some(t)) => {
                        let kind = if native { Kind::Native } else { Kind::Runtime };
                        if native {
                            t.native_from(ayize_target::host_triple())?;
                        }
                        pkg::toolchain::add_download(t, kind)?;
                        (t, kind)
                    }
                    (None, None) => return Err("name a target".into()),
                };
                let what = if kind == Kind::Native { " native libraries" } else { "" };
                println!("installed {}{what} (ayize {})", t.name(), env!("CARGO_PKG_VERSION"));
            }
            ToolchainCmd::List => {
                for t in ayize_target::build_targets() {
                    let state = |kind| match pkg::toolchain::installed(t, kind) {
                        None => "not installed".to_string(),
                        Some(Ok(v)) => format!("installed, ayize {v}"),
                        Some(Err(e)) => format!("unusable: {e}"),
                    };
                    let (name, runtime) = (t.name(), state(pkg::toolchain::Kind::Runtime));
                    println!("{name:<12} {:<28} {runtime}", t.triple);
                    if pkg::toolchain::installed(t, pkg::toolchain::Kind::Native).is_some() {
                        println!("{:<12} {:<28} {}", "", "  native libraries", state(pkg::toolchain::Kind::Native));
                    }
                }
            }
            ToolchainCmd::Remove { target } => {
                let t = ayize_target::parse(&target)?;
                if !pkg::toolchain::remove(t)? {
                    return Err(format!("{} is not installed", t.name()));
                }
                println!("removed {}", t.name());
            }
        }
        Ok(())
    };
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ayize toolchain: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Compila `src` para um binário nativo em `out`: para esta máquina, ou para `target`. Sem a feature `jit`,
/// recusa de forma limpa (igual ao `--jit`), sem cair noutro caminho.
#[cfg(feature = "jit")]
fn try_compile_native(
    src: &str,
    out: &std::path::Path,
    ffi_allow: &[String],
    cpu: ayize_target::Cpu,
    target: Option<&'static ayize_target::Target>,
) -> Result<(), String> {
    use ayize_compiler::llvm::{compile_to_native, NativeBuild};
    match target {
        None => compile_to_native(src, out, ffi_allow, &NativeBuild::Host(cpu)),
        Some(t) => {
            let libs = pkg::toolchain::NativeLibs::load(t)?;
            compile_to_native(src, out, ffi_allow, &NativeBuild::Target(t, &|name, to| libs.write(name, to)))
        }
    }
}

#[cfg(not(feature = "jit"))]
fn try_compile_native(
    _src: &str,
    _out: &std::path::Path,
    _ffi_allow: &[String],
    _cpu: ayize_target::Cpu,
    _target: Option<&'static ayize_target::Target>,
) -> Result<(), String> {
    Err(
        "native build requires the 'jit' feature (rebuild with --features jit; needs LLVM 18)"
            .to_string(),
    )
}

/// `ayize build --native [file] [-o out] [--target alvo]` — compilação AOT para um binário nativo
/// (AEP-0019 Fase 3, AEP-0034 Fase 2). Default do ficheiro: o entrypoint do projecto; default do output:
/// o nome-base da fonte (ex.: `fib.az` → `./fib`), em `build/<alvo>/` com `--target`.
fn cmd_build_native(ficheiro: Option<String>, output: Option<String>, cpu: ayize_target::Cpu, what: BuildFor) -> ExitCode {
    match build_native(ficheiro, output, cpu, what) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ayize build --native: {e}");
            ExitCode::FAILURE
        }
    }
}

fn build_native(ficheiro: Option<String>, output: Option<String>, cpu: ayize_target::Cpu, what: BuildFor) -> Result<(), String> {
    let host = matches!(what, BuildFor::Host);
    if !host && cpu == ayize_target::Cpu::Native {
        return Err("`--cpu=native` is the CPU of this machine; it can't be used with `--target`".into());
    }
    if output.is_some() && matches!(what, BuildFor::AllTargets) {
        return Err("`-o` names one file; `--all-targets` writes one per target, in build/<target>/".into());
    }
    let targets = what.targets(pkg::toolchain::Kind::Native)?;
    // resolve a fonte (ficheiro explícito ou o entrypoint do projecto via Ayize.toml).
    let path = std::path::PathBuf::from(resolve_entry(ficheiro)?);
    let src = std::fs::read_to_string(&path).map_err(|e| format!("error reading '{}': {e}", path.display()))?;
    // análise estática primeiro: recusa compilar se houver ERROS (avisos não bloqueiam).
    let diags = analyse_program(&path, &src).map_err(|e| {
        // O trecho do código vai numa mensagem à parte: o prefixo do comando desalinhava-o.
        eprintln!("{}", fmt_driver_error(&path.display().to_string(), e));
        format!("{}: will not build", path.display())
    })?;
    let errors: Vec<_> = diags.iter().filter(|d| d.is_error()).collect();
    if !errors.is_empty() {
        for d in &errors {
            eprintln!("  [{}] {}", d.code, d.msg);
        }
        return Err(format!("{}: will not build — {} error(s)", path.display(), errors.len()));
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("a.out");
    // As bibliotecas nativas que o projecto autoriza ficam gravadas no executável, como no `ayize build`.
    let root = pkg::find_project_root();
    let allow = match &root {
        Some(root) => pkg::manifest::read_ffi_allow(&root.join("Ayize.toml"))?,
        None => Vec::new(),
    };
    if host {
        // output: explícito, ou o nome-base da fonte (sem extensão), no directório actual.
        let out = std::path::PathBuf::from(output.unwrap_or_else(|| stem.to_string()));
        try_compile_native(&src, &out, &allow, cpu, None)?;
        println!("built native binary → {}", out.display());
        return Ok(());
    }
    what.each(targets, |t| {
        t.native_from(ayize_target::host_triple())?;
        check_ffi(t.triple, &allow)?;
        let out = match &output {
            Some(o) => std::path::PathBuf::from(o),
            None => {
                let dir = root.clone().unwrap_or_default().join("build").join(t.name());
                std::fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
                dir.join(format!("{stem}{}", t.exe_suffix()))
            }
        };
        try_compile_native(&src, &out, &allow, cpu, Some(t))?;
        println!("built native binary for {} → {}", t.name(), out.display());
        Ok(())
    })
}

/// `ayize install [path]` — constrói e instala em `~/.ayize/bin/<name>`.
fn cmd_install(path: Option<String>, flags: DepFlags) -> ExitCode {
    let root = match path {
        Some(p) => match std::path::PathBuf::from(&p).canonicalize() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("ayize install: cannot resolve `{p}`: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => match pkg::find_project_root() {
            Some(r) => r,
            None => {
                eprintln!("ayize install: not inside a project (no Ayize.toml)");
                return ExitCode::FAILURE;
            }
        },
    };
    let (name, payload) = match collect_payload(&root, flags) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("ayize install: {e}");
            return ExitCode::FAILURE;
        }
    };
    let bin_dir = match pkg::git::ayize_home() {
        Ok(h) => h.join("bin"),
        Err(e) => {
            eprintln!("ayize install: {e}");
            return ExitCode::FAILURE;
        }
    };
    let triple = ayize_target::host_triple();
    let installed = check_features(triple, &payload)
        .and_then(|()| host_runtime())
        .and_then(|rt| write_bundle(rt, triple, &name, &payload, &bin_dir));
    match installed {
        Ok(out) => {
            println!("installed {} → {}", name, out.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ayize install: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `ayize update` — sobe os mínimos do `Ayize.toml` (ver `pkg::upgrades`) e resolve de novo.
fn cmd_update(offline: bool) -> ExitCode {
    if offline {
        eprintln!("ayize update: it looks for new versions, and --offline does not use the network\n  hint: run it with network access; the other commands accept --offline");
        return ExitCode::FAILURE;
    }
    let root = match pkg::find_project_root() {
        Some(r) => r,
        None => {
            eprintln!("ayize update: not inside a project (no Ayize.toml)");
            return ExitCode::FAILURE;
        }
    };
    report("update", update(&root))
}

fn update(root: &std::path::Path) -> Result<(), String> {
    let project = Project::open(root)?;
    let chosen: Vec<usize> = if project.all() { (0..project.members.len()).collect() } else { vec![editable(&project)?] };
    let (mut edited, mut lists) = (Vec::new(), Vec::new());
    for i in chosen {
        let (content, list) = pkg::upgrades(&pkg::manifest::read(&project.members[i].dir.join("Ayize.toml"))?)?;
        edited.push((i, content));
        lists.push((i, list));
    }
    let (res, changes) = pkg::apply_manifests(&project, &edited, pkg::Mode::Refresh)?;
    let indent = if project.all() { "  " } else { "" };
    for (i, list) in lists.iter().filter(|(_, l)| !l.is_empty()) {
        if project.all() {
            println!("{}", project.members[*i].manifest.name);
        }
        for u in list {
            let newer = u.incompatible.as_ref().map(|v| format!("{v} exists, not compatible"));
            match (&u.to, newer) {
                (Some(to), None) => println!("{indent}{}  {} → {to}", u.name, u.from),
                (Some(to), Some(n)) => println!("{indent}{}  {} → {to}  ({n})", u.name, u.from),
                (None, None) => println!("{indent}{}  {} (up to date)", u.name, u.from),
                (None, Some(n)) => println!("{indent}{}  {} (up to date; {n})", u.name, u.from),
            }
        }
    }
    // as transitivas que mudaram por arrasto.
    for (_, line) in changes.iter().filter(|(name, _)| !lists.iter().flat_map(|(_, l)| l).any(|u| u.name == *name)) {
        println!("{line}");
    }
    if lists.iter().all(|(_, l)| l.is_empty()) {
        println!("no dependencies with a `tag` in Ayize.toml");
    }
    for (i, _) in &edited {
        let m = &project.members[*i];
        print_ffi_requests(&m.dir, &res.scope(&m.manifest.name));
    }
    Ok(())
}

/// `ayize vendor` — copia as deps git para `vendor/` (ver `pkg::vendor`).
fn cmd_vendor(flags: DepFlags) -> ExitCode {
    let Some(root) = pkg::find_project_root() else {
        eprintln!("ayize vendor: not inside a project (no Ayize.toml)");
        return ExitCode::FAILURE;
    };
    pkg::git::set_offline(flags.offline);
    match Project::open(&root).and_then(|p| pkg::vendor(&p, flags.locked)) {
        Ok((n, skipped)) => {
            println!("vendored {n} git dependency(ies) into vendor/ (content hashes verified)");
            if !skipped.is_empty() {
                println!("not copied (path dependencies, already on disk): {}", skipped.join(", "));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ayize vendor: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `ayize tree` — imprime o grafo de dependências (indentado).
fn cmd_tree(flags: DepFlags) -> ExitCode {
    let root = match pkg::find_project_root() {
        Some(r) => r,
        None => {
            eprintln!("ayize tree: not inside a project (no Ayize.toml)");
            return ExitCode::FAILURE;
        }
    };
    pkg::git::set_offline(flags.offline);
    let tree = || {
        let project = Project::open(&root)?;
        let res = pkg::resolve_and_lock(&project, flags.locked)?;
        for m in project.members.iter().filter(|m| project.all() || Some(&m.dir) == project.current().map(|c| &c.dir)) {
            let res = res.scope(&m.manifest.name);
            println!("{}", m.manifest.name);
            let mut seen = std::collections::HashSet::new();
            for name in res.direct.iter().flat_map(|(_, d)| d) {
                print_tree_node(&res, name, 1, &mut seen);
            }
        }
        Ok(())
    };
    report("tree", tree())
}

fn print_tree_node(
    res: &pkg::Resolution,
    name: &str,
    depth: usize,
    seen: &mut std::collections::HashSet<String>,
) {
    let indent = "  ".repeat(depth);
    if let Some(dep) = res.deps.get(name) {
        let pin = dep
            .locked
            .rev
            .as_deref()
            .map(|r| format!("@{}", &r[..r.len().min(12)]))
            .unwrap_or_else(|| {
                dep.locked.source.strip_prefix("path+").map(|p| format!(" (path {p})")).unwrap_or_default()
            });
        println!("{indent}{name}{pin}");
        if !seen.insert(name.to_string()) {
            println!("{indent}  (*)"); // já expandido acima
            return;
        }
        let mut children = dep.children.clone();
        children.sort();
        for c in &children {
            print_tree_node(res, c, depth + 1, seen);
        }
    } else {
        println!("{indent}{name} (unresolved)");
    }
}

/// O que tem de ser verdade antes de criar a tag, que não se pode mudar depois: diz a versão do
/// manifesto, tudo passa na análise e nos testes, e o que se validou é o que está no commit.
fn check_publishable(root: &std::path::Path, manifest: &pkg::Manifest, tag: &str) -> Result<(), String> {
    if pkg::semver::Version::parse(tag) != pkg::semver::Version::parse(&manifest.version) {
        return Err(format!(
            "tag `{tag}` does not match the package version `{}`\n  hint: change `version` in Ayize.toml and commit it",
            manifest.version
        ));
    }
    std::env::set_current_dir(root).map_err(|e| format!("could not enter `{}`: {e}", root.display()))?;
    let files = project_sources(std::path::Path::new(""))?;
    if files.is_empty() {
        return Err("the package has no .az files in src/".to_string());
    }
    let mut errors = 0;
    for f in &files {
        let path = f.to_string_lossy();
        let src = std::fs::read_to_string(f).map_err(|e| format!("could not read `{path}`: {e}"))?;
        match analyse_program(path.as_ref().as_ref(), &src) {
            Ok(diags) => {
                for d in diags.iter().filter(|d| d.is_error()) {
                    eprintln!("{}", fmt_diag_python(&path, &src, d));
                    errors += 1;
                }
            }
            Err(e) => {
                eprintln!("{}", fmt_driver_error(&path, e));
                errors += 1;
            }
        }
    }
    if errors > 0 {
        return Err(format!("package has {errors} error(s); fix them first"));
    }
    let deps = resolve_deps(DepFlags::default())?;
    set_ffi_policy(Vec::new(), deps.as_ref())?;
    let opts = TestOptions { run: testproc::RunOptions::default(), allow_empty: true, member: false };
    if run_test_files(&files, "this package", &opts) != ExitCode::SUCCESS {
        return Err("tests failing; fix them first".to_string());
    }
    // No fim: a resolução pode ter mudado o lock, e os testes podem ter escrito ficheiros.
    let dirty = pkg::git::uncommitted(root)?;
    if !dirty.is_empty() {
        return Err(format!(
            "there are uncommitted changes, and the tag would not include them:\n{dirty}\n  hint: commit them, or add them to .gitignore"
        ));
    }
    Ok(())
}

/// `ayize publish [--tag vX.Y.Z] [--push]` — modelo Go: valida e cria uma tag git.
fn cmd_publish(tag: Option<String>, push: bool) -> ExitCode {
    let root = match pkg::find_project_root() {
        Some(r) => r,
        None => {
            eprintln!("ayize publish: not inside a project (no Ayize.toml)");
            return ExitCode::FAILURE;
        }
    };
    let manifest = Project::open(&root).and_then(|p| match p.current() {
        Some(m) if m.dir != p.root => Err(format!(
            "`{}` is a member of a workspace, and cannot be published on its own yet: a version tag is of the whole \
             repository, and a git dependency reads the Ayize.toml at its root\n  hint: to publish it, give it a \
             repository of its own",
            m.manifest.name
        )),
        Some(m) => Ok(m.manifest.clone()),
        None => Err("this is the root of a workspace with no [package]: there is nothing to publish".to_string()),
    });
    let manifest = match manifest {
        Ok(m) => m,
        Err(e) => {
            eprintln!("ayize publish: {e}");
            return ExitCode::FAILURE;
        }
    };
    // valida o manifesto: nome + versão semver.
    if pkg::semver::Version::parse(&manifest.version).is_none() {
        eprintln!("ayize publish: package version `{}` is not valid semver", manifest.version);
        return ExitCode::FAILURE;
    }
    let tag = tag.unwrap_or_else(|| format!("v{}", manifest.version));
    if pkg::semver::Version::parse(&tag).is_none() {
        eprintln!("ayize publish: tag `{tag}` is not valid semver (use vX.Y.Z)");
        return ExitCode::FAILURE;
    }
    if !pkg::git::is_git_repo(&root) {
        eprintln!("ayize publish: not a git repository (run `git init` and commit first)");
        return ExitCode::FAILURE;
    }
    if let Err(e) = check_publishable(&root, &manifest, &tag) {
        eprintln!("ayize publish: {e}");
        return ExitCode::FAILURE;
    }
    let msg = format!("{} {}", manifest.name, tag);
    if let Err(e) = pkg::git::create_annotated_tag(&root, &tag, &msg) {
        eprintln!("ayize publish: {e}");
        return ExitCode::FAILURE;
    }
    println!("created annotated tag {tag}");
    if push {
        if let Err(e) = pkg::git::push_tags(&root) {
            eprintln!("ayize publish: {e}");
            return ExitCode::FAILURE;
        }
        println!("pushed tags to remote");
    } else if pkg::git::has_remote(&root) {
        println!("to publish, run:  git push --tags   (others can then `ayize add {} <url>@{tag}`)", manifest.name);
    } else {
        println!("no git remote configured; add one and `git push --tags` to publish");
    }
    ExitCode::SUCCESS
}

/// `ayize bench train` — benchmark de treino de referência (ADR-0010). O JSON vai para o
/// stdout (e para `--out`, se dado); o resumo legível vai para o stderr.
fn cmd_bench_train(
    preset: Option<&str>,
    steps: Option<usize>,
    peak_tflops: Option<f64>,
    out: Option<&str>,
) -> ExitCode {
    use ayize_stdlib::trainbench;
    let name = preset.unwrap_or("tiny");
    let Some(mut cfg) = trainbench::preset(name) else {
        eprintln!(
            "error: unknown preset `{name}` (available: {})",
            trainbench::PRESETS.join(", ")
        );
        return ExitCode::FAILURE;
    };
    if let Some(n) = steps {
        cfg.steps = n;
    }
    let backend = if cfg!(feature = "gpu-cuda") {
        "cpu+cuda (large matmuls)"
    } else if cfg!(feature = "gpu") {
        "cpu+wgpu (large matmuls)"
    } else {
        "cpu"
    };
    let meta = trainbench::Meta {
        version: env!("CARGO_PKG_VERSION").to_string(),
        commit: option_env!("AYIZE_COMMIT").unwrap_or("unknown").to_string(),
        backend: backend.to_string(),
    };
    let meter = ayize_stdlib::energy::Meter::open();
    let report = match trainbench::run(&cfg, meta, peak_tflops.map(|t| t * 1e12), meter) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: bench train failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let json = report.to_json();
    if let Some(path) = out {
        if let Err(e) = std::fs::write(path, format!("{json}\n")) {
            eprintln!("error: cannot write '{path}': {e}");
            return ExitCode::FAILURE;
        }
    }
    println!("{json}");
    let jpt = report
        .joules_per_token()
        .map_or_else(|| "n/a".to_string(), |j| format!("{:.3} mJ/token", j * 1e3));
    let mfu = report
        .mfu()
        .map_or_else(|| "n/a".to_string(), |m| format!("{:.1}%", m * 100.0));
    eprintln!(
        "bench train [{}] {} params · {:.0} tokens/s · p50 {:.1} ms/step · MFU {mfu} · energy {jpt}",
        cfg.preset,
        report.params,
        report.tokens_s(),
        report.step_ms_percentile(50.0),
    );
    if let Err(why) = &report.energy {
        eprintln!("  energy not measured: {why}");
    }
    ExitCode::SUCCESS
}

/// `ayize lint [ficheiro|pasta]` — a mesma análise do `check`, com um diagnóstico por linha.
fn cmd_lint(target: Option<&str>, format: OutputFormat, deps: Option<&pkg::Resolution>) -> ExitCode {
    if format == OutputFormat::Json {
        return report_json(target, "lint", deps);
    }
    for_each_source(target, "lint", deps, lint_file, |files, t| {
        if t.errors + t.warnings == 0 {
            println!("✓ {files} files: no lint findings");
        } else {
            println!("\n{files} files: {} error(s), {} warning(s)", t.errors, t.warnings);
        }
    })
}

fn lint_file(path: &str, many: bool) -> Found {
    let Some((src, diags)) = analyse_source(path) else { return Found { errors: 1, warnings: 0 } };
    for d in diags.iter().take(MAX_SHOWN_DIAGS) {
        // Sem posição real, não se inventa uma linha.
        let line = match (d.span_start, d.span_end) {
            (Some(start), Some(end)) if end > start => format!(":{}", ayize_lexer::line_col(&src, start).0),
            _ => String::new(),
        };
        let kind = if d.is_error() { "error" } else { "warning" };
        println!("{path}{line}: [{}] {kind}: {}", d.code, d.msg);
    }
    note_hidden_diags(diags.len());
    let errors = diags.iter().filter(|d| d.is_error()).count();
    let warnings = diags.len() - errors;
    if !many {
        if diags.is_empty() {
            println!("✓ {path}: no lint findings");
        } else {
            println!("\n{path}: {errors} error(s), {warnings} warning(s)");
        }
    }
    Found { errors, warnings }
}

/// `ayize doc [--out dir]` — gera a referência da API (stdlib + pacote actual) em
/// markdown e HTML. O HTML é consumível por um browser (e por `ayize serve doc`).
fn cmd_doc(out: &str) -> ExitCode {
    let out_dir = std::path::PathBuf::from(out);
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        eprintln!("ayize doc: could not create `{}`: {e}", out_dir.display());
        return ExitCode::FAILURE;
    }

    let sections = doc_sections();
    let mut md = format!("# Ayize — Standard Library Reference\n\nGenerated by `ayize doc` (ayize {}).\n\n{PURE_NOTE}\n\n", env!("CARGO_PKG_VERSION"));
    for (title, note, lines) in &sections {
        md.push_str(&format!("## {title}\n\n"));
        if !note.is_empty() {
            md.push_str(&format!("Import with `{note}`.\n\n"));
        }
        md.push_str(&format!("```ayize\n{}\n```\n\n", lines.join("\n")));
    }

    // documentação do pacote actual (outline das funções de topo), se houver.
    if let Some(root) = pkg::find_project_root() {
        if let Ok(manifest) = pkg::Manifest::load(&root.join("Ayize.toml")) {
            let entry = root.join(manifest.entry_file());
            if let Ok(src) = std::fs::read_to_string(&entry) {
                if let Ok(outline) = ayize_driver::docs(&src) {
                    md.push_str(&format!("# Package `{}`\n\n", manifest.name));
                    for d in outline {
                        let params = d.params.join(", ");
                        md.push_str(&format!("### `{}({})`\n\n", d.name, params));
                        if let Some(doc) = d.doc {
                            md.push_str(&format!("{}\n\n", doc));
                        }
                    }
                }
            }
        }
    }

    let md_path = out_dir.join("reference.md");
    if let Err(e) = std::fs::write(&md_path, &md) {
        eprintln!("ayize doc: could not write `{}`: {e}", md_path.display());
        return ExitCode::FAILURE;
    }

    // HTML simples (consumível por browser / serve doc).
    let html = doc_to_html(&sections);
    let html_path = out_dir.join("reference.html");
    if let Err(e) = std::fs::write(&html_path, &html) {
        eprintln!("ayize doc: could not write `{}`: {e}", html_path.display());
        return ExitCode::FAILURE;
    }

    println!(
        "generated API reference: {} and {}",
        md_path.display(),
        html_path.display()
    );
    ExitCode::SUCCESS
}

/// O que quer dizer a marca das assinaturas, nas duas formas da referência.
const PURE_NOTE: &str = "Functions marked @pure can be used in a @pure function; the others do I/O or change a value.";

/// Uma secção da referência: o título, o `import` que a traz (vazio se não precisa), e as assinaturas.
type DocSection = (String, String, Vec<String>);

/// As funções globais, os módulos e os tipos da biblioteca, das mesmas assinaturas que o `ayize check` usa.
fn doc_sections() -> Vec<DocSection> {
    let lib = ayize_parser::stdlib::stdlib();
    let lines = |prefix: &str, g: &ayize_parser::stdlib::Group| -> Vec<String> {
        let mark = |e| if e == ayize_parser::stdlib::Effect::Pure { "@pure " } else { "" };
        let lets = g.lets.values().map(|c| format!("{prefix}{}", c.text));
        lets.chain(g.fns.values().flatten().map(|s| format!("{}{prefix}{}", mark(s.effect), s.text))).collect()
    };
    let mut out: Vec<DocSection> = Vec::new();
    if let Some(g) = lib.modules.get("builtins") {
        out.push(("Global functions".to_string(), String::new(), lines("", g)));
    }
    for (name, g) in lib.modules.iter().filter(|(n, _)| *n != "builtins") {
        let module = name.split('.').next().unwrap_or(name);
        out.push((format!("Module {name}"), format!("import {module}"), lines(&format!("{name}."), g)));
    }
    for (name, g) in &lib.types {
        out.push((format!("Type {}", g.title(name)), String::new(), lines(".", g)));
    }
    out
}

/// Gera o HTML da referência (página única, sem dependências).
fn doc_to_html(sections: &[DocSection]) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let mut body = String::from("<h1>Ayize — Standard Library Reference</h1>\n<p>Generated by <code>ayize doc</code>.</p>\n");
    body.push_str(&format!("<p>{PURE_NOTE}</p>\n"));
    for (title, note, lines) in sections {
        body.push_str(&format!("<h2>{}</h2>\n", esc(title)));
        if !note.is_empty() {
            body.push_str(&format!("<p>Import with <code>{note}</code>.</p>\n"));
        }
        body.push_str(&format!("<pre>{}</pre>\n", esc(&lines.join("\n"))));
    }
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>Ayize — API Reference</title>\
         <style>body{{font:16px/1.6 -apple-system,Segoe UI,Roboto,sans-serif;max-width:860px;margin:40px auto;padding:0 20px;color:#e6edf3;background:#0d1117}}\
         code,pre{{background:#161b22;padding:1px 5px;border-radius:4px}}pre{{padding:10px 14px;overflow-x:auto}}h2{{color:#7ee787;border-top:1px solid #30363d;padding-top:14px}}a{{color:#79c0ff}}</style>\
         </head><body>\n{body}</body></html>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::{check_features, manifest_add_dep, pkg};

    /// Um projecto com `[ffi]` não se empacota para um alvo que não carrega bibliotecas (AEP-0034).
    #[test]
    fn ffi_num_alvo_sem_dlopen_e_recusado_no_build() {
        let payload = |ffi: &str| pkg::payload::Payload {
            entry: "app/main.az".into(),
            files: vec![],
            deps: vec![],
            manifest: Some(format!("[package]\nname = \"x\"\nversion = \"0.1.0\"\n{ffi}").into_bytes()),
        };
        let with = payload("[ffi]\nallow = [\"z\"]\n");
        let e = check_features("x86_64-unknown-linux-musl", &with).unwrap_err();
        assert!(e.contains("FFI") && e.contains("x86_64-unknown-linux-musl") && e.ends_with(": z"), "{e}");
        assert_eq!(check_features("x86_64-unknown-linux-gnu", &with), Ok(()));
        assert_eq!(check_features("x86_64-unknown-linux-musl", &payload("")), Ok(()));
    }

    use super::{doc_response, runtime_hint_for_code, DEV_HTML, DOC_HTML};

    /// A dica vem do tipo do receptor, nunca do nome do método nem da lista de sugestões.
    #[test]
    fn dica_de_metodo_segue_o_receptor() {
        let dica = |code, msg| runtime_hint_for_code(code, msg).unwrap_or("");
        assert!(dica("E0543", "cannot call method `map` on result").contains("is_ok, is_err, unwrap_or"));
        assert!(dica("E0542", "map has no method `list`").contains("keys, values"));
        assert!(dica("E0542", "list has no method `map_ok`").contains("push, pop"));
        assert!(dica("E0542", "string has no method `map`").contains("trim, upper"));
        assert_eq!(dica("E0543", "cannot call method `map` on integer"), "");
        assert_eq!(dica("E0542", "Dataset has no method `x` (try map/filter/len)"), "");
        assert_eq!(dica("E0542", "bytes has no method `map` (bytes are immutable)"), "");
    }

    #[test]
    fn serve_doc_entrega_pagina_estilo_e_script() {
        let pagina = doc_response("GET / HTTP/1.1\r\n", DOC_HTML, false);
        assert!(pagina.starts_with("HTTP/1.1 200 OK\r\nContent-Type: text/html"));
        assert!(pagina.contains(env!("CARGO_PKG_VERSION")));
        assert!(!pagina.contains("{{VERSION}}"));
        let (cabecalho, corpo) = pagina.split_once("\r\n\r\n").expect("cabeçalho e corpo");
        assert!(cabecalho.contains(&format!("Content-Length: {}\r\n", corpo.len())));
        assert!(doc_response("GET /doc.css HTTP/1.1", DOC_HTML, false).contains("Content-Type: text/css"));
        assert!(doc_response("GET /doc.js HTTP/1.1", DOC_HTML, false).contains("Content-Type: text/javascript"));
        assert!(doc_response("GET /search.js HTTP/1.1", DOC_HTML, false).contains("Content-Type: text/javascript"));
        assert!(doc_response("GET /en HTTP/1.1", DOC_HTML, false).contains("Location: /en/"));
        assert!(doc_response("GET /en/ HTTP/1.1", DOC_HTML, false).contains("<html lang=\"en\">"));
        assert!(doc_response("GET /en/ HTTP/1.1", DEV_HTML, false).starts_with("HTTP/1.1 404"));
        assert!(doc_response("GET /favicon.ico HTTP/1.1", DOC_HTML, false).starts_with("HTTP/1.1 404"));
    }

    #[test]
    fn serve_dev_az_redirecciona_so_sem_parametro() {
        assert!(doc_response("GET / HTTP/1.1", DEV_HTML, true).contains("Location: /?az=1"));
        assert!(doc_response("GET /?az=1 HTTP/1.1", DEV_HTML, true).starts_with("HTTP/1.1 200"));
        assert!(doc_response("GET /doc.js HTTP/1.1", DEV_HTML, true).starts_with("HTTP/1.1 200"));
    }

    /// Uma ligação interna partida não se vê a olho: numa doc com páginas, leva ao início.
    #[test]
    fn doc_sem_ancoras_partidas() {
        for (nome, html) in [("index.html", DOC_HTML), ("dev.html", DEV_HTML)] {
            for resto in html.split("href=\"#").skip(1) {
                let ancora = resto.split('"').next().unwrap_or("");
                assert!(html.contains(&format!("id=\"{ancora}\"")), "{nome}: #{ancora} não existe");
            }
        }
    }

    #[test]
    fn add_dep_cria_seccao_quando_ausente() {
        let m = "[package]\nname = \"app\"\nentry = \"src/main.az\"\n";
        let out = manifest_add_dep(m, "foo", "foo = { path = \"../foo\" }");
        assert!(out.contains("[dependencies]"));
        assert!(out.contains("foo = { path = \"../foo\" }"));
    }

    #[test]
    fn add_dep_insere_na_seccao_existente() {
        let m = "[package]\nname = \"app\"\n\n[dependencies]\nbar = { path = \"../bar\" }\n";
        let out = manifest_add_dep(m, "foo", "foo = { path = \"../foo\" }");
        assert!(out.contains("bar = { path = \"../bar\" }"));
        assert!(out.contains("foo = { path = \"../foo\" }"));
        // só uma secção [dependencies]
        assert_eq!(out.matches("[dependencies]").count(), 1);
    }

    #[test]
    fn add_dep_substitui_existente() {
        let m = "[package]\nname = \"app\"\n\n[dependencies]\nfoo = { path = \"../velho\" }\n";
        let out = manifest_add_dep(m, "foo", "foo = { path = \"../novo\" }");
        assert!(out.contains("../novo"));
        assert!(!out.contains("../velho"));
        assert_eq!(out.matches("foo =").count(), 1);
    }

    #[test]
    fn add_dep_git() {
        let m = "[package]\nname = \"app\"\nentry = \"src/main.az\"\n";
        let out = manifest_add_dep(m, "greet", "greet = { git = \"file:///tmp/greet\", tag = \"v1.0.0\" }");
        assert!(out.contains("greet = { git = \"file:///tmp/greet\", tag = \"v1.0.0\" }"));
    }
}
