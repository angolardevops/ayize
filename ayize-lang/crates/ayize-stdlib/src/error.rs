//! Erros encadeáveis — *wrapping* com causa raiz (estilo `errors.Unwrap` do Go /
//! `Error::source` do Rust). Acrescenta contexto a um erro sem perder a origem, e
//! permite percorrer a cadeia até à raiz. É o par, ao nível de aplicação, dos
//! diagnósticos `caused_by` do compilador.

/// Um erro com mensagem e, opcionalmente, a causa que o originou.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub msg: String,
    pub cause: Option<Box<Error>>,
}

impl Error {
    /// Um erro-folha (sem causa).
    pub fn new(msg: impl Into<String>) -> Self {
        Error { msg: msg.into(), cause: None }
    }

    /// Embrulha `cause` com mais contexto: `wrap("ao gravar", io_err)`.
    pub fn wrap(msg: impl Into<String>, cause: Error) -> Self {
        Error { msg: msg.into(), cause: Some(Box::new(cause)) }
    }

    /// A cadeia de mensagens, do exterior até à raiz.
    pub fn chain(&self) -> Vec<&str> {
        let mut out = vec![self.msg.as_str()];
        let mut cur = &self.cause;
        while let Some(e) = cur {
            out.push(e.msg.as_str());
            cur = &e.cause;
        }
        out
    }

    /// A causa raiz (o erro mais profundo da cadeia).
    pub fn root(&self) -> &Error {
        let mut cur = self;
        while let Some(e) = &cur.cause {
            cur = e;
        }
        cur
    }

    /// Alguma mensagem da cadeia contém `needle`? (à `errors.Is`, por substring.)
    pub fn is(&self, needle: &str) -> bool {
        self.chain().iter().any(|m| m.contains(needle))
    }
}

impl std::fmt::Display for Error {
    /// `"exterior: meio: raiz"`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.chain().join(": "))
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_preserva_a_cadeia_e_a_raiz() {
        let root = Error::new("connection refused");
        let mid = Error::wrap("dial 127.0.0.1:8080", root);
        let top = Error::wrap("fetch model", mid);

        assert_eq!(top.chain(), vec!["fetch model", "dial 127.0.0.1:8080", "connection refused"]);
        assert_eq!(top.root().msg, "connection refused");
        assert_eq!(top.to_string(), "fetch model: dial 127.0.0.1:8080: connection refused");
    }

    #[test]
    fn is_encontra_na_cadeia() {
        let e = Error::wrap("ao carregar pesos", Error::new("file not found"));
        assert!(e.is("file not found")); // a causa raiz
        assert!(e.is("carregar")); // o contexto exterior
        assert!(!e.is("timeout"));
    }

    #[test]
    fn erro_folha_sem_causa() {
        let e = Error::new("boom");
        assert_eq!(e.chain(), vec!["boom"]);
        assert_eq!(e.root().msg, "boom");
        assert!(e.cause.is_none());
    }
}
