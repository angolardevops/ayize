//! Demonstra `net`: um eco TCP cliente↔servidor no mesmo processo (saída real).
//! Os sockets são handles (ids) num registo global. Corre com:
//!   cargo run -p ayize-stdlib --example net_demo

use ayize_stdlib::net;

fn main() {
    // servidor numa porta efémera; ecoa o que receber.
    let l = net::listen("127.0.0.1:0").unwrap();
    let addr = net::listener_local_addr(l).unwrap();
    println!("servidor TCP à escuta em {addr}");

    let server = std::thread::spawn(move || {
        let (conn, peer) = net::accept(l).unwrap();
        let msg = net::recv(conn, 64).unwrap();
        println!("servidor recebeu de {peer}: {:?}", String::from_utf8_lossy(&msg));
        net::send(conn, &msg).unwrap();
    });

    let c = net::dial(&addr).unwrap();
    net::set_nodelay(c, true).unwrap();
    net::send(c, b"ola ayize").unwrap();
    let eco = net::recv(c, 64).unwrap();
    println!("cliente recebeu de volta: {:?}", String::from_utf8_lossy(&eco));
    server.join().unwrap();
}
