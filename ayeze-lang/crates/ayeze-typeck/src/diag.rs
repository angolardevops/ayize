//! Diagnósticos que apontam a causa raiz (estilo rustc).

use ayeze_lexer::Span;

/// Uma etiqueta: uma mensagem ancorada a um intervalo do código-fonte.
pub struct Label {
    pub span: Span,
    pub msg: String,
}

/// Um diagnóstico rico — não uma simples string.
pub struct Diagnostic {
    pub code: &'static str,
    pub title: String,
    pub primary: Label,
    pub secondary: Vec<Label>,
    pub help: Option<String>,
    pub caused_by: Option<Box<Diagnostic>>,
}

impl Diagnostic {
    pub fn error(code: &'static str, title: impl Into<String>, span: Span) -> Self {
        Diagnostic {
            code,
            title: title.into(),
            primary: Label { span, msg: String::new() },
            secondary: Vec::new(),
            help: None,
            caused_by: None,
        }
    }

    pub fn with_label(mut self, msg: impl Into<String>) -> Self {
        self.primary.msg = msg.into();
        self
    }

    pub fn with_help(mut self, h: impl Into<String>) -> Self {
        self.help = Some(h.into());
        self
    }

    pub fn caused_by(mut self, d: Diagnostic) -> Self {
        self.caused_by = Some(Box::new(d));
        self
    }

    /// Renderiza no estilo rustc: cabeçalho, posição (linha:coluna), label e ajuda.
    pub fn render(&self, src: &str) -> String {
        let (line, col) = ayeze_lexer::line_col(src, self.primary.span.start);
        let mut out = format!("error[{}]: {}\n", self.code, self.title);
        out.push_str(&format!("  --> {}:{}\n", line, col));
        if !self.primary.msg.is_empty() {
            out.push_str(&format!("   | {}\n", self.primary.msg));
        }
        for lbl in &self.secondary {
            out.push_str(&format!("   | {}\n", lbl.msg));
        }
        if let Some(h) = &self.help {
            out.push_str(&format!("   = ajuda: {}\n", h));
        }
        if let Some(cause) = &self.caused_by {
            out.push_str("   = causado por:\n");
            out.push_str(&cause.render(src));
        }
        out
    }
}
