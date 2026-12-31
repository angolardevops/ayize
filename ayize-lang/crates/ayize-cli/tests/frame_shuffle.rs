//! O shuffle de `Frame` (AEP-0036) com um PROCESSO por rank, como em produção.

use std::process::{Command, Output, Stdio};

/// Corre `src` em `world` processos ao mesmo tempo. `RANK`, `WORLD` e `ADDR` no texto são trocados
/// pelos valores de cada um.
fn run_ranks(name: &str, world: usize, src: &str) -> Vec<Output> {
    let dir = std::env::temp_dir().join(format!("ayize_shuffle_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let children: Vec<_> = (0..world)
        .map(|rank| {
            let file = dir.join(format!("r{rank}.az"));
            let text = src
                .replace("RANK", &rank.to_string())
                .replace("WORLD", &world.to_string())
                .replace("ADDR", &format!("\"127.0.0.1:{port}\""));
            std::fs::write(&file, text).unwrap();
            Command::new(env!("CARGO_BIN_EXE_ayize"))
                .arg("run")
                .arg(&file)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let out = children.into_iter().map(|c| c.wait_with_output().unwrap()).collect();
    let _ = std::fs::remove_dir_all(&dir);
    out
}

fn stdout(o: &Output) -> String {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

const VENDAS: &str = r#"
import data
import dist

fn main() {
    let t = dist.tcp(RANK, WORLD, ADDR)
    let ids = [i for i in 0..60]
    let vendas = data.from_cols({
        "id": ids,
        "user": ids.map(fn(i) => "u${(i * i) % 13}"),
        "valor": ids.map(fn(i) => 0.1 * float(i)),
    }).shard(RANK, WORLD)
    let somas = vendas.shuffle(by: ["user"], transport: t).group_by(["user"], {"valor": "sum"})
    let tudo = somas.gather(root: 0, transport: t)
    if tudo != nil { print(tudo.sort("user").to_csv()) }
}
"#;

#[test]
fn group_by_depois_do_shuffle_e_igual_com_1_2_e_4_processos() {
    let local = stdout(&run_ranks("g1", 1, VENDAS)[0]);
    assert!(local.lines().count() > 5, "{local}");
    for world in [2, 4] {
        let out = run_ranks(&format!("g{world}"), world, VENDAS);
        assert_eq!(stdout(&out[0]), local, "world {world}");
        for o in &out[1..] {
            assert_eq!(stdout(o), "", "só o rank 0 recebe");
        }
    }
}

#[test]
fn um_processo_que_morre_a_meio_da_erro_nos_outros() {
    let start = std::time::Instant::now();
    let out = run_ranks(
        "morto",
        3,
        r#"
import data
import dist
import os

fn main() {
    let t = dist.tcp(RANK, WORLD, ADDR)
    let f = data.from_cols({"k": [1, 2, 3]})
    f.shuffle("k", t)
    if RANK == 1 { os.exit(9) }
    f.shuffle("k", t)
}
"#,
    );
    assert_eq!(out[1].status.code(), Some(9));
    for rank in [0, 2] {
        let err = String::from_utf8_lossy(&out[rank].stderr);
        assert!(!out[rank].status.success() && err.contains("E0537"), "rank {rank}: {err}");
    }
    assert!(start.elapsed() < std::time::Duration::from_secs(40), "esperou pelo timeout");
}

#[test]
fn argumentos_errados_dao_erros_claros() {
    for (call, want) in [
        ("f.shuffle(transport: t)", "is missing the argument `by`"),
        ("f.shuffle(\"k\", [t])", "expects TcpTransport or MpiTransport"),
        ("f.shuffle(bi: \"k\", transport: t)", "has no parameter `bi`"),
        ("f.shuffle(\"nada\", t)", "nada"),
        ("f.gather(1, t)", "root 1 out of range"),
    ] {
        let src = format!(
            "import data\nimport dist\nfn main() {{\n    let t = dist.tcp(RANK, WORLD, ADDR)\n    \
             let f = data.from_cols({{\"k\": [1]}})\n    {call}\n}}\n"
        );
        let out = &run_ranks("args", 1, &src)[0];
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains(want), "{call}: {err}");
    }
}
