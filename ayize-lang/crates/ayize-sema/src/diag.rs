//! Diagnósticos da análise semântica (erros e avisos).

/// Gravidade de um diagnóstico: erro (bloqueia) ou aviso (não bloqueia).
#[derive(Debug, Clone, PartialEq)]
pub enum Severity {
    Error,
    Warning,
}

/// Um diagnóstico: gravidade, código pesquisável (ex.: `E0425`), mensagem e
/// posição opcional no fonte (offset de byte) para mostrar contexto de código.
#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub msg: String,
    /// Offset de byte do início do token problemático no código-fonte.
    /// `None` quando não há posição disponível (e.g. diagnósticos de nível de módulo).
    pub span_start: Option<usize>,
    /// Offset de byte do fim do token (exclusivo). `None` ↔ `span_start` é `None`.
    pub span_end: Option<usize>,
}

impl Diagnostic {
    pub fn error(code: &'static str, msg: impl Into<String>) -> Self {
        Diagnostic { severity: Severity::Error, code, msg: msg.into(), span_start: None, span_end: None }
    }
    pub fn warn(code: &'static str, msg: impl Into<String>) -> Self {
        Diagnostic { severity: Severity::Warning, code, msg: msg.into(), span_start: None, span_end: None }
    }
    pub fn error_at(code: &'static str, msg: impl Into<String>, start: usize, end: usize) -> Self {
        Diagnostic { severity: Severity::Error, code, msg: msg.into(), span_start: Some(start), span_end: Some(end) }
    }
    pub fn warn_at(code: &'static str, msg: impl Into<String>, start: usize, end: usize) -> Self {
        Diagnostic { severity: Severity::Warning, code, msg: msg.into(), span_start: Some(start), span_end: Some(end) }
    }
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
    pub fn is_warning(&self) -> bool {
        self.severity == Severity::Warning
    }
}
