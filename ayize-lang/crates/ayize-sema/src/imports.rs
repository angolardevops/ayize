//! Os tipos dos módulos importados (AEP-0075): o que `lib.X` nomeia, visto de quem escreve `import lib`.

use crate::diag::Diagnostic;
use ayize_lexer::Span;
use ayize_parser::ast::{Contract, EnumVariant, Field, Program};
use ayize_parser::builtin_types::{PRIMITIVES, STDLIB_OBJECTS, STDLIB_STRUCTS};
use ayize_parser::similar::closest;

/// Um módulo importado.
#[derive(Clone, Copy)]
pub enum Module<'a> {
    /// Da biblioteca: os tipos dela não têm prefixo.
    Library,
    /// Um ficheiro `.az`, já lido.
    File(&'a Program),
    /// Não foi lido (não existe, ou o texto analisado ainda não tem caminho): aceita-se tudo.
    Unread,
}

/// Os módulos que um ficheiro importa, pelo nome a que o `import` os ligou.
#[derive(Default)]
pub struct Imports<'a> {
    /// (nome ligado, nome do módulo, o módulo).
    pub modules: Vec<(&'a str, &'a str, Module<'a>)>,
}

/// O que `lib.X` nomeia.
pub enum Named<'a> {
    /// Um `struct` ou um `type`, com os campos.
    Struct(&'a [Field]),
    Enum,
    Contract(&'a Contract),
    Variant(&'a EnumVariant),
    Const,
}

impl<'a> Imports<'a> {
    fn module(&self, binding: &str) -> Option<Module<'a>> {
        self.modules.iter().rev().find(|(b, ..)| *b == binding).map(|(.., m)| *m)
    }

    /// O `X` de `lib.X`: `Ok(None)` se `lib` não foi lido, e o erro se `lib` não o tem.
    pub fn find(&self, path: &str, span: &Span) -> Result<Option<Named<'a>>, Diagnostic> {
        let (binding, name) = path.split_once('.').unwrap_or(("", path));
        let unknown = |msg: String, hint: String| Err(Diagnostic::error_span("E0617", msg, span).with_hint(hint));
        let prog = match self.module(binding) {
            None => {
                let hint = match self.modules.iter().find(|(_, m, _)| *m == binding) {
                    Some((b, ..)) => format!("the module `{binding}` is imported as `{b}`: write `{b}.{name}`"),
                    None => format!("`{binding}` must be the name of an `import`"),
                };
                return unknown(format!("unknown type `{path}`: `{binding}` is not an imported module"), hint);
            }
            Some(Module::Unread) => return Ok(None),
            Some(Module::Library) => {
                let known = [PRIMITIVES, STDLIB_OBJECTS, STDLIB_STRUCTS].iter().any(|ts| ts.contains(&name));
                let hint = match known {
                    true => format!("the library's types have no prefix: write `{name}`"),
                    false => "the library's types have no prefix".to_string(),
                };
                return unknown(format!("unknown type `{path}`"), hint);
            }
            Some(Module::File(prog)) => prog,
        };
        let found = declared(prog, name);
        if name.starts_with('_') && found.is_some() {
            return Err(Diagnostic::error_span("E0557", format!("`{path}` is private to module `{binding}`"), span)
                .with_hint("names that start with `_` are used only in the file that declares them"));
        }
        match found {
            Some(found) => Ok(Some(found)),
            None => {
                let hint = match closest(name, names(prog)) {
                    Some(near) => format!("did you mean `{binding}.{near}`?"),
                    None => format!("the module declares: {}", list(prog)),
                };
                unknown(format!("the module `{binding}` does not declare `{name}`"), hint)
            }
        }
    }

    /// O nome por que se escreve aqui a variante `name`, se um módulo importado a declara: `lib.Tom`.
    pub fn variant(&self, name: &str) -> Option<String> {
        self.modules.iter().find_map(|(b, _, m)| match m {
            Module::File(p) => public_variants(p).any(|v| v.name == name).then(|| format!("{b}.{name}")),
            _ => None,
        })
    }

    /// Se os métodos do contrato `path` têm todos de ser puros (`@file:pure` no módulo que o declara).
    pub fn all_pure(&self, path: &str) -> bool {
        let module = path.split_once('.').and_then(|(b, _)| self.module(b));
        matches!(module, Some(Module::File(p)) if p.file_pure.is_some())
    }
}

/// As variantes de um enum privado também o são: é assim que um módulo dá um valor opaco.
fn public_variants(p: &Program) -> impl Iterator<Item = &EnumVariant> {
    p.enums.iter().filter(|e| !e.name.starts_with('_')).flat_map(|e| &e.variants)
}

/// Um `struct` ganha a um `type` homónimo, e uma variante a um tipo, como ao correr.
fn declared<'a>(p: &'a Program, name: &str) -> Option<Named<'a>> {
    let variant = public_variants(p).find(|v| v.name == name).map(Named::Variant);
    variant
        .or_else(|| p.structs.iter().rfind(|s| s.name == name).map(|s| Named::Struct(&s.fields)))
        .or_else(|| p.types.iter().rfind(|t| t.name == name).map(|t| Named::Struct(&t.fields)))
        .or_else(|| p.enums.iter().any(|e| e.name == name).then_some(Named::Enum))
        .or_else(|| p.contracts.iter().find(|c| c.name == name).map(Named::Contract))
        .or_else(|| p.consts.iter().any(|c| c.name == name).then_some(Named::Const))
}

fn names(p: &Program) -> impl Iterator<Item = &str> {
    let types = p.structs.iter().map(|s| &s.name).chain(p.types.iter().map(|t| &t.name));
    let others = p.enums.iter().map(|e| &e.name).chain(p.contracts.iter().map(|c| &c.name));
    types.chain(others).chain(public_variants(p).map(|v| &v.name)).map(String::as_str).filter(|n| !n.starts_with('_'))
}

fn list(p: &Program) -> String {
    let all: Vec<&str> = names(p).take(8).collect();
    if all.is_empty() { "no public type".to_string() } else { all.join(", ") }
}
