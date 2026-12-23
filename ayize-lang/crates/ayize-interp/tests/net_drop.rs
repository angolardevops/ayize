//! AEP-0032 F3: um socket fecha no `Drop` do último valor que o referencia. Um servidor que abre
//! e larga ligações sem `close()` fica com os descritores estáveis (B5 da auditoria: antes, 300
//! `net.listen` sem `close` esgotavam um `ulimit -n 256`).
//!
//! Um só processo de teste partilha a tabela de descritores, por isso cada medição corre num
//! `#[test]` próprio que conta os fds antes e depois do programa, e o registo de sockets.

fn open_fds() -> usize {
    std::fs::read_dir("/dev/fd").map(|d| d.count()).unwrap_or(0)
}

/// `n` ligações no loopback, cada uma aceite, com um byte de ida e volta, e largadas no fim da
/// iteração sem `close()`. Uma em cada dez passa por uma tarefa `spawn` (o socket atravessa a
/// tarefa como um clone do dono e só fecha quando a tarefa também o larga).
fn program(n: usize) -> String {
    format!(
        r#"
import net

fn eco(conn) {{
    let b = conn.recv(1)?
    conn.send(b)?
}}

fn main() {{
    let l = net.listen("127.0.0.1:0")?
    let addr = l.local_addr()?
    let mut i = 0
    while i < {n} {{
        let c = net.dial(addr)?
        let (s, _par) = l.accept()?
        c.send([7])?
        if i % 10 == 0 {{
            spawn eco(s)
        }} else {{
            let got = s.recv(1)?
            s.send(got)?
        }}
        let back = c.recv(1)?
        i = i + len(back)
    }}
    return i
}}
"#
    )
}

/// Espera (até 2 s) que o registo desça até `max` sockets: uma tarefa `spawn` pode acabar, e
/// largar o seu, um instante depois da `main`.
fn settle(max: usize) {
    let mut tries = 0;
    while ayize_stdlib::net::open_count() > max && tries < 200 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        tries += 1;
    }
}

fn check(n: usize) {
    // Aquecimento: os registos e as threads do escalonador nascem na primeira corrida.
    ayize_interp::try_run(&program(10)).expect("o programa corre");
    // O aquecimento também faz `spawn`: sem esperar, o socket da tarefa ainda contava no valor
    // de partida, e o teste falhava com 1 → 0.
    settle(0);
    let (fds0, socks0) = (open_fds(), ayize_stdlib::net::open_count());
    let r = ayize_interp::try_run(&program(n)).expect("o programa corre");
    assert!(matches!(r, ayize_interp::value::Value::Int(k) if k as usize == n), "devolveu {r:?}");
    settle(socks0);
    let (fds1, socks1) = (open_fds(), ayize_stdlib::net::open_count());
    eprintln!("{n} ligações: fds {fds0} → {fds1}, sockets no registo {socks0} → {socks1}");
    assert_eq!((socks0, socks1), (0, 0), "sockets que ficaram abertos no registo");
    assert!(fds1 <= fds0 + 2, "os descritores cresceram: {fds0} → {fds1}");
}

#[test]
fn dropped_sockets_close() {
    check(1000);
}

/// A aceitação do AEP-0032 F3: 10 000 ligações. À parte (`--ignored`) porque cada ligação deixa
/// uma porta efémera em TIME_WAIT durante ~30 s; correr isto duas vezes seguidas pode esgotá-las.
#[test]
#[ignore]
fn ten_thousand_connections_keep_fds_stable() {
    check(10_000);
}
