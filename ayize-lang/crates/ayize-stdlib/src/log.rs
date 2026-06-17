//! Logging **estruturado**: níveis, campos chave-valor e saída em texto ou JSON.
//! A base de observabilidade de serviços robustos. Compõe com `json` (escaping
//! correto) e `time` (timestamp). As funções de formatação são PURAS (saída
//! determinística dado um `Record`), por isso testáveis sem o relógio.

use crate::json::{self, Json};

/// Severidade de um evento (ordem: Debug &lt; Info &lt; Warn &lt; Error).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(&self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// Um registo de log: nível, mensagem, campos e timestamp (segundos UNIX).
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub level: Level,
    pub msg: String,
    pub fields: Vec<(String, String)>,
    pub ts: u64,
}

impl Record {
    pub fn new(level: Level, msg: &str, fields: &[(&str, &str)], ts: u64) -> Self {
        Record {
            level,
            msg: msg.to_string(),
            fields: fields.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ts,
        }
    }
}

/// Formato de texto, legível por humanos: `LEVEL ts=.. msg key=val key=val`.
pub fn format_text(r: &Record) -> String {
    let mut s = format!("{} ts={} {}", r.level.as_str().to_uppercase(), r.ts, r.msg);
    for (k, v) in &r.fields {
        s.push_str(&format!(" {k}={v}"));
    }
    s
}

/// Formato JSON, uma linha por evento (machine-readable). Usa `json` para escaping
/// correto e preserva a ordem dos campos.
pub fn format_json(r: &Record) -> String {
    let mut obj = vec![
        ("level".to_string(), Json::Str(r.level.as_str().to_string())),
        ("ts".to_string(), Json::Num(r.ts as f64)),
        ("msg".to_string(), Json::Str(r.msg.clone())),
    ];
    for (k, v) in &r.fields {
        obj.push((k.clone(), Json::Str(v.clone())));
    }
    json::to_string(&Json::Object(obj))
}

/// Emite um log em texto para o stderr, carimbando a hora atual.
pub fn log(level: Level, msg: &str, fields: &[(&str, &str)]) {
    let r = Record::new(level, msg, fields, crate::time::unix_secs());
    eprintln!("{}", format_text(&r));
}

pub fn debug(msg: &str, fields: &[(&str, &str)]) {
    log(Level::Debug, msg, fields);
}
pub fn info(msg: &str, fields: &[(&str, &str)]) {
    log(Level::Info, msg, fields);
}
pub fn warn(msg: &str, fields: &[(&str, &str)]) {
    log(Level::Warn, msg, fields);
}
pub fn error(msg: &str, fields: &[(&str, &str)]) {
    log(Level::Error, msg, fields);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec() -> Record {
        Record::new(Level::Info, "request", &[("path", "/v1/chat"), ("ms", "42")], 1000)
    }

    #[test]
    fn texto_e_determinista() {
        assert_eq!(format_text(&rec()), "INFO ts=1000 request path=/v1/chat ms=42");
    }

    #[test]
    fn json_e_determinista_e_ordenado() {
        assert_eq!(
            format_json(&rec()),
            r#"{"level":"info","ts":1000,"msg":"request","path":"/v1/chat","ms":"42"}"#
        );
    }

    #[test]
    fn json_faz_escaping() {
        let r = Record::new(Level::Error, "boom \"x\"", &[], 5);
        assert_eq!(format_json(&r), r#"{"level":"error","ts":5,"msg":"boom \"x\""}"#);
    }

    #[test]
    fn niveis_ordenam() {
        assert!(Level::Debug < Level::Info && Level::Info < Level::Warn && Level::Warn < Level::Error);
    }
}
