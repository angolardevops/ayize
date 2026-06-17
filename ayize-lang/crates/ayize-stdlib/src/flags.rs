//! Parsing de argumentos de linha de comando (estilo `flag` do Go / argparse).

use std::collections::HashMap;

/// Argumentos parseados: flags (`--chave valor` ou `--chave=valor`),
/// booleanas (`--flag`) e posicionais.
#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub flags: HashMap<String, String>,
    pub positionals: Vec<String>,
}

impl Args {
    /// Valor de uma flag, se existir.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.flags.get(key).map(|s| s.as_str())
    }
    /// `true` se uma flag booleana foi passada.
    pub fn has(&self, key: &str) -> bool {
        self.flags.contains_key(key)
    }
}

/// Parseia argumentos. Regra **inequívoca** (sem precisar de schema):
/// valores via `--chave=valor`; `--flag` (sem `=`) é booleana (`"true"`);
/// tudo o que não começa por `--` é posicional.
pub fn parse(argv: &[String]) -> Args {
    let mut out = Args::default();
    for a in argv {
        if let Some(rest) = a.strip_prefix("--") {
            if let Some((k, v)) = rest.split_once('=') {
                out.flags.insert(k.to_string(), v.to_string());
            } else {
                out.flags.insert(rest.to_string(), "true".to_string()); // booleana
            }
        } else {
            out.positionals.push(a.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn flag_com_valor() {
        let a = parse(&v(&["--target=linux/amd64", "ficheiro.az"]));
        assert_eq!(a.get("target"), Some("linux/amd64"));
        assert_eq!(a.positionals, vec!["ficheiro.az"]);
    }

    #[test]
    fn flag_com_igual() {
        let a = parse(&v(&["--opt-level=3"]));
        assert_eq!(a.get("opt-level"), Some("3"));
    }

    #[test]
    fn flag_booleana() {
        let a = parse(&v(&["--release", "build"]));
        assert!(a.has("release"));
        assert_eq!(a.get("release"), Some("true"));
        assert_eq!(a.positionals, vec!["build"]); // `build` é posicional, não valor
    }

    #[test]
    fn mistura() {
        let a = parse(&v(&["run", "--target=mac/arm64", "--release", "app.az"]));
        assert_eq!(a.positionals, vec!["run", "app.az"]);
        assert_eq!(a.get("target"), Some("mac/arm64"));
        assert!(a.has("release"));
    }
}
