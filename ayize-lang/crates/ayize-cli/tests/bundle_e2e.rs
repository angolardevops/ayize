//! Teste end-to-end do `ayize build`: cria um projecto, constrói um executável
//! self-contained, REMOVE a árvore de fontes e confirma que o binário corre na
//! mesma — prova de auto-contenção (deno-compile style).

use std::path::PathBuf;
use std::process::Command;

const EXE: &str = std::env::consts::EXE_SUFFIX;
const BIN: &str = if cfg!(windows) { "bin.exe" } else { "bin" };

/// O binário `ayize` compilado por este crate (injectado pelo Cargo nos testes).
fn ayize_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ayize"))
}

#[test]
fn build_produz_binario_self_contained() {
    let ayize = ayize_bin();
    // diretório de trabalho isolado.
    let work = std::env::temp_dir().join(format!("ayize-build-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();

    let proj = work.join("hello");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(
        proj.join("Ayize.toml"),
        "[package]\nname = \"hello\"\nversion = \"0.1.0\"\nentry = \"src/main.az\"\n",
    )
    .unwrap();
    std::fs::write(proj.join("src").join("main.az"), "fn main() { print(\"bundled-ok\") }\n").unwrap();

    // ayize build
    let out = Command::new(&ayize)
        .arg("build")
        .current_dir(&proj)
        .output()
        .expect("run ayize build");
    assert!(out.status.success(), "build failed: {}", String::from_utf8_lossy(&out.stderr));

    // move o binário para fora e APAGA a árvore de fontes. Não se copia: enquanto este processo tivesse a
    // cópia aberta para escrita, um programa lançado por outro teste herdava-a, e o Linux recusava
    // executá-la ("Text file busy").
    let bin = work.join(format!("hello-bin{EXE}"));
    std::fs::rename(proj.join("build").join(format!("hello{EXE}")), &bin).unwrap();
    std::fs::remove_dir_all(&proj).unwrap();

    // corre o binário standalone — sem fontes presentes.
    let run = Command::new(&bin).output().expect("run standalone binary");
    assert!(run.status.success(), "standalone run failed: {}", String::from_utf8_lossy(&run.stderr));
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(stdout.contains("bundled-ok"), "unexpected output: {stdout}");

    let _ = std::fs::remove_dir_all(&work);
}

/// Um projecto temporário: escreve `files`, constrói em `app/` e apaga as fontes. O executável corre com
/// uma pasta temporária só dele, para se ver o que lá deixa.
struct Bundle {
    work: PathBuf,
    expected: (Option<i32>, String),
}

impl Bundle {
    fn build(name: &str, files: &[(&str, &str)]) -> Bundle {
        let work = std::env::temp_dir().join(format!("ayize-bundle-e2e-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        for (path, text) in files {
            let p = work.join("src").join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        std::fs::create_dir_all(work.join("tmp")).unwrap();
        let app = work.join("src/app");
        let ayize = |cmd: &str| Command::new(ayize_bin()).arg(cmd).current_dir(&app).output().unwrap();
        let ran = ayize("run");
        let built = ayize("build");
        assert!(built.status.success(), "{name}: {}", String::from_utf8_lossy(&built.stderr));
        // Mover, não copiar: ver `build_produz_binario_self_contained`.
        std::fs::rename(app.join(format!("build/app{EXE}")), work.join(BIN)).unwrap();
        std::fs::remove_dir_all(work.join("src")).unwrap();
        Bundle { work, expected: (ran.status.code(), String::from_utf8_lossy(&ran.stdout).into_owned()) }
    }

    /// (código de saída, stdout, stderr); os dois primeiros têm de ser os do `ayize run`.
    fn run(&self) -> (Option<i32>, String, String) {
        let o = Command::new(self.work.join(BIN))
            .current_dir(&self.work)
            .env("TMPDIR", self.work.join("tmp"))
            .env("TMP", self.work.join("tmp"))
            .output()
            .unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let (code, out, err) = (o.status.code(), text(&o.stdout), text(&o.stderr));
        assert_eq!((code, &out), (self.expected.0, &self.expected.1), "{err}");
        (code, out, err)
    }

    fn left_behind(&self) -> usize {
        std::fs::read_dir(self.work.join("tmp")).unwrap().count()
    }
}

impl Drop for Bundle {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

fn app(deps: &str) -> String {
    format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"src/main.az\"\n\n[dependencies]\n{deps}")
}

fn library(name: &str, deps: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nlib = \"src/{name}.az\"\n\n[dependencies]\n{deps}")
}

/// Uma biblioteca com mais de um ficheiro. Duas bibliotecas e o programa têm um `inner.az`, e cada uma
/// usa o seu; e `one` depende de `two`, que o programa não declara.
#[test]
fn as_bibliotecas_levam_os_seus_ficheiros_internos() {
    let b = Bundle::build(
        "internos",
        &[
            ("app/Ayize.toml", &app("one = { path = \"../one\" }\n")),
            ("app/src/main.az", "import inner\nimport one\nfn main() { print(inner.word(), one.words()) }\n"),
            ("app/src/inner.az", "fn word() -> string { return \"app\" }\n"),
            ("one/Ayize.toml", &library("one", "two = { path = \"../two\" }\n")),
            ("one/src/one.az", "import inner\nimport two\nfn words() -> string { return inner.word() + \" \" + two.word() }\n"),
            ("one/src/inner.az", "import deeper\nfn word() -> string { return deeper.word() }\n"),
            ("one/src/deeper.az", "fn word() -> string { return \"one\" }\n"),
            ("two/Ayize.toml", &library("two", "")),
            ("two/src/two.az", "import inner\nfn word() -> string { return inner.word() }\n"),
            ("two/src/inner.az", "fn word() -> string { return \"two\" }\n"),
        ],
    );
    let (code, out, err) = b.run();
    assert_eq!((code, out.trim()), (Some(0), "app one two"), "{err}");
    assert_eq!(b.left_behind(), 0);
}

/// Um ficheiro do programa com o nome de uma dependência ganha-lhe, como no `ayize run`; e as tarefas
/// (`spawn`), que voltam a carregar os módulos, encontram-nos.
#[test]
fn o_ficheiro_ao_lado_ganha_a_dependencia() {
    let b = Bundle::build(
        "irmao",
        &[
            ("app/Ayize.toml", &app("two = { path = \"../two\" }\n")),
            ("app/src/main.az", "import two\nfn f(c: chan<dyn>) { c <- two.word() }\nfn main() { let c = chan(1)  spawn f(c)  print(<- c) }\n"),
            ("app/src/two.az", "fn word() -> string { return \"local\" }\n"),
            ("two/Ayize.toml", &library("two", "")),
            ("two/src/two.az", "fn word() -> string { return \"dependency\" }\n"),
        ],
    );
    assert_eq!(b.run().1.trim(), "local");
}

/// A entry pode ter qualquer nome, com um `main.az` ao lado, e o código do `os.exit` chega cá fora.
#[test]
fn a_entry_e_o_codigo_de_saida() {
    let manifest = app("").replace("src/main.az", "src/start.az");
    let b = Bundle::build(
        "exit",
        &[
            ("app/Ayize.toml", &manifest),
            ("app/src/start.az", "import word\nimport os\nfn main() { print(word.get())  os.exit(3) }\n"),
            ("app/src/word.az", "fn get() -> string { return \"beside\" }\n"),
            ("app/src/main.az", "fn main() { print(\"wrong entry\") }\n"),
        ],
    );
    let (code, out, err) = b.run();
    assert_eq!((code, out.trim()), (Some(3), "beside"), "{err}");
}

/// Corre onde não se pode escrever (um contentor `scratch` ou só de leitura): sem pasta temporária, e sem
/// ligar ao `AYIZE_MODULE_PATH` nem aos módulos da pasta de quem o corre. Os erros dizem o ficheiro.
#[test]
fn corre_sem_pasta_temporaria() {
    let b = Bundle::build(
        "sem-tmp",
        &[
            ("app/Ayize.toml", &app("two = { path = \"../two\" }\n")),
            ("app/src/main.az", "import two\nfn main() {\n  print(two.word())\n  let xs = [1]\n  print(xs[5])\n}\n"),
            ("two/Ayize.toml", &library("two", "")),
            ("two/src/two.az", "fn word() { return \"embedded\" }\n"),
        ],
    );
    std::fs::create_dir_all(b.work.join("ayize_modules")).unwrap();
    std::fs::write(b.work.join("ayize_modules/two.az"), "fn word() { return \"outside\" }\n").unwrap();
    let o = Command::new(b.work.join(BIN))
        .current_dir(&b.work)
        .env("TMPDIR", "/does-not-exist")
        .env("TMP", "/does-not-exist")
        .env("AYIZE_MODULE_PATH", format!("two={}", b.work.join("ayize_modules/two.az").display()))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "embedded", "{err}");
    assert_eq!(o.status.code(), Some(1));
    assert!(err.contains("<bundle>") && err.contains("main.az"), "{err}");
}

/// Um `.az` que não é UTF-8 e que ninguém importa não impede o programa de correr, como no `ayize run`.
/// Importado, é um erro que diz o ficheiro.
#[test]
fn ficheiro_que_nao_e_utf8() {
    let work = std::env::temp_dir().join(format!("ayize-latin1-e2e-{}", std::process::id()));
    let run = |main: &str| {
        std::fs::create_dir_all(work.join("src")).unwrap();
        std::fs::write(work.join("Ayize.toml"), app("")).unwrap();
        std::fs::write(work.join("src/main.az"), main).unwrap();
        std::fs::write(work.join("src/antigo.az"), b"// ol\xe1\nfn f() { return 1 }\n").unwrap();
        let o = Command::new(ayize_bin()).arg("build").current_dir(&work).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        Command::new(work.join(format!("build/app{EXE}"))).output().unwrap()
    };
    let o = run("fn main() { print(\"ok\") }\n");
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "ok", "{}", String::from_utf8_lossy(&o.stderr));
    let o = run("import antigo\nfn main() { print(antigo.f()) }\n");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && err.contains("antigo.az") && err.contains("valid UTF-8"), "{err}");
    let _ = std::fs::remove_dir_all(&work);
}

/// Em macOS, o executável passa na verificação estrita do `codesign` e pode voltar a ser assinado, o que
/// a notarização exige. Reconstruir por cima do que já correu também funciona.
#[cfg(target_os = "macos")]
#[test]
fn o_executavel_de_macos_pode_ser_assinado() {
    let manifest = app("");
    let b = Bundle::build("codesign", &[("app/Ayize.toml", &manifest), ("app/src/main.az", "fn main() { print(\"ok\") }\n")]);
    let codesign = |args: &[&str]| Command::new("codesign").args(args).arg(b.work.join(BIN)).output().unwrap();
    for args in [&["-v", "--strict"][..], &["-f", "-s", "-"], &["-v", "--strict"]] {
        let o = codesign(args);
        assert!(o.status.success(), "codesign {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(b.run().1.trim(), "ok");
    }
}

/// O `--target` diz o que falta: o alvo não existe, ou não está instalado, ou não se gera daqui.
#[test]
fn erros_do_target() {
    let work = std::env::temp_dir().join(format!("ayize-target-e2e-{}", std::process::id()));
    std::fs::create_dir_all(work.join("src")).unwrap();
    std::fs::write(work.join("Ayize.toml"), app("")).unwrap();
    std::fs::write(work.join("src/main.az"), "fn main() { print(1) }\n").unwrap();
    std::fs::write(work.join("fake.aytc"), "not a package").unwrap();
    let fails = |args: &[&str], want: &str| {
        let o = Command::new(ayize_bin()).args(args).current_dir(&work).env("AYIZE_HOME", work.join("home")).output().unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success() && err.contains(want), "{args:?}: {err}");
    };
    fails(&["build", "--target", "amiga"], "unknown target `amiga` (supported: linux-x64,");
    fails(&["build", "--target", "linux-arm64"], "fix: ayize toolchain add linux-arm64");
    fails(&["build", "--all-targets"], "no targets are installed");
    let native = |args: &[&str], want| fails(&[&["build", "--native"], args].concat(), want);
    native(&["--target", "amiga"], "unknown target `amiga`");
    native(&["--target", "windows-x64"], "native code for Windows is not supported yet");
    native(&["--all-targets"], "fix: ayize toolchain add <target> --native");
    native(&["--all-targets", "-o", "x"], "`-o` names one file");
    native(&["--target", "linux-x64", "--cpu=native"], "can't be used with `--target`");
    if !cfg!(target_os = "macos") {
        native(&["--target", "macos-arm64"], "it needs Apple's SDK");
    }
    if cfg!(feature = "jit") {
        native(&["--target", "linux-x64"], "fix: ayize toolchain add linux-x64 --native");
    }
    fails(&["toolchain", "add", "windows-x64", "--native"], "not supported yet");
    fails(&["toolchain", "add", "--file", "fake.aytc"], "not an ayize package");
    fails(&["toolchain", "remove", "linux-x64"], "linux-x64 is not installed");
    assert!(!work.join("home").exists(), "uma recusa não deixa nada");
    let _ = std::fs::remove_dir_all(&work);
}

/// O mesmo projecto dá o mesmo executável, byte a byte.
#[test]
fn o_build_e_reprodutivel() {
    let files: Vec<(String, String)> = (0..12).map(|i| (format!("app/src/m{i}.az"), format!("fn f() -> int {{ return {i} }}\n"))).collect();
    let manifest = app("");
    let mut all: Vec<(&str, &str)> = vec![("app/Ayize.toml", &manifest), ("app/src/main.az", "import m3\nfn main() { print(m3.f()) }\n")];
    all.extend(files.iter().map(|(p, t)| (p.as_str(), t.as_str())));
    let a = Bundle::build("repro-a", &all);
    all[2..].reverse();
    let b = Bundle::build("repro-b", &all);
    assert!(std::fs::read(a.work.join(BIN)).unwrap() == std::fs::read(b.work.join(BIN)).unwrap());
}
