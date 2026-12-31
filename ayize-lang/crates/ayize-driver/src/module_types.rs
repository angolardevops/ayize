//! Os tipos dos módulos importados, para a análise estática (AEP-0066, fase 2).
//!
//! A análise vê um ficheiro. Quando ele nomeia `modulo.Tipo`, juntam-se ao programa as declarações desse módulo
//! com o nome qualificado, e as verificações que já existem (contratos, nomes, tipos) tratam-nas como as outras.
//! Só as declarações: o corpo de um método ia dar avisos sobre um ficheiro que não é este.

use ayize_parser::ast::{Contract, EnumDecl, Field, MethodSig, Param, Program, StructDecl, Type};
use ayize_parser::builtin_types::{PRIMITIVES, STDLIB_OBJECTS, STDLIB_STRUCTS};
use std::collections::HashSet;
use std::path::Path;

/// `prog` com os tipos que nomeia de outros módulos, e os nomes de que nada se sabe: o de um módulo que não se
/// conseguiu ler (quem o diz é a execução, E0426) e os enums, cujas variantes não passam para este módulo.
pub(crate) fn extend(prog: &Program, base: Option<&Path>) -> Option<(Program, Vec<String>)> {
    let used = ayize_sema::type_names::modules_named(prog);
    if used.is_empty() {
        return None;
    }
    let (mut out, mut opaque) = (prog.clone(), Vec::new());
    for imp in prog.imports.iter().filter(|i| used.contains(&i.binding)) {
        if ayize_parser::stdlib::stdlib().modules.contains_key(&imp.module) {
            continue;
        }
        match base.and_then(|b| ayize_interp::module_program(&imp.module, b)) {
            Some(m) => add(&mut out, &m, &imp.binding, &mut opaque),
            None => opaque.push(imp.binding.clone()),
        }
    }
    let known = |c: &String| !c.split_once('.').is_some_and(|(m, _)| opaque.iter().any(|o| o == m));
    for b in &mut out.impl_blocks {
        b.contract = b.contract.take().filter(known);
    }
    for t in &mut out.types {
        t.implements.retain(known);
    }
    let fns = out.functions.iter_mut().chain(out.types.iter_mut().flat_map(|t| &mut t.methods));
    let fns = fns.chain(out.impl_blocks.iter_mut().flat_map(|b| &mut b.methods));
    let params = fns.flat_map(|f| &mut f.type_params).chain(out.structs.iter_mut().flat_map(|s| &mut s.type_params));
    for p in params.chain(out.enums.iter_mut().flat_map(|e| &mut e.type_params)) {
        p.bounds.retain(known);
    }
    Some((out, opaque))
}

fn add(out: &mut Program, m: &Program, binding: &str, opaque: &mut Vec<String>) {
    let structs = m.structs.iter().map(|s| (&s.name, &s.fields));
    let structs: Vec<_> = structs.chain(m.types.iter().map(|t| (&t.name, &t.fields))).collect();
    let own: HashSet<&str> = structs
        .iter()
        .map(|(n, _)| n.as_str())
        .chain(m.contracts.iter().map(|c| c.name.as_str()))
        .chain(m.enums.iter().map(|e| e.name.as_str()))
        .collect();
    let seen = Seen { own, binding };
    let public = |n: &str| !n.starts_with('_');
    for (name, fields) in structs.iter().filter(|(n, _)| public(n)) {
        let fields = fields.iter().map(|f| Field { name: f.name.clone(), ty: f.ty.as_ref().map(|t| seen.ty(t)) });
        out.structs.push(StructDecl {
            name: format!("{binding}.{name}"),
            name_span: 0..0,
            type_params: Vec::new(),
            fields: fields.collect(),
            annotations: Vec::new(),
            doc: None,
        });
    }
    for c in m.contracts.iter().filter(|c| public(&c.name)) {
        let param = |p: &Param| Param { ty: p.ty.as_ref().map(|t| seen.ty(t)), ..p.clone() };
        let methods = c.methods.iter().map(|s| MethodSig {
            params: s.params.iter().map(param).collect(),
            ret: s.ret.as_ref().map(|t| seen.ty(t)),
            ..s.clone()
        });
        out.contracts.push(Contract { name: format!("{binding}.{}", c.name), methods: methods.collect(), ..c.clone() });
    }
    opaque.extend(m.enums.iter().filter(|e| public(&e.name)).map(|e: &EnumDecl| format!("{binding}.{}", e.name)));
}

/// Os tipos de um módulo vistos de quem o importa.
struct Seen<'a> {
    own: HashSet<&'a str>,
    binding: &'a str,
}

impl Seen<'_> {
    /// `None` para um parâmetro de tipo ou um tipo de um terceiro módulo.
    fn name(&self, n: &str) -> Option<String> {
        if self.own.contains(n) {
            return Some(format!("{}.{n}", self.binding));
        }
        [PRIMITIVES, STDLIB_OBJECTS, STDLIB_STRUCTS].iter().any(|k| k.contains(&n)).then(|| n.to_string())
    }

    fn ty(&self, t: &Type) -> Type {
        let b = |t: &Type| Box::new(self.ty(t));
        let all = |ts: &[Type]| ts.iter().map(|t| self.ty(t)).collect::<Vec<_>>();
        match t {
            Type::Named(n) => self.name(n).map_or(Type::Dyn, Type::Named),
            Type::Applied(n, ts) => self.name(n).map_or(Type::Dyn, |n| Type::Applied(n, all(ts))),
            Type::Tensor(..) | Type::Dyn => t.clone(),
            Type::Chan(t) => Type::Chan(b(t)),
            Type::List(t) => Type::List(b(t)),
            Type::Set(t) => Type::Set(b(t)),
            Type::Optional(t) => Type::Optional(b(t)),
            Type::Tuple(ts) => Type::Tuple(all(ts)),
            Type::Func(ps, r) => Type::Func(all(ps), r.as_deref().map(b)),
        }
    }
}
