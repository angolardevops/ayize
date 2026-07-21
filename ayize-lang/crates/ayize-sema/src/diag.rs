//! Diagnósticos da análise semântica (erros e avisos).

use ayize_lexer::Span;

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
    /// Sugestão estruturada (ex.: "did you mean `contagem`?"). Produzida pela
    /// análise (que tem o contexto — escopos, candidatos); o renderer (CLI/LSP)
    /// limita-se a exibi-la. `None` = sem sugestão específica.
    pub hint: Option<String>,
}

impl Diagnostic {
    /// Construtor SEM posição — só para diagnósticos de nível de módulo/fonte
    /// onde não existe um span real. Com um span disponível, usa `error_at`.
    pub fn error(code: &'static str, msg: impl Into<String>) -> Self {
        Diagnostic { severity: Severity::Error, code, msg: msg.into(), span_start: None, span_end: None, hint: None }
    }
    /// Construtor SEM posição (aviso) — par do `error`; preferir `warn_at`.
    pub fn warn(code: &'static str, msg: impl Into<String>) -> Self {
        Diagnostic { severity: Severity::Warning, code, msg: msg.into(), span_start: None, span_end: None, hint: None }
    }
    /// Construtor canónico de erro COM posição (offsets de byte no fonte).
    pub fn error_at(code: &'static str, msg: impl Into<String>, start: usize, end: usize) -> Self {
        Diagnostic { severity: Severity::Error, code, msg: msg.into(), span_start: Some(start), span_end: Some(end), hint: None }
    }
    /// Construtor canónico de aviso COM posição (offsets de byte no fonte).
    pub fn warn_at(code: &'static str, msg: impl Into<String>, start: usize, end: usize) -> Self {
        Diagnostic { severity: Severity::Warning, code, msg: msg.into(), span_start: Some(start), span_end: Some(end), hint: None }
    }
    /// Erro num `Span` da AST. Um span vazio (`0..0`, AST sintética) degrada
    /// honestamente para o construtor sem posição — nunca um caret inventado.
    pub fn error_span(code: &'static str, msg: impl Into<String>, span: &Span) -> Self {
        if span.end > span.start {
            Self::error_at(code, msg, span.start, span.end)
        } else {
            Self::error(code, msg)
        }
    }
    /// Aviso num `Span` da AST — par do `error_span`.
    pub fn warn_span(code: &'static str, msg: impl Into<String>, span: &Span) -> Self {
        if span.end > span.start {
            Self::warn_at(code, msg, span.start, span.end)
        } else {
            Self::warn(code, msg)
        }
    }
    /// Anexa uma sugestão estruturada (builder).
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
    pub fn is_warning(&self) -> bool {
        self.severity == Severity::Warning
    }
}
