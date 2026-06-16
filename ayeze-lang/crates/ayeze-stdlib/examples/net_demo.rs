//! Demonstra `net`: um eco TCP cliente↔servidor no mesmo processo (saída real).
//! Corre com: cargo run -p ayeze-stdlib --example net_demo

use ayeze_stdlib::net;

fn main() {
    // servidor numa porta efémera; ecoa o que receber.
    let l = net::listen("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    println!("servidor TCP à escuta em {addr}");

    let server = std::thread::spawn(move || {
        let (mut conn, peer) = l.accept().unwrap();
        let msg = net::recv(&mut conn, 64).unwrap();
        println!("servidor recebeu de {peer}: {:?}", String::from_utf8_lossy(&msg));
        net::send(&mut conn, &msg).unwrap();
    });

    let mut c = net::dial(&addr).unwrap();
    net::send(&mut c, b"ola ayeze").unwrap();
    let eco = net::recv(&mut c, 64).unwrap();
    println!("cliente recebeu de volta: {:?}", String::from_utf8_lossy(&eco));
    server.join().unwrap();
}
