//! Serving de LLM — endpoint **compatível com a API da OpenAI** (`/v1/chat/completions`)
//! e streaming SSE. O protocolo é real e testável; o **modelo é injetável**: o stub
//! por defeito, ou o nanoGPT real (`gpt`) via `chat_completion_with` — é a ponte
//! "construir → treinar → SERVIR", tudo na Ayize.

use crate::http::{Request, Response, Server};
use crate::json::{self, Json};

/// O "modelo" por defeito: stub determinístico (eco). Para gerar com o nanoGPT
/// real, usa `chat_completion_with(body, |prompt| ...)`.
fn generate(prompt: &str) -> String {
    format!("(ayize) recebi a tua mensagem: \"{prompt}\"")
}

/// Monta a resposta `chat.completion` (formato OpenAI) a partir do prompt+conteúdo.
fn build_completion(prompt: &str, content: String) -> Json {
    let n_prompt = prompt.split_whitespace().count() as f64;
    let n_completion = content.split_whitespace().count() as f64;
    Json::Object(vec![
        ("id".into(), Json::Str("chatcmpl-ayize-1".into())),
        ("object".into(), Json::Str("chat.completion".into())),
        ("model".into(), Json::Str("ayize".into())),
        (
            "choices".into(),
            Json::Array(vec![Json::Object(vec![
                ("index".into(), Json::Num(0.0)),
                (
                    "message".into(),
                    Json::Object(vec![
                        ("role".into(), Json::Str("assistant".into())),
                        ("content".into(), Json::Str(content)),
                    ]),
                ),
                ("finish_reason".into(), Json::Str("stop".into())),
            ])]),
        ),
        (
            "usage".into(),
            Json::Object(vec![
                ("prompt_tokens".into(), Json::Num(n_prompt)),
                ("completion_tokens".into(), Json::Num(n_completion)),
                ("total_tokens".into(), Json::Num(n_prompt + n_completion)),
            ]),
        ),
    ])
}

/// Como `chat_completion`, mas com um **gerador injetado** — liga aqui o nanoGPT
/// real: `chat_completion_with(body, |p| chat_reply(&gpt, &tok, p, 32))`.
pub fn chat_completion_with(body: &str, mut gen: impl FnMut(&str) -> String) -> Json {
    let prompt = last_user_message(body);
    let content = gen(&prompt);
    build_completion(&prompt, content)
}

/// Extrai o conteúdo da última mensagem `role == "user"` do corpo JSON.
fn last_user_message(body: &str) -> String {
    let v = match json::parse(body) {
        Ok(v) => v,
        Err(_) => return String::new(),
    };
    if let Some(Json::Array(msgs)) = v.get("messages") {
        for m in msgs.iter().rev() {
            if m.get("role") == Some(&Json::Str("user".to_string())) {
                if let Some(Json::Str(c)) = m.get("content") {
                    return c.clone();
                }
            }
        }
    }
    String::new()
}

/// Resposta não-streaming no formato OpenAI `chat.completion` (modelo stub).
pub fn chat_completion(body: &str) -> Json {
    let prompt = last_user_message(body);
    build_completion(&prompt, generate(&prompt))
}

/// Chunks SSE para streaming token-a-token (`chat.completion.chunk`), terminando
/// em `data: [DONE]` — exactamente o que a API da OpenAI emite.
pub fn chat_stream_chunks(body: &str) -> Vec<String> {
    let content = generate(&last_user_message(body));
    let mut chunks = Vec::new();
    for token in content.split_inclusive(' ') {
        let delta = Json::Object(vec![
            ("object".into(), Json::Str("chat.completion.chunk".into())),
            (
                "choices".into(),
                Json::Array(vec![Json::Object(vec![(
                    "delta".into(),
                    Json::Object(vec![("content".into(), Json::Str(token.to_string()))]),
                )])]),
            ),
        ]);
        chunks.push(format!("data: {}\n\n", json::to_string(&delta)));
    }
    chunks.push("data: [DONE]\n\n".to_string());
    chunks
}

/// Constrói o servidor com os endpoints compatíveis com a OpenAI.
pub fn openai_server() -> Server {
    let mut s = Server::new();
    s.route(
        "POST",
        "/v1/chat/completions",
        Box::new(|req: &Request| Response::json(200, json::to_string(&chat_completion(&req.body)))),
    );
    s.route(
        "GET",
        "/v1/models",
        Box::new(|_| {
            Response::json(200, r#"{"object":"list","data":[{"id":"ayize","object":"model"}]}"#)
        }),
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    const BODY: &str = r#"{"model":"ayize","messages":[{"role":"system","content":"sê útil"},{"role":"user","content":"olá mundo"}]}"#;

    #[test]
    fn chat_completion_tem_forma_openai() {
        let v = chat_completion(BODY);
        assert_eq!(v.get("object"), Some(&Json::Str("chat.completion".into())));
        if let Some(Json::Array(choices)) = v.get("choices") {
            let msg = choices[0].get("message").unwrap();
            assert_eq!(msg.get("role"), Some(&Json::Str("assistant".into())));
            if let Some(Json::Str(c)) = msg.get("content") {
                assert!(c.contains("olá mundo")); // usou a última mensagem do user
            } else {
                panic!("sem content");
            }
        } else {
            panic!("sem choices");
        }
    }

    #[test]
    fn streaming_termina_em_done() {
        let chunks = chat_stream_chunks(BODY);
        assert!(chunks.len() > 1);
        assert!(chunks[0].starts_with("data: "));
        assert!(chunks[0].contains("chat.completion.chunk"));
        assert_eq!(chunks.last().unwrap(), "data: [DONE]\n\n");
    }

    #[test]
    fn integracao_tcp_real() {
        // arranca o servidor numa porta efémera, faz um POST real, valida a resposta.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let server = openai_server();
            server.serve_once(&listener).unwrap();
        });

        let mut stream = TcpStream::connect(addr).unwrap();
        let req = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            BODY.len(),
            BODY
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        handle.join().unwrap();

        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        // o corpo (após os headers) é JSON válido no formato OpenAI
        let (_, body) = resp.split_once("\r\n\r\n").unwrap();
        let v = json::parse(body).unwrap();
        assert_eq!(v.get("object"), Some(&Json::Str("chat.completion".into())));
    }
}
