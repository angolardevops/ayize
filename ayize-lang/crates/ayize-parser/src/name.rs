//! Nomes de variáveis internados (LE-016).
//!
//! PORQUÊ: o avaliador procura variáveis em cada passo. Com `String`, cada procura calculava um hash e
//! comparava texto, e cada `let` alocava o nome outra vez. Aqui o mesmo texto é sempre o mesmo ponteiro:
//! comparar dois nomes é comparar dois ponteiros, e copiar um nome não toca na memória dele (um `Arc<str>`
//! tocaria, e as threads do `parallel.map` disputariam o contador).
//!
//! O texto de cada nome distinto fica alocado até o processo acabar. O total é o dos identificadores
//! diferentes que o parser leu, não o de vezes que aparecem.

use std::borrow::Borrow;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// Um nome internado. Lê-se como `&str` (`Deref`); a igualdade entre dois `Name` é a do ponteiro.
#[derive(Clone, Copy)]
pub struct Name(&'static str);

impl Name {
    pub fn new(s: &str) -> Name {
        static TABLE: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
        // Um pânico com o lock na mão não deixa a tabela a meio: o `insert` é a última operação.
        let mut t = TABLE.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner());
        if let Some(n) = t.get(s) {
            return Name(n);
        }
        let n: &'static str = Box::leak(s.to_owned().into_boxed_str());
        t.insert(n);
        Name(n)
    }

    pub fn as_str(&self) -> &'static str {
        self.0
    }
}

impl PartialEq for Name {
    #[inline]
    fn eq(&self, o: &Name) -> bool {
        std::ptr::eq(self.0, o.0)
    }
}
impl Eq for Name {}

// O hash e a ordem são os do texto, para que um `Name` procure em mapas de `&str`/`String`.
impl std::hash::Hash for Name {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.0.hash(h)
    }
}
impl PartialOrd for Name {
    fn partial_cmp(&self, o: &Name) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Name {
    fn cmp(&self, o: &Name) -> std::cmp::Ordering {
        self.0.cmp(o.0)
    }
}
impl Borrow<str> for Name {
    fn borrow(&self) -> &str {
        self.0
    }
}
impl AsRef<str> for Name {
    fn as_ref(&self) -> &str {
        self.0
    }
}
impl std::ops::Deref for Name {
    type Target = str;
    fn deref(&self) -> &str {
        self.0
    }
}
impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self.0, f)
    }
}
impl std::fmt::Debug for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.0, f)
    }
}
impl PartialEq<str> for Name {
    fn eq(&self, o: &str) -> bool {
        self.0 == o
    }
}
impl PartialEq<&str> for Name {
    fn eq(&self, o: &&str) -> bool {
        self.0 == *o
    }
}
impl PartialEq<String> for Name {
    fn eq(&self, o: &String) -> bool {
        self.0 == o
    }
}
impl PartialEq<Name> for String {
    fn eq(&self, o: &Name) -> bool {
        self == o.0
    }
}
impl From<&str> for Name {
    fn from(s: &str) -> Name {
        Name::new(s)
    }
}
impl From<String> for Name {
    fn from(s: String) -> Name {
        Name::new(&s)
    }
}
impl From<Name> for String {
    fn from(n: Name) -> String {
        n.0.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::Name;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn o_mesmo_texto_e_o_mesmo_nome() {
        let (a, b, c) = (Name::new("abc"), Name::from(String::from("abc")), Name::new("abd"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(Name::new("ab"), a, "um prefixo é outro nome");
        assert_eq!(Name::new(""), Name::new(""));
        assert_eq!(a, "abc");
        assert_eq!(format!("{a} {a:?}"), "abc \"abc\"");
        assert!(a < c);
    }

    #[test]
    fn procura_em_mapas_pelo_texto() {
        let m: HashMap<Name, i32> = [(Name::new("x"), 1)].into();
        assert_eq!(m.get("x"), Some(&1));
        let s: HashSet<String> = ["x".to_string()].into();
        assert!(s.contains(Name::new("x").as_str()));
    }

    #[test]
    fn iguais_entre_threads() {
        let hs: Vec<_> = (0..8).map(|_| std::thread::spawn(|| (0..200).map(|i| Name::new(&format!("n{i}"))).collect::<Vec<_>>())).collect();
        let r: Vec<Vec<Name>> = hs.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(r.iter().all(|v| *v == r[0]));
    }
}
