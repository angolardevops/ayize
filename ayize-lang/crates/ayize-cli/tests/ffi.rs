//! FFI para C de ponta a ponta (AEP-0037), e cada regra da secção «Regra de segurança».
//!
//! A biblioteca de teste é compilada aqui com o `cc`, que já é preciso para ligar o próprio teste. O
//! construtor dela escreve num ficheiro: é assim que se vê se foi carregada, e não só se foi chamada.
#![cfg(all(unix, not(all(target_env = "musl", target_feature = "crt-static")), any(target_arch = "x86_64", target_arch = "aarch64")))]

use std::path::{Path, PathBuf};
use std::process::Command;

struct Proj {
    dir: PathBuf,
}

impl Drop for Proj {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const LIB_C: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <stdbool.h>
#include <unistd.h>
__attribute__((constructor)) static void ctor(void) {
    const char *p = getenv("FFI_CTOR");
    if (p) { FILE *f = fopen(p, "a"); if (f) { fputs("x", f); fclose(f); } }
}
double misto(int32_t a, double x, uint32_t b, float y, int64_t c, bool d) {
    return a + x * 10 + b * 100.0 + y * 1000.0 + c * 10000.0 + (d ? 1e6 : 0);
}
static char buf[32];
const char *ola(const char *n) { snprintf(buf, sizeof buf, "ola %s", n); return buf; }
static int dentro, maximo;
void lenta(void) {
    int n = __sync_add_and_fetch(&dentro, 1);
    if (n > maximo) maximo = n;
    usleep(60000);
    __sync_sub_and_fetch(&dentro, 1);
}
int32_t pico(void) { return maximo; }
typedef struct { int32_t soma; double peso; } Conta;
static int vivas;
Conta *conta_nova(int32_t inicial) {
    if (inicial < 0) return NULL;
    Conta *c = malloc(sizeof *c); c->soma = inicial; c->peso = 0.5; vivas++; return c;
}
int conta_cria(Conta **out) { *out = conta_nova(100); return 0; }
void conta_junta(Conta *c, int32_t n) { c->soma += n; }
int32_t conta_soma(const Conta *c) { return c ? c->soma : -1; }
void conta_le(const Conta *c, Conta *out) { *out = *c; }
int conta_fecha(Conta *c) { vivas--; free(c); return 3; }
int32_t contas_vivas(void) { return vivas; }
"#;

impl Proj {
    fn new(nome: &str, ffi: &str) -> Proj {
        let dir = std::env::temp_dir().join(format!("ayize-ffi-{nome}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("native")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let p = Proj { dir };
        p.write("Ayize.toml", &format!("[package]\nname = \"app\"\nentry = \"main.az\"\n{ffi}\n"));
        p
    }
    fn com_lib(self) -> Proj {
        self.write("t.c", LIB_C);
        let ok = Command::new("cc")
            .args(["-shared", "-fPIC", "-o", "native/libt.so", "t.c"])
            .current_dir(&self.dir)
            .status()
            .expect("cc");
        assert!(ok.success());
        self
    }
    fn write(&self, f: &str, s: &str) {
        let p = self.dir.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }
    fn ctor(&self) -> PathBuf {
        self.dir.join("ctor.txt")
    }
    fn cmd(&self, exe: &Path, args: &[&str]) -> (bool, String) {
        let o = Command::new(exe)
            .args(args)
            .current_dir(&self.dir)
            .env("FFI_CTOR", self.ctor())
            .env("AYIZE_HOME", self.dir.join("home"))
            .env_remove("AYIZE_MODULE_PATH")
            .output()
            .unwrap();
        let t = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        (o.status.success(), t)
    }
    fn az(&self, args: &[&str]) -> (bool, String) {
        self.cmd(Path::new(env!("CARGO_BIN_EXE_ayize")), args)
    }
    /// Escreve o programa e corre-o como projecto.
    fn run(&self, src: &str) -> (bool, String) {
        self.write("main.az", src);
        self.az(&["run"])
    }
}

/// Copia um executável para o correr a seguir. Num processo à parte: com `fs::copy`, um processo que outro
/// teste lance a meio herda o ficheiro aberto para escrita, e o Linux recusa corrê-lo (`Text file busy`).
fn copia_executavel(de: &Path, para: &Path) {
    assert!(Command::new("cp").args([de, para]).status().unwrap().success());
}

const ABRE: &str = "import ffi\nfn main() {\n    match ffi.open(\"./native/libt.so\") {\n        Ok(_) => print(\"ABRIU\")\n        Err(e) => print(e)\n    }\n}\n";

fn recusado(t: &str) {
    assert!(t.contains("E0614: ffi") && t.contains("is not allowed") && !t.contains("ABRIU"), "{t}");
}

#[test]
fn strlen_e_crc32_com_autorizacao_no_manifesto() {
    let p = Proj::new("ok", "[ffi]\nallow = [\"c\", \"z\"]");
    let (ok, t) = p.run(
        "import ffi\nfn main() {\n    let c = ffi.open(\"c\")?\n    let strlen = c.fn(\"strlen\", [ffi.str], ffi.u64)?\n    print(strlen(\"ayize\"))\n    print(strlen(\"olá\"))\n    let z = ffi.open(\"z\")?\n    let ver = z.fn(\"zlibVersion\", [], ffi.str)?\n    print(len(ver()) > 0)\n    let crc = z.fn(\"crc32\", [ffi.u64, ffi.str, ffi.u32], ffi.u64)?\n    print(crc(0, \"123456789\", 9))\n}\n",
    );
    // 3421780262 = 0xCBF43926, o valor de verificação do CRC-32.
    assert!(ok && t == "5\n4\ntrue\n3421780262\n", "{t}");
}

#[test]
fn a_flag_autoriza_um_ficheiro_solto_e_so_o_que_nomeia() {
    let p = Proj::new("flag", "");
    p.write("x.az", "import ffi\nfn main() {\n    let f = ffi.open(\"c\")?.fn(\"abs\", [ffi.i32], ffi.i32)?\n    print(f(-3))\n}\n");
    let (ok, t) = p.az(&["run", "--allow-ffi=z,c", "x.az"]);
    assert!(ok && t == "3\n", "{t}");
    let (ok, t) = p.az(&["run", "--allow-ffi=z", "x.az"]);
    assert!(!ok);
    recusado(&t);
    // Sem nomes, ou com `*`, não autoriza tudo: é um erro.
    for f in ["--allow-ffi", "--allow-ffi=", "--allow-ffi=*"] {
        let (ok, t) = p.az(&["run", f, "x.az"]);
        assert!(!ok && t != "3\n", "{f}: {t}");
    }
}

#[test]
fn recusado_sem_autorizacao_e_o_construtor_nao_corre() {
    let p = Proj::new("nega", "").com_lib();
    let (_, t) = p.run(ABRE);
    recusado(&t);
    assert!(t.contains("allow = [\"./native/libt.so\"]"), "{t}");
    assert!(!p.ctor().exists(), "a biblioteca foi carregada antes da verificação");
    // Contraprova: autorizada, o construtor corre (o teste de cima vê mesmo o carregamento).
    let (_, t) = p.az(&["run", "--allow-ffi=./native/libt.so"]);
    assert!(t.contains("ABRIU"), "{t}");
    assert!(p.ctor().exists());
}

#[test]
fn analisar_nao_carrega() {
    let p = Proj::new("check", "[ffi]\nallow = [\"./native/libt.so\"]").com_lib();
    p.write("main.az", ABRE);
    for c in ["check", "fmt"] {
        let (ok, t) = p.az(&[c]);
        assert!(ok, "{c}: {t}");
    }
    assert!(!p.ctor().exists());
}

#[test]
fn um_nome_nao_abre_ficheiros_da_pasta_nem_caminhos() {
    let p = Proj::new("nome", "[ffi]\nallow = [\"t\", \"libt.so\", \"c\"]").com_lib();
    for f in ["libt.so", "libt.dylib", "t"] {
        std::fs::copy(p.dir.join("native/libt.so"), p.dir.join(f)).unwrap();
    }
    for n in ["t", "libt.so"] {
        let (_, t) = p.run(&ABRE.replace("./native/libt.so", n));
        assert!(t.contains("E0615: ffi") && t.contains("not found") && !t.contains("ABRIU"), "{n}: {t}");
    }
    for n in ["./t", "./libt.so", "./native/../libt.so"] {
        let (_, t) = p.run(&ABRE.replace("./native/libt.so", n));
        recusado(&t);
    }
    assert!(!p.ctor().exists());
}

#[test]
fn uma_dependencia_pede_mas_nao_autoriza() {
    let p = Proj::new("dep", "[dependencies]\nk = { path = \"k\" }").com_lib();
    // A dependência até escreve `allow` para si própria: não pode contar.
    p.write("k/Ayize.toml", "[package]\nname = \"k\"\nlib = \"k.az\"\n[ffi]\nneeds = [\"./native/libt.so\"]\nallow = [\"./native/libt.so\"]\n");
    p.write("k/k.az", "import ffi\nfn abre() -> Result<dyn, string> {\n    return ffi.open(\"./native/libt.so\")\n}\n");
    let prog = "import k\nfn main() {\n    match k.abre() {\n        Ok(_) => print(\"ABRIU\")\n        Err(e) => print(e)\n    }\n}\n";
    let (_, t) = p.run(prog);
    recusado(&t);
    assert!(t.contains("requested by package `k`"), "{t}");
    assert!(!p.ctor().exists());
    // `ayize update` mostra o pedido e não mexe no manifesto.
    let antes = std::fs::read_to_string(p.dir.join("Ayize.toml")).unwrap();
    let (ok, t) = p.az(&["update"]);
    assert!(ok && t.contains("package `k` asks to load") && t.contains("allow = [\"./native/libt.so\"]"), "{t}");
    assert_eq!(antes, std::fs::read_to_string(p.dir.join("Ayize.toml")).unwrap());
    // `ayize add` também.
    let q = Proj::new("dep-add", "");
    let (ok, t) = q.az(&["add", "k", "--path", p.dir.join("k").to_str().unwrap()]);
    assert!(ok && t.contains("package `k` asks to load"), "{t}");
    // Autorizado pelo projecto: abre, e o aviso desaparece.
    p.write("Ayize.toml", &format!("{antes}[ffi]\nallow = [\"./native/libt.so\"]\n"));
    let (_, t) = p.run(prog);
    assert!(t.contains("ABRIU"), "{t}");
    let (_, t) = p.az(&["update"]);
    assert!(!t.contains("asks to load"), "{t}");
}

#[test]
fn nada_se_concede_de_dentro() {
    let p = Proj::new("dentro", "").com_lib();
    let (_, t) = p.run(
        "import ffi\nimport os\nimport io\nfn tarefa(c: chan<string>) {\n    match ffi.open(\"./native/libt.so\") {\n        Ok(_) => c <- \"ABRIU\"\n        Err(e) => c <- e\n    }\n}\nfn main() {\n    os.set_env(\"AYIZE_ALLOW_FFI\", \"./native/libt.so\")\n    io.write(\"Ayize.toml\", \"[package]\\nname = \\\"app\\\"\\n[ffi]\\nallow = [\\\"./native/libt.so\\\"]\\n\")\n    let c = chan(1)\n    spawn tarefa(c)\n    print(<- c)\n}\n",
    );
    recusado(&t);
    assert!(!p.ctor().exists());
}

#[test]
fn autorizado_vale_em_spawn_e_parallel() {
    let p = Proj::new("tarefas", "[ffi]\nallow = [\"c\"]");
    let src = "import ffi\nimport parallel\nfn comprimento(s: string) -> dyn {\n    return ffi.open(\"c\")?.fn(\"strlen\", [ffi.str], ffi.i64)?(s)\n}\nfn tarefa(c: chan<dyn>, s: string) {\n    c <- comprimento(s)\n}\nfn main() {\n    let c = chan(1)\n    spawn tarefa(c, \"abc\")\n    print(<- c)\n    print(parallel.map([\"a\", \"bb\", \"ccc\"], comprimento))\n    let direct = ffi.open(\"c\")?.fn(\"strlen\", [ffi.str], ffi.i64)?\n    print(parallel.map([\"a\", \"bb\"], direct))\n}\n";
    let (ok, t) = p.run(src);
    assert!(ok && t == "3\n[1, 2, 3]\n[1, 2]\n", "{t}");
}

#[test]
fn chamadas_uma_a_uma_salvo_concurrent() {
    let p = Proj::new("trinco", "[ffi]\nallow = [\"./native/libt.so\"]").com_lib();
    let prog = |opts: &str| {
        format!("import ffi\nfn chama(c: chan<int>) -> Result<(), string> {{\n    let l = ffi.open(\"./native/libt.so\"{opts})?\n    l.fn(\"lenta\", [], ffi.void)?()\n    c <- 1\n    return Ok()\n}}\nfn main() {{\n    let c = chan(4)\n    for _i in 0..4 {{\n        spawn chama(c)\n    }}\n    for _i in 0..4 {{\n        <- c\n    }}\n    print(ffi.open(\"./native/libt.so\")?.fn(\"pico\", [], ffi.i32)?())\n}}\n")
    };
    let (ok, t) = p.run(&prog(""));
    assert!(ok && t == "1\n", "{t}");
    // Com `concurrent` coincidem, mesmo com um só núcleo: as chamadas correm fora do escalonador.
    let (ok, t) = p.run(&prog(", {\"concurrent\": true}"));
    assert!(ok && t.trim().parse::<i32>().unwrap() > 1, "{t}");
}

#[test]
fn conversoes_e_erros_do_programa() {
    let p = Proj::new("conv", "[ffi]\nallow = [\"./native/libt.so\", \"c\"]").com_lib();
    let (ok, t) = p.run(
        "import ffi\nfn main() {\n    let l = ffi.open(\"./native/libt.so\")?\n    let m = l.fn(\"misto\", [ffi.i32, ffi.f64, ffi.u32, ffi.f32, ffi.i64, ffi.bool], ffi.f64)?\n    print(m(-1, 2.0, 3, 4.0, 5, true))\n    let ola = l.fn(\"ola\", [ffi.str], ffi.str)?\n    let a = ola(\"a\")\n    let b = ola(\"b\")\n    print(a, b)\n    print(ffi.open(\"c\")?.fn(\"getenv\", [ffi.str], ffi.str)?(\"NAO_EXISTE_NADA\"))\n    print(l.fn(\"nada\", [], ffi.void))\n}\n",
    );
    assert!(ok && t.starts_with("1054319.0\nola a ola b\nnil\n") && t.contains("E0615: ffi") && t.contains("no function `nada`"), "{t}");
    for (chamada, codigo) in [
        ("abs(3000000000)", "E0534"),
        ("abs(1.5)", "E0531"),
        ("abs()", "E0581"),
        ("c.fn(\"abs\", [\"int\"], ffi.i32)", "E0534"),
        ("c.fn(\"abs\", ffi.i32, ffi.i32)", "E0510"),
        ("c.fn(\"abs\", dinamico(ffi.i32), ffi.i32)", "E0531"),
        ("c.nada()", "E0542"),
        ("ffi.open(1)", "E0510"),
        ("ffi.open(\"c\", {\"x\": 1})", "E0534"),
    ] {
        let (ok, t) = p.run(&format!(
            "import ffi\nfn dinamico(v: dyn) -> dyn {{ return v }}\nfn main() {{\n    let c = ffi.open(\"c\")?\n    let abs = c.fn(\"abs\", [ffi.i32], ffi.i32)?\n    print(abs(1))\n    print({chamada})\n}}\n"
        ));
        assert!(!ok && t.contains(codigo), "{chamada}: {t}");
    }
}

#[test]
fn o_executavel_leva_a_lista_e_nao_a_alarga() {
    let p = Proj::new("bundle", "[ffi]\nallow = [\"c\", \"./native/libt.so\"]").com_lib();
    p.write("main.az", &ABRE.replace("fn main() {", "fn main() {\n    print(ffi.open(\"c\")?.fn(\"abs\", [ffi.i32], ffi.i32)?(-7))\n    match ffi.open(\"z\") {\n        Ok(_) => print(\"MAL\")\n        Err(e) => print(e)\n    }"));
    let (ok, t) = p.az(&["build"]);
    assert!(ok, "{t}");
    // Noutra pasta, com um `Ayize.toml` que autoriza mais: não conta.
    let q = Proj::new("bundle-destino", "[ffi]\nallow = [\"z\"]");
    copia_executavel(&p.dir.join("build/app"), &q.dir.join("app"));
    std::fs::copy(p.dir.join("native/libt.so"), q.dir.join("native/libt.so")).unwrap();
    let (ok, t) = q.cmd(&q.dir.join("app"), &[]);
    assert!(ok && t.starts_with("7\n") && t.contains("build again") && !t.contains("MAL") && t.ends_with("ABRIU\n"), "{t}");
}

#[test]
fn ayize_test_usa_a_mesma_lista() {
    let p = Proj::new("test", "[ffi]\nallow = [\"c\"]");
    p.write("t_test.az", "import ffi\nfn test_abs() -> Result<(), string> {\n    let f = ffi.open(\"c\")?.fn(\"abs\", [ffi.i32], ffi.i32)?\n    assert(f(-2) == 2)\n    return Ok()\n}\n");
    let (ok, t) = p.az(&["test", "t_test.az"]);
    assert!(ok, "{t}");
}

#[test]
fn um_ffi_mal_escrito_e_erro_e_outro_defeito_nao_impede_correr() {
    let p = Proj::new("mau", "[ffi]\nalow = [\"c\"]");
    p.write("x.az", "fn main() {\n    print(1)\n}\n");
    let (ok, t) = p.az(&["run", "x.az"]);
    assert!(!ok && t.contains("unknown key `alow`"), "{t}");
    p.write("Ayize.toml", "isto nao = = e toml");
    let (ok, t) = p.az(&["run", "x.az"]);
    assert!(ok && t == "1\n", "{t}");
}

const CONTA: &str = "import ffi\nfn lib() -> dyn {\n    return ffi.open(\"./native/libt.so\")?\n}\nfn vivas() -> dyn {\n    return lib().fn(\"contas_vivas\", [], ffi.i32)?()\n}\nfn nova(n: int) -> dyn {\n    let l = lib()\n    return l.handle(l.fn(\"conta_nova\", [ffi.i32], ffi.ptr)?(n), \"conta_fecha\")\n}\nfn soma(c: dyn) -> dyn {\n    return lib().fn(\"conta_soma\", [ffi.ptr], ffi.i32)?(c)\n}\n";

#[test]
fn um_handle_liberta_se_sozinho_e_uma_vez() {
    let p = Proj::new("handle", "[ffi]\nallow = [\"./native/libt.so\"]").com_lib();
    let (ok, t) = p.run(&format!(
        "{CONTA}fn usa() -> Result<(), string> {{\n    let c = nova(5)?\n    let outro = c\n    lib().fn(\"conta_junta\", [ffi.ptr, ffi.i32], ffi.void)?(outro, 2)\n    print(soma(c), vivas())\n    return Ok()\n}}\nfn main() {{\n    usa()\n    print(vivas())\n    let c = nova(1)?\n    c.close()\n    c.close()\n    print(vivas())\n    let xs = [nova(1)?, nova(2)?]\n    print(vivas())\n    xs.clear()\n    print(vivas(), soma(nil))\n    match nova(-1) {{\n        Ok(_) => print(\"MAL\")\n        Err(e) => print(e)\n    }}\n    print(soma(c))\n}}\n"
    ));
    assert!(!ok && t.starts_with("7 1\n0\n0\n2\n0 -1\nE0615: ffi: `handle` got a null pointer"), "{t}");
    assert!(t.contains("E0534") && t.contains("already freed"), "usar depois de fechar: {t}");
    for (mau, codigo) in [
        ("l.handle(nova(1)?, \"conta_fecha\")", "E0534"),
        ("l.handle(3, \"conta_fecha\")", "E0531"),
        ("l.handle(nova(1)?)", "E0581"),
        ("l.fn(\"conta_nova\", [ffi.i32], ffi.ptr)?(1).close()", "E0534"),
        ("soma(3)", "E0531"),
    ] {
        let (ok, t) = p.run(&format!("{CONTA}fn main() {{\n    let l = lib()\n    print(vivas())\n    print({mau}, l)\n}}\n"));
        assert!(!ok && t.contains(codigo), "{mau}: {t}");
    }
}

#[test]
fn sem_fugas_com_leaks_e_em_varias_tarefas() {
    let p = Proj::new("fugas", "[ffi]\nallow = [\"./native/libt.so\"]").com_lib();
    p.write("t_test.az", &format!("{CONTA}fn enche() -> Result<(), string> {{\n    for i in 0..200 {{\n        let c = nova(i)?\n        assert(soma(c) == i)\n    }}\n    return Ok()\n}}\nfn test_sem_fugas() {{\n    enche()\n    assert(vivas() == 0)\n}}\n"));
    let (ok, t) = p.az(&["test", "--leaks", "t_test.az"]);
    assert!(ok, "{t}");
    let prog = format!("{CONTA}fn tarefa(c: chan<int>) -> Result<(), string> {{\n    for i in 0..100 {{\n        let h = nova(i)?\n        assert(soma(h) == i)\n    }}\n    c <- 1\n    return Ok()\n}}\nfn main() {{\n    let c = chan(8)\n    for _i in 0..8 {{\n        spawn tarefa(c)\n    }}\n    for _i in 0..8 {{\n        <- c\n    }}\n    print(\"fim\", vivas())\n}}\n");
    p.write("main.az", &prog);
    for sched in ["threads", "green"] {
        for procs in ["1", "4"] {
            let o = Command::new(env!("CARGO_BIN_EXE_ayize"))
                .arg("run")
                .current_dir(&p.dir)
                .env("AYIZE_SCHED", sched)
                .env("AYIZE_PROCS", procs)
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&o.stdout), "fim 0\n", "{sched} {procs}: {o:?}");
        }
    }
}

#[test]
fn um_buffer_recebe_parametros_de_saida_e_estruturas() {
    let p = Proj::new("buffer", "[ffi]\nallow = [\"./native/libt.so\"]").com_lib();
    let (ok, t) = p.run(&format!(
        "{CONTA}fn main() {{\n    let l = lib()\n    let out = ffi.buffer(8)\n    print(out.get(ffi.ptr, 0))\n    print(l.fn(\"conta_cria\", [ffi.ptr], ffi.i32)?(out))\n    let c = l.handle(out.get(ffi.ptr, 0), \"conta_fecha\")?\n    let copia = ffi.buffer(16)\n    l.fn(\"conta_le\", [ffi.ptr, ffi.ptr], ffi.void)?(c, copia)\n    print(copia.get(ffi.i32, 0), copia.get(ffi.f64, 8), copia.len())\n    copia.set(ffi.i32, 0, 9)\n    print(soma(copia))\n    c.close()\n    print(vivas())\n}}\n"
    ));
    assert!(ok && t == "nil\n0\n100 0.5 16\n9\n0\n", "{t}");
    for (mau, codigo) in [
        ("b.get(ffi.i64, 1)", "E0534"),
        ("b.get(ffi.i32, -1)", "E0534"),
        ("b.set(ffi.i32, 0, 1.5)", "E0531"),
        ("b.get(ffi.str, 0)", "E0531"),
        ("b.bytes(9)", "E0534"),
        ("b.get(0)", "E0581"),
        ("b.nada()", "E0542"),
        ("ffi.buffer(-1)", "E0534"),
        ("ffi.buffer(9000000000000000000)", "E0534"),
        ("ffi.buffer(\"a\")", "E0510"),
    ] {
        let (ok, t) = p.run(&format!("import ffi\nfn main() {{\n    let b = ffi.buffer(8)\n    print(b.len())\n    print({mau})\n}}\n"));
        assert!(!ok && t.contains(codigo), "{mau}: {t}");
    }
}

#[test]
fn comprimir_e_descomprimir_com_a_zlib() {
    let p = Proj::new("zlib", "[ffi]\nallow = [\"z\", \"c\"]");
    let (ok, t) = p.run(ZLIB);
    assert!(ok && t == ZLIB_SAIDA, "{t}");
}

/// O `compress` da zlib (`dest`, `destLen` de entrada e saída, `source`, `sourceLen`), e ler texto que o
/// C reservou.
const ZLIB_SAIDA: &str = "0\n0\ntrue\ntrue\n3421780262\nayize\n";
const ZLIB: &str = r#"
import ffi
fn main() {
    let z = ffi.open("z")?
    let compress = z.fn("compress", [ffi.bytes, ffi.bytes, ffi.bytes, ffi.u64], ffi.i32)?
    let uncompress = z.fn("uncompress", [ffi.bytes, ffi.bytes, ffi.bytes, ffi.u64], ffi.i32)?
    let texto = "ayize ayize ayize ayize ayize ayize".to_bytes()
    let dest = ffi.buffer(100)
    let n = ffi.buffer(8)
    n.set(ffi.u64, 0, dest.len())
    print(compress(dest, n, texto, len(texto)))
    let zip = dest.bytes(n.get(ffi.u64, 0))
    let volta = ffi.buffer(len(texto))
    n.set(ffi.u64, 0, volta.len())
    print(uncompress(volta, n, zip, len(zip)))
    print(len(zip) < len(texto))
    print(volta.bytes() == texto)
    print(z.fn("crc32", [ffi.u64, ffi.bytes, ffi.u32], ffi.u64)?(0, b"123456789", 9))

    let c = ffi.open("c")?
    let p = c.handle(c.fn("strdup", [ffi.str], ffi.ptr)?("ayize"), "free")?
    let b = ffi.buffer(c.fn("strlen", [ffi.ptr], ffi.i64)?(p))
    c.fn("memcpy", [ffi.bytes, ffi.ptr, ffi.u64], ffi.ptr)?(b, p, b.len())
    print(b.bytes().to_str()?)
}
"#;

#[test]
fn ponteiros_e_buffers_nao_mudam_de_tarefa() {
    let p = Proj::new("canal", "");
    let (ok, t) = p.run("import ffi\nfn main() {\n    let c = chan(1)\n    c <- ffi.buffer(4)\n    print(<- c)\n}\n");
    assert!(!ok && t.contains("E0571"), "{t}");
}

/// AEP-0066: dentro de um struct, um ponteiro muda de tarefa com ele. O destrutor corre uma só vez, e na
/// tarefa que o recebeu; a que o enviou já não o pode usar, por nenhuma referência.
#[test]
fn um_ponteiro_num_struct_muda_de_dono() {
    let p = Proj::new("muda", "[ffi]\nallow = [\"c\"]");
    let (ok, t) = p.run(
        "import ffi\nimport task\nstruct Texto { lib: FfiLib, p: FfiPtr }\n\
         impl Texto { fn len(self) -> int { return self.lib.fn(\"strlen\", [ffi.ptr], ffi.i64)?(self.p) } }\n\
         fn usa(t: Texto, fim: chan<int>) {\n    fim <- t.len()\n    t.p.close()\n    t.p.close()\n    fim <- 0\n}\n\
         fn tenta(f: fn() -> dyn) { print(task.guard(f)) }\n\
         fn main() {\n    let c = ffi.open(\"c\")?\n    let strlen = c.fn(\"strlen\", [ffi.ptr], ffi.i64)?\n    \
         let p = c.handle(c.fn(\"strdup\", [ffi.str], ffi.ptr)?(\"ayize\"), \"free\")?\n    \
         let t = Texto { lib: c, p: p }\n    let fim = chan(0)\n    spawn usa(t, fim)\n    print(\"len\", <- fim, <- fim)\n    \
         tenta(fn() => strlen(p))\n    tenta(fn() => p.close())\n    tenta(fn() => t.len())\n    \
         let solto = chan(1)\n    tenta(fn() { solto <- p })\n}\n",
    );
    assert!(ok && t.contains("len 5 0"), "{t}");
    assert_eq!(t.matches("E0571").count(), 4, "{t}");
}

/// AEP-0037 F3: os mesmos programas no interpretador, com `--jit` e num executável nativo.
#[cfg(feature = "jit")]
mod nativo {
    use super::*;

    const LISTA: &str = "[ffi]\nallow = [\"./native/libt.so\", \"c\", \"z\"]";

    impl Proj {
        fn compila(&self) -> PathBuf {
            let (ok, t) = self.az(&["build", "--native", "-o", "app"]);
            assert!(ok, "{t}");
            self.dir.join("app")
        }

        /// Corre `src` dos três modos e exige o mesmo stdout e o mesmo sucesso. Devolve o que o
        /// executável escreveu no stdout e no stderr. O JIT tem de compilar, e não cair no interpretador.
        fn tres(&self, src: &str) -> (String, String) {
            self.write("main.az", src);
            let corre = |exe: &Path, args: &[&str]| {
                let o = Command::new(exe).args(args).current_dir(&self.dir).env("AYIZE_HOME", self.dir.join("home")).output().unwrap();
                let txt = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
                (o.status.code(), txt(&o.stdout), txt(&o.stderr))
            };
            let az = Path::new(env!("CARGO_BIN_EXE_ayize"));
            let run = corre(az, &["run"]);
            let jit = corre(az, &["run", "--jit"]);
            assert!(!jit.2.contains("a interpretar"), "o JIT não compilou: {}", jit.2);
            assert_eq!((run.0, &run.1), (jit.0, &jit.1), "run ≠ jit\n{}\n{}", run.2, jit.2);
            let app = corre(&self.compila(), &[]);
            assert_eq!((run.0, &run.1), (app.0, &app.1), "run ≠ nativo\n{}\n{}", run.2, app.2);
            (app.1, app.2)
        }
    }

    #[test]
    fn os_mesmos_programas_dao_o_mesmo() {
        let p = Proj::new("nat", LISTA).com_lib();
        assert_eq!(p.tres(ZLIB).0, ZLIB_SAIDA);
        // Seis argumentos de tipos misturados, zero argumentos, texto, nulos, e uma função que não existe.
        let (t, _) = p.tres(
            "import ffi\nfn main() {\n    let l = ffi.open(\"./native/libt.so\")?\n    let m = l.fn(\"misto\", [ffi.i32, ffi.f64, ffi.u32, ffi.f32, ffi.i64, ffi.bool], ffi.f64)?\n    print(m(-1, 2.0, 3, 4.0, 5, true))\n    print(l.fn(\"pico\", [], ffi.i32)?())\n    let ola = l.fn(\"ola\", [ffi.str], ffi.str)?\n    let a = ola(\"a\")\n    let b = ola(\"b\")\n    print(\"${a} ${b}\")\n    print(ffi.open(\"c\")?.fn(\"getenv\", [ffi.str], ffi.str)?(\"NAO_EXISTE_NADA\"))\n    print(l.fn(\"nada\", [], ffi.void))\n    print(m)\n}\n",
        );
        assert!(t.starts_with("1054319.0\n0\nola a ola b\nnil\nErr(E0615: ffi") && t.ends_with("<fn>\n"), "{t}");
        // Uma função C é uma função: vai para um `map` e para dentro de uma closure.
        let (t, _) = p.tres(
            "import ffi\nfn main() {\n    let abs = ffi.open(\"c\")?.fn(\"abs\", [ffi.i32], ffi.i32)?\n    print([-1, 2, -3].map(abs))\n    let g = fn(x) => abs(x) + 1\n    print([-1, 2, -3].map(g))\n}\n",
        );
        assert_eq!(t, "[1, 2, 3]\n[2, 3, 4]\n");
    }

    #[test]
    fn handles_e_buffers() {
        let p = Proj::new("nat-mem", LISTA).com_lib();
        let (t, e) = p.tres(&format!(
            "{CONTA}fn usa() -> Result<(), string> {{\n    let c = nova(5)?\n    let outro = c\n    lib().fn(\"conta_junta\", [ffi.ptr, ffi.i32], ffi.void)?(outro, 2)\n    print(soma(c))\n    print(vivas())\n    return Ok()\n}}\nfn main() {{\n    usa()\n    print(vivas())\n    let c = nova(1)?\n    c.close()\n    c.close()\n    print(vivas())\n    match nova(-1) {{\n        Ok(_) => print(\"MAL\")\n        Err(e) => print(e)\n    }}\n    print(soma(nil))\n    print(soma(c))\n}}\n"
        ));
        assert!(t.starts_with("7\n1\n0\n0\nE0615: ffi: `handle` got a null pointer") && t.ends_with("-1\n"), "{t}");
        assert!(e.contains("E0534"), "usar depois de fechar: {e}");
        let (t, _) = p.tres(&format!(
            "{CONTA}fn main() {{\n    let l = lib()\n    let out = ffi.buffer(8)\n    print(out.get(ffi.ptr, 0))\n    print(l.fn(\"conta_cria\", [ffi.ptr], ffi.i32)?(out))\n    let c = l.handle(out.get(ffi.ptr, 0), \"conta_fecha\")?\n    let copia = ffi.buffer(16)\n    l.fn(\"conta_le\", [ffi.ptr, ffi.ptr], ffi.void)?(c, copia)\n    print(copia.get(ffi.i32, 0))\n    print(copia.get(ffi.f64, 8))\n    copia.set(ffi.i32, 0, 9)\n    print(soma(copia))\n    c.close()\n    print(vivas())\n}}\n"
        ));
        assert_eq!(t, "nil\n0\n100\n0.5\n9\n0\n");
        // Num ciclo longo: nem ficam contas por fechar, nem cada chamada gasta mais pilha.
        let (t, _) = p.tres(&format!(
            "{CONTA}fn uma(i: int) -> Result<int, string> {{\n    let c = nova(i)?\n    return Ok(soma(c))\n}}\nfn main() {{\n    let mut i = 0\n    while i < 3000 {{\n        let _s = uma(i)?\n        i = i + 1\n    }}\n    print(vivas())\n    let abs = ffi.open(\"c\")?.fn(\"abs\", [ffi.i32], ffi.i32)?\n    let b = ffi.buffer(8)\n    i = 0\n    while i < 200000 {{\n        b.set(ffi.i64, 0, abs(-i))\n        i = i + 1\n    }}\n    print(b.get(ffi.i64, 0))\n}}\n"
        ));
        assert_eq!(t, "0\n199999\n");
    }

    #[test]
    fn os_mesmos_erros() {
        let p = Proj::new("nat-err", LISTA);
        for (chamada, codigo) in [
            ("abs(3000000000)", "E0534"),
            ("abs(1.5)", "E0531"),
            ("abs()", "E0581"),
            ("abs(1, 2)", "E0581"),
            ("_solto.nada()", "E0542"),
            ("ffi.open(\"c\", {\"x\": 1})", "E0534"),
            ("ffi.buffer(8).get(ffi.i64, 1)", "E0534"),
        ] {
            let (t, e) = p.tres(&format!(
                "import ffi\nfn main() {{\n    let c = ffi.open(\"c\")?\n    let _solto: dyn = c\n    let abs = c.fn(\"abs\", [ffi.i32], ffi.i32)?\n    print(abs(-1))\n    print({chamada})\n}}\n"
            ));
            assert!(t == "1\n" && e.contains(codigo), "{chamada}: {t}{e}");
        }
    }

    #[test]
    fn o_executavel_nativo_leva_a_lista_e_nao_a_alarga() {
        let prog = ABRE.replace("fn main() {", "fn main() {\n    match ffi.open(\"z\") {\n        Ok(_) => print(\"MAL\")\n        Err(e) => print(e)\n    }");
        let p = Proj::new("nat-lista", "[ffi]\nallow = [\"./native/libt.so\"]").com_lib();
        p.write("main.az", &prog);
        let app = p.compila();
        assert!(!p.ctor().exists(), "compilar carregou a biblioteca");
        // Noutra pasta, com um `Ayize.toml` que autoriza mais: não conta.
        let q = Proj::new("nat-lista-destino", "[ffi]\nallow = [\"z\"]");
        copia_executavel(&app, &q.dir.join("app"));
        std::fs::copy(p.dir.join("native/libt.so"), q.dir.join("native/libt.so")).unwrap();
        let (ok, t) = q.cmd(&q.dir.join("app"), &[]);
        assert!(ok && t.contains("E0614") && t.contains("build again") && !t.contains("MAL") && t.ends_with("ABRIU\n"), "{t}");
        // Compilado sem lista: recusa, e o construtor da biblioteca não corre.
        let s = Proj::new("nat-sem", "").com_lib();
        s.write("main.az", ABRE);
        let (_, t) = s.cmd(&s.compila(), &[]);
        recusado(&t);
        assert!(!s.ctor().exists());
        // Um `[ffi]` mal escrito não dá um executável sem lista: dá um erro.
        s.write("Ayize.toml", "[package]\nname = \"app\"\nentry = \"main.az\"\n[ffi]\nalow = [\"c\"]\n");
        let (ok, t) = s.az(&["build", "--native"]);
        assert!(!ok && t.contains("unknown key `alow`"), "{t}");
    }
}
