//! Quem pode carregar o quê: a regra de segurança do AEP-0037.
//!
//! A lista vem de quem corre o programa (o `Ayize.toml` do projecto, ou `--allow-ffi`), é fixada uma
//! vez no arranque e nada em `.az` a altera. Sem lista, tudo é recusado: quem usar este crate e se
//! esquecer de a definir falha fechado.

use crate::Error;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// A pasta a que os caminhos relativos se referem.
    pub base: PathBuf,
    /// As bibliotecas autorizadas, tal como foram escritas.
    pub allow: Vec<String>,
    /// O que os pacotes declararam precisar: `(pacote, biblioteca)`. Só serve para a mensagem de erro
    /// dizer quem pediu; não autoriza nada.
    pub needs: Vec<(String, String)>,
    /// `true` num executável do `ayize build`: a lista já não se muda, e a mensagem di-lo.
    pub bundled: bool,
}

/// O que abrir, depois de autorizado.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    /// Um nome, a procurar nas pastas do sistema.
    System,
    /// Um ficheiro, já com as ligações simbólicas resolvidas: abre-se o que se verificou.
    File(PathBuf),
}

static POLICY: OnceLock<Policy> = OnceLock::new();

/// Fixa a lista. Só a primeira chamada conta: `false` se já estava fixada.
pub fn set(p: Policy) -> bool {
    POLICY.set(p).is_ok()
}

/// A política em vigor, se já foi fixada: o `ayize test` passa-a ao processo de cada ficheiro.
pub fn current() -> Option<&'static Policy> {
    POLICY.get()
}

/// Um nome de biblioteca que se pode pôr numa lista. Recusa o que pareceria autorizar tudo.
pub fn check_entry(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("a library name cannot be empty".to_string());
    }
    // Nenhuma biblioteca se abre com um nome destes, e o executável nativo separa a lista por NUL.
    if name.contains('\0') {
        return Err("a library name cannot contain a NUL byte".to_string());
    }
    if name.contains('*') {
        return Err(format!("`{name}`: wildcards are not supported, list each library by name"));
    }
    Ok(())
}

pub(crate) fn authorise(name: &str) -> Result<Target, Error> {
    static NONE: OnceLock<Policy> = OnceLock::new();
    POLICY.get().unwrap_or_else(|| NONE.get_or_init(Policy::default)).authorise(name)
}

impl Policy {
    pub fn authorise(&self, name: &str) -> Result<Target, Error> {
        if !name.contains('/') {
            return if self.allow.iter().any(|a| a == name) { Ok(Target::System) } else { Err(self.denied(name)) };
        }
        // Compara ficheiros, não texto: `./a/../x.so` e uma ligação para `x.so` são o mesmo.
        let (path, exists) = self.resolve(name);
        if !self.allow.iter().any(|a| a.contains('/') && self.resolve(a).0 == path) {
            return Err(self.denied(name));
        }
        if !exists {
            return Err(Error::Load(format!("cannot open `{name}`: no such file ({})", path.display())));
        }
        Ok(Target::File(path))
    }

    fn resolve(&self, p: &str) -> (PathBuf, bool) {
        let joined = self.base.join(Path::new(p));
        match joined.canonicalize() {
            Ok(c) => (c, true),
            Err(_) => (joined, false),
        }
    }

    fn denied(&self, name: &str) -> Error {
        let mut who: Vec<String> =
            self.needs.iter().filter(|(_, lib)| lib == name).map(|(pkg, _)| format!("`{pkg}`")).collect();
        who.sort();
        who.dedup();
        let who = match who.len() {
            0 => String::new(),
            1 => format!(" (requested by package {})", who[0]),
            _ => format!(" (requested by packages {})", who.join(", ")),
        };
        let how = if self.bundled {
            "The list is fixed when the executable is built. To allow it, add to Ayize.toml and build again:"
        } else {
            "To allow it, add to Ayize.toml:"
        };
        let flag = if self.bundled { String::new() } else { format!("\n  or run with --allow-ffi={name}") };
        Error::NotAllowed(format!(
            "library `{name}` is not allowed{who}\n  hint: native code can crash or corrupt the process. {how}\n      [ffi]\n      allow = [{name:?}]{flag}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(base: &Path, allow: &[&str]) -> Policy {
        Policy { base: base.into(), allow: allow.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn nome_e_exacto() {
        let pol = p(Path::new("/"), &["z"]);
        assert_eq!(pol.authorise("z"), Ok(Target::System));
        for n in ["Z", "zz", "", "libz.so", "libz.so.1", "./z", "/usr/lib/libz.dylib", "z "] {
            assert!(matches!(pol.authorise(n), Err(Error::NotAllowed(_))), "{n:?}");
        }
    }

    #[test]
    fn caminho_compara_o_ficheiro_e_nao_o_texto() {
        let d = std::env::temp_dir().join(format!("ayize-ffi-policy-{}", std::process::id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a.so"), "a").unwrap();
        std::fs::write(d.join("b.so"), "b").unwrap();
        let pol = p(&d, &["./a.so", "z"]);
        let real = Target::File(d.join("a.so").canonicalize().unwrap());
        assert_eq!(pol.authorise("./a.so").as_ref(), Ok(&real));
        assert_eq!(pol.authorise("./sub/../a.so").as_ref(), Ok(&real));
        assert!(matches!(pol.authorise("./sub/../b.so"), Err(Error::NotAllowed(_))));
        // Um nome sem `/` nunca é um ficheiro da pasta, mesmo que lá esteja.
        assert!(matches!(pol.authorise("a.so"), Err(Error::NotAllowed(_))));
        // Um `z` autorizado (sistema) não autoriza um ficheiro `z`.
        std::fs::write(d.join("z"), "z").unwrap();
        assert!(matches!(pol.authorise("./z"), Err(Error::NotAllowed(_))));
        #[cfg(unix)]
        {
            // A ligação autorizada vale pelo que aponta agora.
            std::os::unix::fs::symlink(d.join("b.so"), d.join("liga.so")).unwrap();
            assert!(matches!(pol.authorise("./liga.so"), Err(Error::NotAllowed(_))));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn autorizado_mas_inexistente_e_erro_de_carga() {
        let pol = p(Path::new("/nao-existe"), &["./x.so"]);
        assert!(matches!(pol.authorise("./x.so"), Err(Error::Load(_))));
        assert!(matches!(pol.authorise("./y.so"), Err(Error::NotAllowed(_))));
    }

    #[test]
    fn a_mensagem_diz_quem_pediu_e_como_autorizar() {
        let mut pol = p(Path::new("/"), &[]);
        pol.needs = vec![("kafka".into(), "rdkafka".into()), ("outro".into(), "z".into())];
        let Err(Error::NotAllowed(m)) = pol.authorise("rdkafka") else { panic!() };
        assert!(m.contains("requested by package `kafka`") && m.contains("allow = [\"rdkafka\"]"), "{m}");
        assert!(m.contains("--allow-ffi=rdkafka"), "{m}");
        pol.bundled = true;
        let Err(Error::NotAllowed(m)) = pol.authorise("rdkafka") else { panic!() };
        assert!(m.contains("build again") && !m.contains("--allow-ffi"), "{m}");
    }

    #[test]
    fn a_lista_nao_aceita_tudo() {
        assert!(check_entry("z").is_ok());
        for n in ["*", "lib*", "", "  ", "a\0b"] {
            assert!(check_entry(n).is_err(), "{n:?}");
        }
    }
}
