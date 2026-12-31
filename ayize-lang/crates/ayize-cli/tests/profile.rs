//! `ayize run --profile` (AEP-0033 F1), de ponta a ponta: quem gastou o tempo fica com as amostras, as
//! esperas não contam, e o ficheiro sai mesmo que o programa acabe mal.
//!
//! Os programas repetem trabalho até passar um tempo fixo, e as asserções são sobre proporções: não
//! dependem da velocidade nem da carga da máquina.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Output};

const BUSY: &str = r#"
import time
fn busy(ms: int) -> int {
    let t = time.unix_millis()
    let mut n = 0
    while time.unix_millis() - t < ms { n = n + 1 }
    return n
}
"#;

struct Run {
    out: Output,
    /// Pilha → amostras. Vazio se não houver ficheiro.
    stacks: HashMap<String, u64>,
}

fn dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ayize-profile-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn profile(tag: &str, body: &str) -> Run {
    let d = dir(tag);
    let (src, folded) = (d.join("p.az"), d.join("out.folded"));
    std::fs::write(&src, format!("{BUSY}{body}")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .arg("run")
        .arg(format!("--profile={}", folded.display()))
        .arg("--profile-hz=1000")
        .arg(&src)
        .output()
        .unwrap();
    let text = std::fs::read_to_string(&folded).unwrap_or_default();
    let stacks = text
        .lines()
        .map(|l| {
            let (stack, n) = l.rsplit_once(' ').expect("`pilha N`");
            (stack.to_string(), n.parse().expect("um inteiro"))
        })
        .collect();
    let _ = std::fs::remove_dir_all(&d);
    Run { out, stacks }
}

impl Run {
    fn total(&self) -> u64 {
        self.stacks.values().sum()
    }
    /// As amostras das pilhas que têm `name` como uma das funções.
    fn with(&self, name: &str) -> u64 {
        self.stacks.iter().filter(|(s, _)| s.split(';').any(|f| f == name)).map(|(_, n)| n).sum()
    }
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.out.stderr).into_owned()
    }
}

#[test]
fn a_funcao_quente_fica_com_as_amostras() {
    let r = profile(
        "hot",
        "fn hot() -> int { let r = busy(450)  return r }\nfn cold() -> int { let r = busy(50)  return r }\nfn main() { print(hot() > 0)  print(cold() > 0) }\n",
    );
    assert!(r.out.status.success(), "{}", r.stderr());
    assert_eq!(String::from_utf8_lossy(&r.out.stdout), "true\ntrue\n", "o perfil não muda o stdout");
    assert!(r.stderr().contains("samples at 1000 Hz"), "{}", r.stderr());
    assert!(r.stacks.contains_key("main;hot;busy"), "{:?}", r.stacks);
    assert!(r.with("hot") * 100 > r.total() * 80, "{:?}", r.stacks);
    assert!(r.with("cold") > 0, "{:?}", r.stacks);
}

/// `acc + [i]` só copia quando alguém mais vê a lista (AEP-0057). A linha que copia aparece com os bytes.
#[test]
fn as_copias_contam_por_linha() {
    let r = profile(
        "copies",
        "fn unica() -> int {\n let mut acc: [int] = []\n for i in 0..100 { acc = acc + [i] }\n return acc.len()\n}\n\
         fn partilhada() -> int {\n let mut acc: [int] = []\n let mut antes: [int] = []\n for i in 0..100 {\n antes = acc\n acc = acc + [i]\n }\n return acc.len() + antes.len()\n}\n\
         fn main() { print(unica() + partilhada()) }\n",
    );
    assert!(r.out.status.success(), "{}", r.stderr());
    // 0 + 1 + … + 99 elementos de 32 bytes.
    assert!(r.stderr().contains("copied: 158400 bytes in partilhada, line 19\n"), "{}", r.stderr());
    assert!(!r.stderr().contains("in unica"), "{}", r.stderr());
}

#[test]
fn as_esperas_nao_contam() {
    let r = profile(
        "wait",
        "fn slow(c: chan<int>) { time.sleep(0.4)  c <- 1 }\nfn main() { time.sleep(0.4)  let c = chan(0)  spawn slow(c)  print(<-c)  print(busy(100) > 0) }\n",
    );
    assert!(r.out.status.success(), "{}", r.stderr());
    // 0,8 s parados e 0,1 s a trabalhar.
    assert!(r.with("busy") * 2 > r.total(), "{:?}", r.stacks);
}

#[test]
fn tarefas_e_workers_tem_a_sua_raiz() {
    let r = profile(
        "tasks",
        "import parallel\nfn worker(c: chan<dyn>) { c <- busy(100) }\nfn main() {\n let c = chan(0)\n spawn worker(c)\n spawn worker(c)\n print(<-c > 0)\n print(<-c > 0)\n print(parallel.map([100, 100], busy).len())\n}\n",
    );
    assert!(r.out.status.success(), "{}", r.stderr());
    // as duas tarefas somam-se na mesma pilha, e a `main` não fica com o tempo delas.
    assert!(r.stacks.contains_key("worker;busy"), "{:?}", r.stacks);
    assert!(r.stacks.contains_key("busy"), "os workers do parallel.map: {:?}", r.stacks);
    assert!(r.with("main") * 2 < r.total(), "{:?}", r.stacks);
}

#[test]
fn o_ficheiro_sai_num_erro_e_num_os_exit() {
    let r = profile("err", "fn main() { let n = busy(100)  print(n / 0) }\n");
    assert!(!r.out.status.success() && r.stderr().contains("E0501"), "{}", r.stderr());
    assert!(r.with("busy") > 0, "{:?}", r.stacks);

    let r = profile("exit", "import os\nfn main() { let _n = busy(100)  os.exit(3) }\n");
    assert_eq!(r.out.status.code(), Some(3), "{}", r.stderr());
    assert!(r.with("busy") > 0, "{:?}", r.stacks);
}

/// `--profile-format=pprof` (F4). O conteúdo é testado byte a byte em `ayize-interp/src/pprof.rs`; aqui,
/// que a flag chega ao ficheiro, com o nome por omissão do formato.
#[test]
fn formato_pprof() {
    let d = dir("pprof");
    std::fs::write(d.join("p.az"), format!("{BUSY}fn main() {{ print(busy(100) > 0) }}\n")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .current_dir(&d)
        .args(["run", "--profile", "--profile-format=pprof", "p.az"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("perfil.pb"), "{out:?}");
    assert!(!d.join("perfil.folded").exists());
    let pb = std::fs::read(d.join("perfil.pb")).unwrap();
    // os nomes na `string_table` (campo 6).
    for name in [&b"\x32\x04main"[..], b"\x32\x04busy", b"\x32\x0bnanoseconds"] {
        assert!(pb.windows(name.len()).any(|w| w == name), "{name:?}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn argumentos_invalidos_falham_antes_de_correr() {
    let d = dir("args");
    let src = d.join("p.az");
    std::fs::write(&src, "fn main() { print(\"correu\") }\n").unwrap();
    let bad_path = format!("--profile={}", d.join("nao/existe.folded").display());
    for args in [vec![bad_path.as_str()], vec!["--profile-hz=50"], vec!["--profile", "--profile-hz=0"], vec!["--profile", "--jit"], vec!["--profile", "--profile-format=xml"], vec!["--profile-format=pprof"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
            .current_dir(&d)
            .arg("run")
            .args(&args)
            .arg(&src)
            .output()
            .unwrap();
        assert!(!out.status.success() && out.stdout.is_empty(), "{args:?}: {out:?}");
    }
    // sem nome, o ficheiro é `perfil.folded` na pasta actual, e `p.az` continua a ser o programa.
    let out = Command::new(env!("CARGO_BIN_EXE_ayize"))
        .current_dir(&d)
        .args(["run", "--profile", "p.az"])
        .output()
        .unwrap();
    assert!(out.status.success() && d.join("perfil.folded").exists(), "{out:?}");
    let _ = std::fs::remove_dir_all(&d);
}
