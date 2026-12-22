//! Editions (AEP-0038, LE-015): a edição escolhe o que o *front-end* aceita, para que uma
//! quebra só chegue a quem a pede. Um projecto sem `edition` fica na mais ANTIGA suportada —
//! nunca muda de comportamento por actualizar a toolchain. Um ficheiro solto fica na mais
//! recente (scripts soltos não têm promessa).
//!
//! A edição é do PROCESSO: a CLI decide-a uma vez, antes de analisar qualquer ficheiro, e os
//! *gates* (`current()`) só a lêem. Por isso um atómico chega; não há estado por tarefa.

use std::sync::atomic::{AtomicU8, Ordering};

/// Uma edição da linguagem. Acrescentar uma edição é acrescentar uma variante aqui (e a sua
/// pasta da conformance); nunca mudar o significado de uma que exista.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Edition {
    E2026,
}

/// Todas as edições suportadas, da mais antiga para a mais recente.
pub const SUPPORTED: &[Edition] = &[Edition::E2026];

impl Edition {
    /// A mais antiga suportada: a de um projecto que não declara `edition`.
    pub const OLDEST: Edition = Edition::E2026;
    /// A mais recente: a de um ficheiro solto e a que o `ayize new` escreve.
    pub const LATEST: Edition = Edition::E2026;

    /// O nome tal como aparece no `Ayize.toml` e no `--edition`.
    pub fn as_str(self) -> &'static str {
        match self {
            Edition::E2026 => "2026",
        }
    }

    /// Lê um nome de edição. Uma edição desconhecida é um ERRO (não um aviso): correr com
    /// regras que o autor não escolheu seria uma falha silenciosa.
    pub fn parse(s: &str) -> Result<Edition, String> {
        SUPPORTED.iter().copied().find(|e| e.as_str() == s.trim()).ok_or_else(|| {
            let list: Vec<&str> = SUPPORTED.iter().map(|e| e.as_str()).collect();
            format!("unknown edition `{s}` (supported: {})", list.join(", "))
        })
    }

    fn to_u8(self) -> u8 {
        match self {
            Edition::E2026 => 0,
        }
    }

    fn from_u8(v: u8) -> Edition {
        // Índice em `SUPPORTED` (a mesma ordem de `to_u8`); fora do intervalo, a mais antiga.
        SUPPORTED.get(v as usize).copied().unwrap_or(Edition::OLDEST)
    }
}

impl std::fmt::Display for Edition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Fixa a edição do processo (a CLI chama-o uma vez, antes de analisar código).
pub fn set_current(e: Edition) {
    CURRENT.store(e.to_u8(), Ordering::Relaxed);
}

/// A edição em vigor. Sem `set_current`, a mais antiga.
pub fn current() -> Edition {
    Edition::from_u8(CURRENT.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_aceita_as_suportadas_e_recusa_as_outras() {
        assert_eq!(Edition::parse("2026"), Ok(Edition::E2026));
        assert_eq!(Edition::parse(" 2026 "), Ok(Edition::E2026));
        let e = Edition::parse("2099").unwrap_err();
        assert!(e.contains("unknown edition `2099`") && e.contains("supported: 2026"), "{e}");
        assert!(Edition::parse("").is_err());
    }

    #[test]
    fn omissoes_e_ordem() {
        assert!(Edition::OLDEST <= Edition::LATEST);
        assert_eq!(SUPPORTED.first(), Some(&Edition::OLDEST));
        assert_eq!(SUPPORTED.last(), Some(&Edition::LATEST));
        set_current(Edition::LATEST);
        assert_eq!(current(), Edition::LATEST);
        for e in SUPPORTED {
            assert_eq!(Edition::from_u8(e.to_u8()), *e, "ida e volta de {e}");
        }
    }
}
