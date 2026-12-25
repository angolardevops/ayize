//! O que se sabe de um padrão só pela sua forma (AEP-0055): os nomes que liga, se pode falhar, e como
//! se escreve. O casamento está no motor e a cobertura em [`crate::cover`].

use crate::ast::{Block, Expr, Pattern, Stmt};
use crate::name::Name;
use std::fmt;

impl Pattern {
    /// Os nomes que o padrão liga, pela ordem em que aparecem. As alternativas de `|` ligam os mesmos
    /// (E0625), por isso contam os da primeira.
    pub fn names(&self) -> Vec<Name> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect(&self, out: &mut Vec<Name>) {
        match self {
            Pattern::Binding(n) => out.push(*n),
            Pattern::Ctor(_, ps) | Pattern::Tuple(ps) => ps.iter().for_each(|p| p.collect(out)),
            Pattern::List { before, rest, after } => {
                before.iter().for_each(|p| p.collect(out));
                out.extend(rest.iter().flatten());
                after.iter().for_each(|p| p.collect(out));
            }
            Pattern::Struct { fields, .. } => fields.iter().for_each(|(_, p)| p.collect(out)),
            Pattern::Or(ps) => {
                if let Some(p) = ps.first() {
                    p.collect(out);
                }
            }
            Pattern::Int(_) | Pattern::Str(_) | Pattern::Bool(_) | Pattern::Nil | Pattern::Wildcard => {}
        }
    }

    /// `true` se casa com qualquer valor do tipo que descreve: pode estar num `let`, num parâmetro, num
    /// `for` ou numa compreensão. Uma lista pode sempre falhar, porque o tamanho não faz parte do tipo.
    pub fn irrefutable(&self) -> bool {
        match self {
            Pattern::Wildcard | Pattern::Binding(_) => true,
            Pattern::Tuple(ps) => ps.iter().all(Pattern::irrefutable),
            Pattern::Struct { fields, .. } => fields.iter().all(|(_, p)| p.irrefutable()),
            Pattern::Or(ps) => ps.iter().any(Pattern::irrefutable),
            _ => false,
        }
    }

    /// Um tuplo só de nomes, `(a, _, c)`: o nome de cada posição (`None` é `_`).
    pub fn flat(&self) -> Option<Vec<Option<Name>>> {
        let Pattern::Tuple(ps) = self else { return None };
        ps.iter()
            .map(|p| match p {
                Pattern::Binding(n) => Some(Some(*n)),
                Pattern::Wildcard => Some(None),
                _ => None,
            })
            .collect()
    }
}

/// Um parâmetro ou variável de `for` escrito como padrão chama-se pelo texto do padrão, que nenhum
/// identificador pode ter: `fn((k, v)) => …` tem o parâmetro `(k, v)`, e o corpo abre com
/// `let (k, v) = …` sobre ele.
pub fn from_pattern(name: &str) -> bool {
    name.contains(['(', '[', '{'])
}

/// `true` se um `for` com estas variáveis percorre um mapa aos pares `(chave, valor)`, e não às chaves.
pub fn takes_pairs(vars: &[Name]) -> bool {
    vars.len() > 1 || vars.iter().any(|v| v.starts_with('('))
}

/// O padrão com que o corpo desfaz o parâmetro ou variável `name` (ver [`from_pattern`]).
pub fn opened<'a>(name: &str, body: &'a Block) -> Option<&'a Pattern> {
    if !from_pattern(name) {
        return None;
    }
    body.iter().take_while(|s| is_opening(&s.node)).find_map(|s| match &s.node {
        Stmt::LetPat { pattern, value: Expr::Ident(n, _), .. } if n.as_str() == name => Some(pattern),
        _ => None,
    })
}

/// `true` se o statement é o `let` que desfaz um parâmetro (não foi escrito por ninguém).
pub fn is_opening(s: &Stmt) -> bool {
    matches!(s, Stmt::LetPat { value: Expr::Ident(n, _), .. } if from_pattern(n))
}

fn join(f: &mut fmt::Formatter<'_>, ps: &[Pattern]) -> fmt::Result {
    for (i, p) in ps.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        write!(f, "{p}")?;
    }
    Ok(())
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Pattern::Int(n) => write!(f, "{n}"),
            Pattern::Str(s) => write!(f, "\"{}\"", crate::ast::escape_str(s)),
            Pattern::Bool(b) => write!(f, "{b}"),
            Pattern::Nil => f.write_str("nil"),
            Pattern::Wildcard => f.write_str("_"),
            Pattern::Binding(n) => f.write_str(n),
            Pattern::Ctor(n, ps) if ps.is_empty() => f.write_str(n),
            Pattern::Ctor(n, ps) => {
                write!(f, "{n}(")?;
                join(f, ps)?;
                f.write_str(")")
            }
            Pattern::Tuple(ps) => {
                f.write_str("(")?;
                join(f, ps)?;
                f.write_str(if ps.len() == 1 { ",)" } else { ")" })
            }
            Pattern::List { before, rest, after } => {
                f.write_str("[")?;
                join(f, before)?;
                if let Some(r) = rest {
                    f.write_str(if before.is_empty() { ".." } else { ", .." })?;
                    f.write_str(r.as_ref().map_or("", |n| n.as_str()))?;
                }
                if !after.is_empty() {
                    f.write_str(", ")?;
                    join(f, after)?;
                }
                f.write_str("]")
            }
            Pattern::Struct { name, fields, rest } => {
                write!(f, "{name} {{ ")?;
                for (i, (k, p)) in fields.iter().enumerate() {
                    f.write_str(if i > 0 { ", " } else { "" })?;
                    match p {
                        Pattern::Binding(n) if n.as_str() == k => f.write_str(k)?,
                        p => write!(f, "{k}: {p}")?,
                    }
                }
                if *rest {
                    f.write_str(if fields.is_empty() { ".." } else { ", .." })?;
                }
                f.write_str(" }")
            }
            Pattern::Or(ps) => {
                for (i, p) in ps.iter().enumerate() {
                    f.write_str(if i > 0 { " | " } else { "" })?;
                    write!(f, "{p}")?;
                }
                Ok(())
            }
        }
    }
}
