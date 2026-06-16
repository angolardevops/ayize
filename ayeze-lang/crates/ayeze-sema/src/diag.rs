//! Diagnósticos da análise semântica (erros e avisos).

/// Gravidade de um diagnóstico: erro (bloqueia) ou aviso (não bloqueia).
#[derive(Debug, Clone, PartialEq)]
pub enum Severity {
    Error,
    Warning,
}

/// Um diagnóstico: gravidade, código pesquisável (ex.: `E0425`) e mensagem.
#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub msg: String,
}

impl Diagnostic {
    /// Cria um diagnóstico de erro.
    pub fn error(code: &'static str, msg: impl Into<String>) -> Self {
        Diagnostic { severity: Severity::Error, code, msg: msg.into() }
    }
    /// Cria um diagnóstico de aviso.
    pub fn warn(code: &'static str, msg: impl Into<String>) -> Self {
        Diagnostic { severity: Severity::Warning, code, msg: msg.into() }
    }
    /// `true` se for um erro (não um aviso).
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}
