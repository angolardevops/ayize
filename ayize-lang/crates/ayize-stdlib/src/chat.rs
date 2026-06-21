//! Templates de **conversa** (chat): renderiza uma lista de mensagens
//! `[(role, content)]` no formato de prompt de um modelo. Cobre os formatos mais
//! comuns — ChatML (OpenAI/Qwen/…), Llama-2 ([INST]) e um genérico — sem o motor Jinja
//! completo do HuggingFace (que fica para trabalho futuro).
//!
//! `add_generation_prompt=true` acrescenta o cabeçalho do turno do assistente, para o
//! modelo continuar a partir daí.

/// Uma mensagem da conversa.
pub struct Msg {
    pub role: String,
    pub content: String,
}

/// Renderiza no formato pedido (`"chatml"`, `"llama2"` ou `"plain"`). `Err` se o formato
/// for desconhecido (nunca um template errado em silêncio).
pub fn render(msgs: &[Msg], format: &str, add_generation_prompt: bool) -> Result<String, String> {
    match format {
        "chatml" => Ok(chatml(msgs, add_generation_prompt)),
        "llama2" => Ok(llama2(msgs, add_generation_prompt)),
        "plain" => Ok(plain(msgs, add_generation_prompt)),
        other => Err(format!("chat: formato desconhecido `{other}` (use chatml/llama2/plain)")),
    }
}

/// ChatML: `<|im_start|>role\ncontent<|im_end|>\n` por mensagem.
fn chatml(msgs: &[Msg], gen: bool) -> String {
    let mut s = String::new();
    for m in msgs {
        s.push_str(&format!("<|im_start|>{}\n{}<|im_end|>\n", m.role, m.content));
    }
    if gen {
        s.push_str("<|im_start|>assistant\n");
    }
    s
}

/// Llama-2 chat: `<s>[INST] <<SYS>>\nsystem\n<</SYS>>\n\nuser [/INST] assistant </s>…`.
fn llama2(msgs: &[Msg], gen: bool) -> String {
    let system: Option<&Msg> = msgs.iter().find(|m| m.role == "system");
    let turns: Vec<&Msg> = msgs.iter().filter(|m| m.role != "system").collect();
    let mut s = String::new();
    let mut i = 0;
    let mut first = true;
    while i < turns.len() {
        let user = &turns[i];
        if user.role == "user" {
            s.push_str("<s>[INST] ");
            if first {
                if let Some(sys) = system {
                    s.push_str(&format!("<<SYS>>\n{}\n<</SYS>>\n\n", sys.content));
                }
                first = false;
            }
            s.push_str(&format!("{} [/INST]", user.content));
            // resposta do assistente, se existir
            if i + 1 < turns.len() && turns[i + 1].role == "assistant" {
                s.push_str(&format!(" {} </s>", turns[i + 1].content));
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    if gen {
        s.push(' ');
    }
    s
}

/// Genérico legível: `Role: content` por linha + `Assistant:` no fim se `gen`.
fn plain(msgs: &[Msg], gen: bool) -> String {
    let mut s = String::new();
    for m in msgs {
        let role = capitalize(&m.role);
        s.push_str(&format!("{role}: {}\n", m.content));
    }
    if gen {
        s.push_str("Assistant:");
    }
    s
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msgs() -> Vec<Msg> {
        vec![
            Msg { role: "system".into(), content: "You are helpful.".into() },
            Msg { role: "user".into(), content: "Hi".into() },
        ]
    }

    #[test]
    fn chatml_render() {
        let s = render(&msgs(), "chatml", true).unwrap();
        assert_eq!(
            s,
            "<|im_start|>system\nYou are helpful.<|im_end|>\n<|im_start|>user\nHi<|im_end|>\n<|im_start|>assistant\n"
        );
    }

    #[test]
    fn llama2_render() {
        let s = render(&msgs(), "llama2", false).unwrap();
        assert_eq!(s, "<s>[INST] <<SYS>>\nYou are helpful.\n<</SYS>>\n\nHi [/INST]");
        // com resposta do assistente fecha o turno.
        let conv = vec![
            Msg { role: "user".into(), content: "Hi".into() },
            Msg { role: "assistant".into(), content: "Hello!".into() },
        ];
        assert_eq!(render(&conv, "llama2", false).unwrap(), "<s>[INST] Hi [/INST] Hello! </s>");
    }

    #[test]
    fn plain_e_erro() {
        assert_eq!(render(&msgs(), "plain", true).unwrap(), "System: You are helpful.\nUser: Hi\nAssistant:");
        assert!(render(&msgs(), "jinja", false).is_err());
    }
}
