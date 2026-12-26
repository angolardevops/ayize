//! Pedidos HTTP que o `http.serve` recebe (`http_server::RequestParser`).
//!
//! O 1.º byte escolhe os limites, o 2.º o tamanho de cada leitura, e o resto é o que o cliente
//! manda. Propriedades: o resultado não depende de onde a rede corta os bytes; um pedido aceite
//! não traz CR, LF nem NUL num cabeçalho; e, escrito de novo, lê-se igual.
#![no_main]
use ayize_stdlib::http_server::{Reject, RequestParser, ServerLimits, ServerRequest};
use libfuzzer_sys::fuzz_target;
use std::time::Instant;

/// Chega para apanhar o que depende do pedido anterior, e trava o custo de milhares seguidos.
const MAX_REQUESTS: usize = 32;

fn read(raw: &[u8], step: usize, limits: ServerLimits) -> (Vec<ServerRequest>, Option<Reject>) {
    let now = Instant::now(); // o mesmo em toda a leitura: o prazo não entra no jogo
    let mut parser = RequestParser::new(limits);
    let mut out = Vec::new();
    for part in raw.chunks(step) {
        parser.feed(part, now);
        loop {
            match parser.next(now) {
                Ok(Some(r)) => out.push(r),
                Ok(None) => break,
                Err(e) => return (out, Some(e)),
            }
            if out.len() == MAX_REQUESTS {
                return (out, None);
            }
        }
        let _ = parser.take_continue();
    }
    (out, None)
}

fn encode(r: &ServerRequest) -> Vec<u8> {
    let query = if r.query.is_empty() { String::new() } else { format!("?{}", r.query) };
    let mut out = format!("{} {}{query} {}\r\n", r.method, r.path, r.version).into_bytes();
    for (k, v) in &r.headers {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&r.body);
    out
}

fuzz_target!(|data: &[u8]| {
    let [mode, step, raw @ ..] = data else { return };
    let limits = if mode & 1 == 0 {
        ServerLimits::default()
    } else {
        ServerLimits { max_head_bytes: 64, max_body_bytes: 16, ..ServerLimits::default() }
    };
    let whole = read(raw, raw.len().max(1), limits);
    // no máximo ~64 leituras: cada uma volta a procurar o fim do cabeçalho
    let parts = read(raw, (*step as usize).max(raw.len() / 64 + 1), limits);
    assert_eq!(whole, parts, "o resultado depende de como os bytes chegam");

    for r in &whole.0 {
        assert!(r.body.len() <= limits.max_body_bytes);
        assert!(
            r.headers.iter().all(|(_, v)| !v.contains(['\r', '\n', '\0'])),
            "cabeçalho com CR, LF ou NUL aceite: {:?}",
            r.headers
        );
        let _ = (r.keep_alive(), r.query_pairs());
        let wide = ServerLimits { max_head_bytes: usize::MAX, ..ServerLimits::default() };
        let raw = encode(r);
        let (again, rejected) = read(&raw, raw.len(), wide);
        assert_eq!((again.as_slice(), rejected), (std::slice::from_ref(r), None), "o pedido não se relê igual");
    }
});
