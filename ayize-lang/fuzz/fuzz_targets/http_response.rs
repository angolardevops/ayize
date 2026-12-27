//! Respostas HTTP que o cliente (`http.get`, `http.stream`, …) recebe de um servidor.
//!
//! O 1.º byte diz se o pedido foi `HEAD`, o 2.º o tamanho de cada leitura, e o resto é o que o
//! servidor manda. Propriedades: a resposta e os eventos SSE não dependem de onde a rede corta os
//! bytes; ler aos poucos e ler de uma vez dão o mesmo; e o que o nosso servidor escreve, o nosso
//! cliente lê igual.
#![no_main]
use ayize_stdlib::{http, http_server};
use libfuzzer_sys::fuzz_target;

/// Entrega `raw` em leituras de `step` bytes, no máximo.
fn source(mut raw: &[u8], step: usize) -> impl FnMut(&mut [u8]) -> Result<usize, String> + '_ {
    move |buf| {
        let n = step.min(raw.len()).min(buf.len());
        buf[..n].copy_from_slice(&raw[..n]);
        raw = &raw[n..];
        Ok(n)
    }
}

fn response(raw: &[u8], step: usize, head: bool) -> Option<http::FullResponse> {
    http::fuzz_read_response(&mut source(raw, step), head, usize::MAX).ok().map(|(r, _)| r)
}

fn events(raw: &[u8], step: usize) -> (Option<u16>, Vec<String>) {
    let mut out = Vec::new();
    let status = http::fuzz_read_sse(&mut source(raw, step), usize::MAX, &mut |e| {
        out.push(e.to_string());
        Ok(true)
    });
    (status.ok(), out)
}

fuzz_target!(|data: &[u8]| {
    let [mode, step, raw @ ..] = data else { return };
    let head = mode & 1 == 1;
    // no máximo ~64 leituras: o SSE volta a ler o que já chegou a cada uma
    let step = (*step as usize).max(raw.len() / 64 + 1);

    let whole = response(raw, usize::MAX, head);
    assert_eq!(whole, response(raw, step, head), "a resposta depende de como os bytes chegam");
    if let (false, Some(r)) = (head, &whole) {
        assert_eq!(Some(r), http::parse_response_full(raw).ok().as_ref(), "ler aos poucos e de uma vez diferem");
    }
    if whole.is_some() {
        assert!(raw.windows(4).any(|w| w == b"\r\n\r\n"), "cabeçalhos por acabar deram uma resposta");
    }
    assert_eq!(events(raw, usize::MAX), events(raw, step), "os eventos dependem de como os bytes chegam");

    let status = 200 + u16::from(*mode);
    let sent = http_server::encode_response(status, &[], raw, false, true, 0);
    let (code, _, body) = response(&sent, step.max(sent.len() / 64 + 1), false).expect("resposta nossa ilegível");
    assert_eq!(code, status);
    assert_eq!(body, if matches!(status, 204 | 304) { &[][..] } else { raw });
});
