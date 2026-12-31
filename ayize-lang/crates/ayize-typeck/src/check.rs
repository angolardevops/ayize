//! Verificação de tipos das expressões, sobre a AST do `ayize-parser`.

use crate::infer::{Infer, TypeError};
use ayize_decimal::Decimal;
use crate::ty::{display_ty, NumKind, Ty};
use crate::infer::{LambdaBody, LambdaRet};
use ayize_parser::ast::{BinOp, Block, CallArg, Expr, InterpPart, LambdaTypes, LocalFn, Pattern, Spanned, Stmt, Type, UnOp};
use ayize_parser::builtin_types::{STDLIB_OBJECTS, STDLIB_STRUCTS};
use ayize_parser::builtin_types::is_secret;
use ayize_parser::name::Name;
use ayize_parser::num::{self, IntArg};
use ayize_parser::stdlib::{stdlib, Sig};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

/// Converte uma anotação de tipo da sintaxe (`ast::Type`) no tipo interno (`Ty`).
/// Os nomes primitivos conhecidos viram tipos concretos; o resto fica `Named`.
pub fn ty_of_annotation(t: &Type) -> Ty {
    match t {
        // As chaves de um mapa são sempre strings.
        Type::Applied(n, args) if matches!(n.as_str(), "map" | "dict") && args.len() == 2 => {
            Ty::Dict(Box::new(Ty::Str), Box::new(ty_of_annotation(&args[1])))
        }
        // Genéricos apagados: os argumentos (`Result<int, string>`) não entram.
        Type::Applied(n, _) => ty_of_annotation(&Type::Named(n.clone())),
        Type::Named(n) => match n.as_str() {
            "int" => Ty::Int,
            "float" => Ty::Float,
            "bool" => Ty::Bool,
            "string" | "str" => Ty::Str,
            "char" => Ty::Char,
            "map" | "dict" => Ty::Dict(Box::new(Ty::Str), Box::new(Ty::Dyn)),
            "any" | "tuple" | "function" => Ty::Dyn,
            num::DECIMAL => Ty::Decimal,
            _ => NumKind::from_name(n).map_or_else(|| Ty::Named(n.clone()), Ty::Num),
        },
        Type::Tensor(inner, shape) => {
            // Dentro de um tensor, `f32` é o dtype: o que sai de lá é um `float`.
            let elem = match ty_of_annotation(inner) {
                Ty::Num(k) => Ty::Named(k.name().into()),
                t => t,
            };
            Ty::Tensor(Box::new(elem), shape.clone())
        }
        Type::Chan(inner) => Ty::Chan(Box::new(ty_of_annotation(inner))),
        Type::List(inner) => Ty::List(Box::new(ty_of_annotation(inner))),
        Type::Set(inner) => Ty::Set(Box::new(ty_of_annotation(inner))),
        Type::Tuple(ts) => Ty::Tuple(ts.iter().map(ty_of_annotation).collect()),
        Type::Func(ps, r) => Ty::Func(
            ps.iter().map(ty_of_annotation).collect(),
            Box::new(r.as_deref().map_or(Ty::Tuple(vec![]), ty_of_annotation)),
        ),
        Type::Optional(inner) => Ty::Optional(Box::new(ty_of_annotation(inner))),
        Type::Dyn => Ty::Dyn,
    }
}

/// Uma tabela com todos os nomes do programa (`shared`) e o que cada escopo muda nela
/// (`local`; `None` = nome tirado). Copiar um escopo só copia o que ele mudou.
struct Layered<V> {
    shared: Rc<HashMap<String, V>>,
    local: HashMap<String, Option<V>>,
}

impl<V> Default for Layered<V> {
    fn default() -> Self {
        Self { shared: Rc::default(), local: HashMap::new() }
    }
}

impl<V: Clone> Clone for Layered<V> {
    fn clone(&self) -> Self {
        Self { shared: Rc::clone(&self.shared), local: self.local.clone() }
    }
}

impl<V: Clone> Layered<V> {
    fn get(&self, name: &str) -> Option<&V> {
        match self.local.get(name) {
            Some(changed) => changed.as_ref(),
            None => self.shared.get(name),
        }
    }
    fn insert(&mut self, name: &str, v: V) {
        self.local.insert(name.into(), Some(v));
    }
    fn remove(&mut self, name: &str) {
        if self.shared.contains_key(name) {
            self.local.insert(name.into(), None);
        } else {
            self.local.remove(name);
        }
    }
    /// Passa o que há em `local` para `shared`.
    fn share(&mut self) {
        let shared = Rc::make_mut(&mut self.shared);
        for (name, v) in self.local.drain() {
            match v {
                Some(v) => shared.insert(name, v),
                None => shared.remove(&name),
            };
        }
    }
}

/// O ambiente de tipos: nome → tipo (escopo simples).
///
/// Cada função e cada bloco têm uma cópia. As tabelas do programa inteiro são partilhadas
/// entre elas (ver [`TypeEnv::share_globals`]): copiá-las por bloco fazia o `check` crescer
/// com o quadrado do tamanho do ficheiro (35 s em 64 mil linhas).
#[derive(Default, Clone)]
pub struct TypeEnv {
    vars: Layered<Ty>,
    /// Assinaturas anotadas das funções de topo: `nome → (tipos dos params, retorno)`.
    /// Só alimentam a verificação CONSERVADORA de primitivos em chamadas diretas
    /// `f(args)` (ver [`prim_conflict`]); um nome local que sombreia a função sai daqui.
    fns: Layered<FnSig>,
    /// Propagação local (AEP-0039 F1): os `let` cujo tipo veio do valor (não de uma
    /// anotação). Os diagnósticos que o runtime NÃO garante como falha (`==` entre
    /// tipos diferentes dá `false`) não se apoiam nestes tipos.
    propagated: HashSet<String>,
    /// Nomes ligados dentro da função corrente (parâmetros, `let`, `for`, padrões…):
    /// sombreiam os construtores de enum homónimos.
    locals: HashSet<String>,
    /// Structs/types/enums declarados no programa: o runtime verifica estas anotações
    /// (E0554/E0555/E0556), por isso um `Named` destes é um tipo fiável.
    nominal: Rc<HashSet<String>>,
    /// Variante de enum → (enum, tipos declarados dos campos). Só variantes sem
    /// ambiguidade. Os tipos dos campos não são verificados pelo runtime (W0026).
    ctors: Rc<HashMap<String, (String, Vec<Ty>)>>,
    /// `let mut` com tipo conhecido → esse tipo (alimenta o W0024).
    mut_decl: HashMap<String, Ty>,
    /// Enums declarados → as suas variantes `(nome, nº de campos)`, pela ordem da
    /// declaração (exaustividade de `match`, AEP-0039 F2).
    enums: Rc<HashMap<String, Vec<(String, usize)>>>,
    /// Os módulos da biblioteca importados: o nome a que cada um ficou ligado → o módulo.
    modules: Rc<HashMap<String, String>>,
    /// Os nomes que o programa declara no topo: escondem os da biblioteca.
    declared: Rc<HashSet<String>>,
    /// Structs declarados → campos, propriedades e métodos (AEP-0043 F1).
    structs: Rc<HashMap<String, StructInfo>>,
    /// Modo "soft" (AEP-0039 F3): o `T` de um `Result<T, E>` anotado e as variáveis
    /// ligadas a ele (`let x = f()?`) só existem neste modo. O runtime não verifica o
    /// interior de um `Result`, por isso um diagnóstico que dependa deles é aviso (W0026).
    soft: Cell<bool>,
    /// `u8`, `int`…: os tipos que se chamam para converter, menos os que o programa redefine.
    conversions: Rc<HashSet<&'static str>>,
    /// Contratos e parâmetros de tipo que têm métodos: vários tipos os satisfazem, por isso nunca entram em
    /// conflito com nenhum. Só a verificação de pureza os define (AEP-0058).
    open: Rc<HashSet<String>>,
    /// Acreditar também nos tipos que o runtime não garante (`?T` conta como `T`, o interior de um tensor, o
    /// resultado de qualquer lambda). Serve à pureza, onde não saber um tipo é que é o erro.
    trusting: bool,
    /// Os tipos dos lambdas já calculados, e em qual deles se está. PORQUÊ: cada chamada olha para um lambda
    /// várias vezes, e um lambda dentro de outro custava uma potência da profundidade.
    memo: Rc<RefCell<HashMap<LambdaKey, (usize, Ty)>>>,
    within: usize,
    soft_vars: HashMap<String, Ty>,
}

/// Assinatura anotada de uma função de topo. Em `params`/`ret`, um parâmetro de tipo
/// aparece como `Ty::Named("T")`, e o seu nome está em `generics` com os bounds.
#[derive(Clone, Debug, Default)]
pub struct FnSig {
    pub params: Vec<Option<Ty>>,
    pub ret: Option<Ty>,
    /// `(nome, tem bounds?)` dos parâmetros de tipo (`fn f<T: Show, U>` → T com, U sem).
    pub generics: Vec<(String, bool)>,
    /// `-> Result<T, E>`: os tipos `T` e `E` anotados (não verificados pelo runtime).
    pub ret_result: Option<(Ty, Ty)>,
}

impl FnSig {
    pub(crate) fn map_types(&self, f: &dyn Fn(&Ty) -> Ty) -> FnSig {
        FnSig {
            params: self.params.iter().map(|t| t.as_ref().map(f)).collect(),
            ret: self.ret.as_ref().map(f),
            generics: self.generics.clone(),
            ret_result: self.ret_result.as_ref().map(|(t, e)| (f(t), f(e))),
        }
    }

    /// O tipo da função como valor. O que não está anotado é `dyn`, e os parâmetros de tipo também.
    fn as_value(&self) -> Ty {
        let tps: Vec<String> = self.generics.iter().map(|(g, _)| g.clone()).collect();
        let ty = |t: &Option<Ty>| t.as_ref().map_or(Ty::Dyn, |t| erase_generics(t, &tps));
        Ty::Func(self.params.iter().map(ty).collect(), Box::new(ty(&self.ret)))
    }
}

/// O que o typeck sabe de um struct declarado. Os parâmetros de tipo estão apagados.
#[derive(Clone, Debug, Default)]
pub struct StructInfo {
    pub fields: Vec<(String, Ty)>,
    /// Propriedades (`@property`): lêem-se como campos, mas o tipo é o do getter.
    pub props: HashMap<String, Ty>,
    /// Métodos normais, sem o `self`.
    pub methods: HashMap<String, FnSig>,
}

/// Um lambda, os tipos dos seus parâmetros, e o lambda (já com tipos) onde está escrito.
type LambdaKey = (*const Block, Vec<Ty>, usize);

impl StructInfo {
    pub(crate) fn map_types(&self, f: &dyn Fn(&Ty) -> Ty) -> StructInfo {
        StructInfo {
            fields: self.fields.iter().map(|(n, t)| (n.clone(), f(t))).collect(),
            props: self.props.iter().map(|(n, t)| (n.clone(), f(t))).collect(),
            methods: self.methods.iter().map(|(n, s)| (n.clone(), s.map_types(f))).collect(),
        }
    }
}

/// Troca os parâmetros de tipo `tps` por `Dyn` (o corpo de uma função genérica vê `T`
/// como gradual: os tipos são apagados, não há monomorfização).
pub fn erase_generics(t: &Ty, tps: &[String]) -> Ty {
    if tps.is_empty() {
        return t.clone();
    }
    let e = |x: &Ty| Box::new(erase_generics(x, tps));
    match t {
        Ty::Named(n) if tps.iter().any(|tp| tp == n) => Ty::Dyn,
        Ty::Tensor(x, d) => Ty::Tensor(e(x), d.clone()),
        Ty::Chan(x) => Ty::Chan(e(x)),
        Ty::List(x) => Ty::List(e(x)),
        Ty::Set(x) => Ty::Set(e(x)),
        Ty::Optional(x) => Ty::Optional(e(x)),
        Ty::Dict(k, v) => Ty::Dict(e(k), e(v)),
        Ty::Result(a, b) => Ty::Result(e(a), e(b)),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| erase_generics(x, tps)).collect()),
        Ty::Func(ps, r) => Ty::Func(ps.iter().map(|x| erase_generics(x, tps)).collect(), e(r)),
        other => other.clone(),
    }
}

/// Um primitivo concreto (o que a ligação conservadora de `T` aceita fixar).
fn concrete_prim(t: &Ty) -> bool {
    matches!(t, Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Char | Ty::Num(_) | Ty::Decimal)
}

/// Liga os parâmetros de tipo de `pat` (a anotação do parâmetro) ao tipo `found` do
/// argumento, de forma CONSERVADORA: só primitivos concretos fixam um `T`, e só um
/// primitivo concreto diferente o contradiz (`int` e `float` combinam em `float`, como
/// o alargamento do runtime). Tudo o resto (dyn, structs, variáveis livres) passa.
/// `Err((T, ligado, encontrado))` no conflito.
fn bind_generics(
    pat: &Ty,
    found: &Ty,
    generics: &[(String, bool)],
    bound: &mut HashMap<String, Ty>,
) -> Result<(), (String, Ty, Ty)> {
    match (pat, found) {
        (Ty::Named(n), f) if generics.iter().any(|(g, _)| g == n) => {
            if !concrete_prim(f) {
                return Ok(());
            }
            match bound.get(n).cloned() {
                None => {
                    bound.insert(n.clone(), f.clone());
                }
                Some(b) if b == *f => {}
                Some(Ty::Int) if *f == Ty::Float => {
                    bound.insert(n.clone(), Ty::Float);
                }
                Some(Ty::Float) if *f == Ty::Int => {}
                Some(b) => return Err((n.clone(), b, f.clone())),
            }
            Ok(())
        }
        (Ty::List(p), Ty::List(f)) | (Ty::Optional(p), Ty::Optional(f)) | (Ty::Chan(p), Ty::Chan(f)) => {
            bind_generics(p, f, generics, bound)
        }
        (Ty::Tuple(ps), Ty::Tuple(fs)) if ps.len() == fs.len() => {
            ps.iter().zip(fs).try_for_each(|(p, f)| bind_generics(p, f, generics, bound))
        }
        _ => Ok(()),
    }
}

/// O retorno de uma chamada genérica com os `T` já ligados substituídos; `T` por ligar
/// fica `Dyn`.
fn instantiate(t: &Ty, bound: &HashMap<String, Ty>) -> Ty {
    match t {
        Ty::Named(n) => bound.get(n).cloned().unwrap_or(Ty::Dyn),
        Ty::List(x) => Ty::List(Box::new(instantiate(x, bound))),
        Ty::Optional(x) => Ty::Optional(Box::new(instantiate(x, bound))),
        Ty::Set(x) => Ty::Set(Box::new(instantiate(x, bound))),
        Ty::Dict(k, v) => Ty::Dict(k.clone(), Box::new(instantiate(v, bound))),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| instantiate(x, bound)).collect()),
        Ty::Func(ps, r) => {
            Ty::Func(ps.iter().map(|x| instantiate(x, bound)).collect(), Box::new(instantiate(r, bound)))
        }
        other => other.clone(),
    }
}

impl TypeEnv {
    pub fn new() -> Self {
        Self::default()
    }
    /// Depois de definidos os nomes do programa: as cópias deste ambiente passam a
    /// partilhá-los.
    pub fn share_globals(&mut self) {
        self.vars.share();
        self.fns.share();
    }
    pub fn set_conversions(&mut self, names: HashSet<&'static str>) {
        self.conversions = Rc::new(names);
    }
    /// O tipo que `name(x)` devolve, se `name` é um tipo numérico não sombreado.
    pub fn conversion(&self, name: &str) -> Option<Ty> {
        if self.locals.contains(name) || !self.conversions.contains(name) {
            return None;
        }
        Some(ty_of_annotation(&Type::Named(num::canonical(name).into())))
    }
    /// Os módulos da biblioteca que o programa importa, e os nomes que ele próprio declara.
    pub fn set_library(&mut self, modules: HashMap<String, String>, declared: HashSet<String>) {
        self.modules = Rc::new(modules);
        self.declared = Rc::new(declared);
    }
    /// O módulo da biblioteca a que `name` está ligado.
    pub fn module(&self, name: &str) -> Option<&str> {
        if self.locals.contains(name) {
            return None;
        }
        self.modules.get(name).map(String::as_str)
    }
    pub fn is_declared(&self, name: &str) -> bool {
        self.declared.contains(name)
    }
    /// `true` se `name` é um objecto ou struct da biblioteca (`Frame`, `ShellResult`).
    pub fn is_native(&self, name: &str) -> bool {
        (STDLIB_OBJECTS.contains(&name) || STDLIB_STRUCTS.contains(&name)) && !self.is_declared(name)
    }
    /// `true` se `name` é um struct da biblioteca que se escreve num programa, e ele não o tapa.
    pub fn is_library_struct(&self, name: &str) -> bool {
        ayize_parser::model::literal_fields(name).is_some() && !self.is_declared(name)
    }
    /// As assinaturas da função global `name`, se nada no programa a esconde.
    pub fn builtin(&self, name: &str) -> Option<&'static [Sig]> {
        if self.locals.contains(name) || self.is_declared(name) || self.modules.contains_key(name) {
            return None;
        }
        stdlib().modules.get("builtins")?.fns.get(name).map(Vec::as_slice)
    }
    pub fn define(&mut self, name: &str, ty: Ty) {
        self.vars.insert(name, ty);
    }
    pub fn lookup(&self, name: &str) -> Option<Ty> {
        if self.soft.get() {
            if let Some(t) = self.soft_vars.get(name) {
                return Some(t.clone());
            }
        }
        self.vars.get(name).cloned()
    }
    /// Corre `f` com este ambiente em modo "soft" (ver `soft`), sem o copiar: o
    /// ambiente leva todos os nomes do programa, e uma cópia por statement com `?`
    /// custava 4× no `check` de um ficheiro grande.
    pub fn in_soft<R>(&self, f: impl FnOnce(&TypeEnv) -> R) -> R {
        let prev = self.soft.replace(true);
        let r = f(self);
        self.soft.set(prev);
        r
    }
    /// `true` em modo "soft".
    pub fn is_soft(&self) -> bool {
        self.soft.get()
    }
    /// Liga `name` a um tipo que só vale em modo "soft" (`let x = f()?`).
    pub fn bind_soft(&mut self, name: &str, ty: Ty) {
        self.bind_dyn(name);
        self.soft_vars.insert(name.into(), ty);
    }
    /// `true` se `t` é o `Result` embutido (e não um struct do utilizador com esse nome).
    pub fn is_result(&self, t: &Ty) -> bool {
        matches!(t, Ty::Named(n) if n == "Result" && !self.nominal.contains(n))
    }
    /// A assinatura de `e`, se for uma chamada directa a uma função com `-> Result<T, E>`.
    fn result_call(&self, e: &Expr) -> Option<&FnSig> {
        let Expr::Call { callee, .. } = e else { return None };
        let Expr::Ident(n, _) = callee.as_ref() else { return None };
        self.fn_sig(n).filter(|s| s.ret_result.is_some() && s.generics.is_empty())
    }
    /// `true` se `e` usa informação que só o modo "soft" tem: um `?` sobre uma chamada
    /// com `-> Result<T, E>`, ou uma variável ligada a um (não entra em blocos).
    pub fn has_soft(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(n, _) => self.soft_vars.contains_key(n.as_str()),
            Expr::Try { expr } => self.result_call(expr).is_some() || self.has_soft(expr),
            Expr::Unary { expr, .. } | Expr::Field { base: expr, .. } => self.has_soft(expr),
            Expr::Binary { left, right, .. } | Expr::Index { base: left, index: right } => {
                self.has_soft(left) || self.has_soft(right)
            }
            Expr::Slice { base, start, end, .. } => {
                self.has_soft(base) || [start, end].into_iter().flatten().any(|e| self.has_soft(e))
            }
            Expr::MultiIndex { base, items } => {
                self.has_soft(base) || items.iter().flat_map(|s| s.exprs()).any(|e| self.has_soft(e))
            }
            Expr::Call { callee, args } => self.has_soft(callee) || args.iter().any(|a| self.has_soft(a.expr())),
            Expr::List(xs) | Expr::Tuple(xs) => xs.iter().any(|x| self.has_soft(x)),
            _ => false,
        }
    }
    /// Regista a assinatura anotada de uma função de topo.
    pub fn define_fn(&mut self, name: &str, params: Vec<Option<Ty>>, ret: Option<Ty>) {
        self.fns.insert(name, FnSig { params, ret, generics: Vec::new(), ret_result: None });
    }
    /// Regista os `T`/`E` de um `-> Result<T, E>` de uma função de topo.
    pub fn set_ret_result(&mut self, name: &str, ok: Ty, err: Ty) {
        if let Some(mut sig) = self.fns.get(name).cloned() {
            sig.ret_result = Some((ok, err));
            self.fns.insert(name, sig);
        }
    }
    /// Regista a assinatura de uma função GENÉRICA (`generics` = os seus `T`).
    pub fn define_generic_fn(&mut self, name: &str, sig: FnSig) {
        self.fns.insert(name, sig);
    }
    /// Um nome local (parâmetro, `let`) sombreia a função de topo homónima.
    pub fn shadow_fn(&mut self, name: &str) {
        self.fns.remove(name);
    }
    pub fn fn_sig(&self, name: &str) -> Option<&FnSig> {
        self.fns.get(name)
    }
    /// O tipo do nome de uma função usado como valor: `xs.map(dobro)`. O que não está anotado é `dyn`, e os
    /// parâmetros de tipo também. Os campos de uma variante de enum ficam `dyn` porque o runtime não os
    /// verifica (W0026).
    pub fn func_value(&self, name: &str) -> Option<Ty> {
        if self.locals.contains(name) {
            return None;
        }
        if let Some(sig) = self.fn_sig(name) {
            return Some(sig.as_value());
        }
        match self.ctor_fields(name) {
            Some((e, fields)) if !fields.is_empty() => {
                Some(Ty::Func(vec![Ty::Dyn; fields.len()], Box::new(Ty::Named(e.to_string()))))
            }
            Some(_) => None,
            None if matches!(name, "Ok" | "Err") => {
                let r = Ty::Result(Box::new(Ty::Dyn), Box::new(Ty::Dyn));
                Some(Ty::Func(vec![Ty::Dyn], Box::new(r)))
            }
            None => None,
        }
    }
    /// Regista um tipo nominal declarado (struct, `type` ou enum).
    pub fn define_nominal(&mut self, name: &str) {
        Rc::make_mut(&mut self.nominal).insert(name.into());
    }
    /// Regista uma variante de enum com os tipos declarados dos seus campos.
    pub fn define_ctor(&mut self, variant: &str, enum_name: &str, fields: Vec<Ty>) {
        Rc::make_mut(&mut self.ctors).insert(variant.into(), (enum_name.into(), fields));
    }
    /// Regista um enum declarado e as suas variantes (exaustividade de `match`).
    pub fn define_enum(&mut self, name: &str, variants: Vec<(String, usize)>) {
        Rc::make_mut(&mut self.nominal).insert(name.into());
        Rc::make_mut(&mut self.enums).insert(name.into(), variants);
    }
    /// Regista os campos e métodos de um struct declarado.
    pub fn define_struct(&mut self, name: &str, info: StructInfo) {
        Rc::make_mut(&mut self.structs).insert(name.into(), info);
    }
    /// Regista um contrato, ou um parâmetro de tipo, com os métodos que garante.
    pub(crate) fn define_open(&mut self, name: &str, info: StructInfo) {
        self.define_nominal(name);
        self.define_struct(name, info);
        Rc::make_mut(&mut self.open).insert(name.into());
    }
    pub(crate) fn trusts_all(&self) -> bool {
        self.trusting
    }
    pub(crate) fn trust_all(&mut self) {
        self.trusting = true;
    }
    /// Esquece os tipos dos lambdas: mudou o que se sabe de uma variável que eles podem ler.
    pub(crate) fn forget_lambdas(&mut self) {
        self.memo = Rc::default();
        self.within = 0;
    }
    /// `t`, ou o `T` de `?T` se se acredita em tudo.
    pub(crate) fn peel<'t>(&self, t: &'t Ty) -> &'t Ty {
        match t {
            Ty::Optional(inner) if self.trusting => self.peel(inner),
            t => t,
        }
    }
    pub(crate) fn is_open(&self, name: &str) -> bool {
        self.open.contains(name)
    }
    /// A declaração de `t`, se for um struct deste módulo.
    pub fn struct_of(&self, t: &Ty) -> Option<(&str, &StructInfo)> {
        match t {
            Ty::Named(n) if self.nominal.contains(n) => {
                self.structs.get_key_value(n).map(|(k, v)| (k.as_str(), v))
            }
            _ => None,
        }
    }
    /// O tipo de `Tipo.metodo` como valor, se `base` for o nome de um struct que tem esse método.
    pub(crate) fn type_method(&self, base: &Expr, name: &str) -> Option<Ty> {
        let Expr::Ident(n, _) = base else { return None };
        if self.locals.contains(n.as_str()) || self.fn_sig(n).is_some() {
            return None;
        }
        let me = Ty::Named(n.to_string());
        let (_, info) = self.struct_of(&me)?;
        let Ty::Func(mut ps, r) = info.methods.get(name)?.as_value() else { return None };
        ps.insert(0, me);
        Some(Ty::Func(ps, r))
    }
    /// `true` se o tipo da variável `name` veio do valor, e não de uma anotação.
    pub fn is_propagated(&self, name: &str) -> bool {
        self.propagated.contains(name)
    }
    /// Se `t` é um enum declarado: o seu nome e as variantes `(nome, nº de campos)`.
    pub fn enum_of(&self, t: &Ty) -> Option<(&str, &[(String, usize)])> {
        match t {
            Ty::Named(n) => self.enums.get_key_value(n).map(|(k, v)| (k.as_str(), v.as_slice())),
            _ => None,
        }
    }
    /// Os tipos dos campos da variante `v` do enum `e` (`Dyn` se não se conhecem).
    pub fn variant_fields(&self, e: &str, v: &str, arity: usize) -> Vec<Ty> {
        match self.ctors.get(v) {
            Some((n, fs)) if n == e && fs.len() == arity => fs.clone(),
            _ => vec![Ty::Dyn; arity],
        }
    }
    /// `true` se `t` é um struct/enum declarado (um tipo que o runtime verifica).
    pub fn is_nominal(&self, t: &Ty) -> bool {
        matches!(t, Ty::Named(n) if self.nominal.contains(n))
    }
    /// O enum da variante `name`, se é um construtor (não sombreado por um local) com
    /// `arity` campos.
    fn ctor(&self, name: &str, arity: usize) -> Option<&str> {
        if self.locals.contains(name) {
            return None;
        }
        match self.ctors.get(name) {
            Some((e, f)) if f.len() == arity => Some(e),
            _ => None,
        }
    }
    /// O enum e os tipos dos campos da variante `name` (qualquer aridade), se é um
    /// construtor não sombreado por um local.
    fn ctor_fields(&self, name: &str) -> Option<(&str, &[Ty])> {
        if self.locals.contains(name) {
            return None;
        }
        self.ctors.get(name).map(|(e, f)| (e.as_str(), f.as_slice()))
    }
    /// Uma ligação local sem tipo conhecido (`Dyn`): sombreia o que houver por fora.
    pub fn bind_dyn(&mut self, name: &str) {
        self.shadow_fn(name);
        self.locals.insert(name.into());
        self.propagated.remove(name);
        self.mut_decl.remove(name);
        self.soft_vars.remove(name);
        self.vars.insert(name, Ty::Dyn);
    }
    /// Uma ligação local com o tipo `ty` de uma anotação (não propagado).
    pub fn bind_annotated(&mut self, name: &str, ty: Ty) {
        self.bind_dyn(name);
        self.vars.insert(name, ty);
    }
    /// Uma ligação local com o tipo `ty` propagado do valor (AEP-0039 F1).
    pub fn bind_propagated(&mut self, name: &str, ty: Ty) {
        self.bind_dyn(name);
        self.vars.insert(name, ty);
        self.propagated.insert(name.into());
    }
    /// Regista o tipo conhecido de um `let mut` (para o W0024).
    pub fn declare_mut(&mut self, name: &str, ty: Ty) {
        self.mut_decl.insert(name.into(), ty);
    }
    /// O tipo conhecido do `let mut` `name`, se houver.
    pub fn mut_type(&self, name: &str) -> Option<&Ty> {
        self.mut_decl.get(name)
    }
    /// `true` se `e` usa informação que só a propagação local dá (um `let` propagado,
    /// um construtor, uma string interpolada, uma chamada com retorno nominal). Os
    /// diagnósticos que o runtime não garante como falha não disparam sobre isto.
    pub fn uses_new_info(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(n, _) => {
                self.propagated.contains(n.as_str()) || self.ctor(n, 0).is_some() || self.func_value(n).is_some()
            }
            Expr::StructLit { name, .. } => self.nominal.contains(name),
            Expr::Interp(_)
            | Expr::List(_)
            | Expr::SetLit(_)
            | Expr::Tuple(_)
            | Expr::Map(_)
            | Expr::ListComp { .. }
            | Expr::Range { .. }
            | Expr::Lambda { .. }
            | Expr::Index { .. }
            | Expr::Slice { .. }
            | Expr::MultiIndex { .. }
            | Expr::Field { .. } => true,
            Expr::Call { callee, .. } if matches!(callee.as_ref(), Expr::Field { .. }) => true,
            Expr::Call { callee, args } => {
                if let Expr::Ident(n, _) = callee.as_ref() {
                    if self.fn_sig(n).is_none() && self.ctor(n, args.len()).is_some() {
                        return true;
                    }
                    if let Some(FnSig { ret: Some(r), .. }) = self.fn_sig(n) {
                        return self.is_nominal(r) || self.is_result(r);
                    }
                }
                false
            }
            Expr::Unary { expr, .. } | Expr::Try { expr } => self.uses_new_info(expr),
            Expr::Binary { left, right, .. } => self.uses_new_info(left) || self.uses_new_info(right),
            _ => false,
        }
    }
    /// `true` se `e` nomeia um módulo da biblioteca.
    fn in_module(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(n, _) => self.module(n).is_some(),
            Expr::Field { base, .. } => self.in_module(base),
            _ => false,
        }
    }
    /// `true` se o tipo de `e` é conhecido no sentido do AEP-0039 F1: um literal, uma
    /// chamada a uma função com retorno anotado (genérica incluída), um construtor de
    /// struct ou enum, um `let` já propagado, ou um operador sobre operandos conhecidos.
    pub fn is_known_expr(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_)
            | Expr::Big(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Bytes(_)
            | Expr::Bool(_)
            | Expr::Interp(_) => true,
            Expr::Ident(n, _) => {
                self.ctor(n, 0).is_some()
                    || self.func_value(n).is_some()
                    || (self.locals.contains(n.as_str()) && self.vars.get(n).is_some_and(|t| *t != Ty::Dyn))
                    || (self.soft.get() && self.soft_vars.contains_key(n.as_str()))
            }
            // `f()?` com `-> Result<T, E>`: o `T`, só em modo "soft".
            Expr::Try { expr } => match self.result_call(expr) {
                Some(_) => self.soft.get(),
                None => self.is_known_expr(expr),
            },
            Expr::StructLit { name, .. } => self.nominal.contains(name),
            Expr::List(_)
            | Expr::SetLit(_)
            | Expr::Tuple(_)
            | Expr::Map(_)
            | Expr::ListComp { .. }
            | Expr::Range { .. }
            | Expr::Lambda { .. } => true,
            Expr::Field { base, name } if self.type_method(base, name).is_some() => true,
            Expr::Index { base, .. }
            | Expr::Slice { base, .. }
            | Expr::MultiIndex { base, .. }
            | Expr::Field { base, .. } => {
                self.is_known_expr(base) || self.in_module(base)
            }
            Expr::Call { callee, args } => match callee.as_ref() {
                Expr::Field { base, .. } => self.is_known_expr(base) || self.in_module(base),
                Expr::Ident(n, _) => match self.fn_sig(n) {
                    Some(sig) => sig.ret.is_some(),
                    None => self.ctor(n, args.len()).is_some() || self.conversion(n).is_some() || self.builtin(n).is_some(),
                },
                _ => false,
            },
            Expr::Unary { expr, .. } => self.is_known_expr(expr),
            Expr::Binary { op, left, right } => {
                !matches!(op, BinOp::Pipe | BinOp::In)
                    && self.is_known_expr(left)
                    && self.is_known_expr(right)
            }
            _ => false,
        }
    }
}

/// Um tipo que a propagação local (AEP-0039 F1) aceita dar a uma variável: um
/// primitivo, um struct/enum declarado, ou um contentor (AEP-0043 F1). Tensores e
/// opcionais ficam `Dyn` (um opcional precisa de estreitamento em `if x != nil`).
pub fn propagable(t: &Ty, env: &TypeEnv) -> bool {
    let trusted = env.trusting && matches!(t, Ty::Tensor(..) | Ty::Chan(_) | Ty::Named(_)) && !env.is_result(t);
    (trusted || solid(t, env)) && *t != Ty::Tuple(vec![])
}

/// Um tipo que o runtime distingue de todos os outros tipos sólidos.
pub(crate) fn solid(t: &Ty, env: &TypeEnv) -> bool {
    match t {
        Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Char | Ty::Num(_) | Ty::Decimal => true,
        Ty::List(_) | Ty::Set(_) | Ty::Dict(..) | Ty::Tuple(_) | Ty::Func(..) | Ty::Result(..) => true,
        Ty::Named(n) => n == "bytes" || env.is_nominal(t) || env.is_native(n),
        _ => false,
    }
}

/// `true` se tudo o que tem o tipo `now` é também do tipo `was`.
pub(crate) fn covers(was: &Ty, now: &Ty) -> bool {
    match (was, now) {
        (Ty::Dyn | Ty::Var(_), _) => true,
        (Ty::List(a), Ty::List(b)) | (Ty::Set(a), Ty::Set(b)) | (Ty::Chan(a), Ty::Chan(b)) => covers(a, b),
        (Ty::Optional(a), Ty::Optional(b)) => covers(a, b),
        (Ty::Optional(a), b) => covers(a, b),
        (Ty::Dict(k, v), Ty::Dict(l, w)) | (Ty::Result(k, v), Ty::Result(l, w)) => covers(k, l) && covers(v, w),
        (Ty::Tuple(a), Ty::Tuple(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| covers(a, b)),
        (Ty::Func(_, a), Ty::Func(_, b)) => covers(a, b),
        (a, b) => a == b,
    }
}

/// O tipo mais preciso que cobre os dois.
pub(crate) fn join(a: &Ty, b: &Ty) -> Ty {
    let j = |a: &Ty, b: &Ty| Box::new(join(a, b));
    match (a, b) {
        (a, b) if a == b => a.clone(),
        (Ty::List(a), Ty::List(b)) => Ty::List(j(a, b)),
        (Ty::Set(a), Ty::Set(b)) => Ty::Set(j(a, b)),
        (Ty::Dict(k, v), Ty::Dict(l, w)) => Ty::Dict(j(k, l), j(v, w)),
        (Ty::Result(k, v), Ty::Result(l, w)) => Ty::Result(j(k, l), j(v, w)),
        (Ty::Tuple(a), Ty::Tuple(b)) if a.len() == b.len() => Ty::Tuple(a.iter().zip(b).map(|(a, b)| join(a, b)).collect()),
        _ => Ty::Dyn,
    }
}

/// O tipo `t` se for propagável; senão `Dyn`. Aplica-se ao que se lê de dentro de um valor
/// (campo, elemento, retorno).
pub(crate) fn reliable(t: &Ty, env: &TypeEnv) -> Ty {
    let t = env.peel(t);
    if propagable(t, env) { t.clone() } else { Ty::Dyn }
}

/// O tipo comum de `ts`: o de todos, ou `Dyn` se diferem.
fn common(ts: &[Ty], env: &TypeEnv) -> Ty {
    match ts.split_first() {
        Some((t, rest)) if rest.iter().all(|x| x == t) => reliable(t, env),
        _ => Ty::Dyn,
    }
}

/// As chaves de um mapa são strings.
fn map_key(t: &Ty, env: &TypeEnv) -> Result<(), TypeError> {
    if conflict(&Ty::Str, t, env) {
        return Err(TypeError::Coded { code: "E0548", msg: format!("map keys must be strings, got {}", display_ty(t)) });
    }
    Ok(())
}

/// O tipo de cada elemento ao iterar `t` com uma variável (um mapa dá as chaves).
pub fn item_ty(t: &Ty, env: &TypeEnv) -> Ty {
    match t {
        Ty::List(x) | Ty::Set(x) => reliable(x, env),
        Ty::Dict(..) => Ty::Str,
        _ => Ty::Dyn,
    }
}

/// `true` se um valor de tipo `found` não pode satisfazer `expected`. Só entre tipos
/// conhecidos dos dois lados: `Dyn`, contratos e tipos de fora do módulo passam. `int`
/// serve um `float`, porque o runtime o aceita.
pub fn conflict(expected: &Ty, found: &Ty, env: &TypeEnv) -> bool {
    match (expected, found) {
        (Ty::Dyn | Ty::Var(_), _) | (_, Ty::Dyn | Ty::Var(_)) => false,
        (Ty::Optional(a), Ty::Optional(b)) => conflict(a, b, env),
        (Ty::Optional(a), f) => conflict(a, f, env),
        // `()` é o `nil` de quem não devolve nada.
        (Ty::Tuple(xs), Ty::Optional(_)) if xs.is_empty() => false,
        (e, Ty::Optional(_)) => solid(e, env),
        (Ty::List(a), Ty::List(b)) | (Ty::Set(a), Ty::Set(b)) | (Ty::Dict(_, a), Ty::Dict(_, b)) => conflict(a, b, env),
        (Ty::Tuple(xs), Ty::Tuple(ys)) => {
            xs.len() != ys.len() || xs.iter().zip(ys).any(|(x, y)| conflict(x, y, env))
        }
        (Ty::Func(ps, r), Ty::Func(qs, s)) => {
            // Onde não se usa o que a função devolve (`fn(int)`), serve uma que devolva alguma coisa.
            ps.len() != qs.len()
                || ps.iter().zip(qs).any(|(p, q)| conflict(q, p, env))
                || !is_unit(r) && conflict(r, s, env)
        }
        (Ty::Result(a, b), Ty::Result(c, d)) => conflict(a, c, env) || conflict(b, d, env),
        (Ty::Float, Ty::Int) | (Ty::Char, Ty::Str) | (Ty::Str, Ty::Char) => false,
        (Ty::Named(n), _) | (_, Ty::Named(n)) if env.is_open(n) => false,
        (e, f) => solid(e, env) && solid(f, env) && e != f,
    }
}

/// `()`, o tipo de quem não devolve valor.
fn is_unit(t: &Ty) -> bool {
    matches!(t, Ty::Tuple(ts) if ts.is_empty())
}

/// `int` e `float` misturam-se como no runtime (`apply_binop` alarga `int` para
/// `float`): o resultado é `float`. `None` se o par não é numérico misto.
fn numeric_widen(a: &Ty, b: &Ty) -> Option<Ty> {
    match (a, b) {
        (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int) => Some(Ty::Float),
        _ => None,
    }
}

/// `true` se `t` é, ou guarda, um número de tamanho fixo ou um `decimal`.
fn has_num(t: &Ty) -> bool {
    match t {
        Ty::Num(_) | Ty::Decimal => true,
        Ty::List(t) | Ty::Set(t) | Ty::Optional(t) | Ty::Chan(t) | Ty::Dict(_, t) => has_num(t),
        Ty::Tuple(ts) => ts.iter().any(has_num),
        Ty::Func(ps, r) => ps.iter().any(has_num) || has_num(r),
        _ => false,
    }
}

/// `true` se `t` é, ou guarda, um `decimal`: o runtime verifica-o mesmo dentro de um `Result`.
pub fn has_decimal(t: &Ty) -> bool {
    match t {
        Ty::Decimal => true,
        Ty::List(t) | Ty::Set(t) | Ty::Optional(t) | Ty::Dict(_, t) => has_decimal(t),
        Ty::Tuple(ts) => ts.iter().any(has_decimal),
        _ => false,
    }
}

fn is_integer(t: &Ty) -> bool {
    matches!(t, Ty::Int) || matches!(t, Ty::Num(k) if k.is_int())
}

/// O limite que um literal inteiro passou.
fn out_of_range(n: i128, k: NumKind) -> TypeError {
    TypeError::Coded { code: "E0521", msg: k.does_not_fit(n) }
}

fn is_column(t: &Ty, env: &TypeEnv) -> bool {
    matches!(t, Ty::Named(n) if (n == "Column" || n == "LazyColumn") && env.is_native(n))
}

/// `a op b` com uma coluna de um dos lados (AEP-0072): dá uma coluna, e não um `bool`.
fn column_op(op: &BinOp, l: &Ty, r: &Ty, env: &TypeEnv) -> Result<Ty, TypeError> {
    use BinOp::*;
    let invalid = |hint: &str| {
        let msg = format!("invalid operation `{}` between {} and {}{hint}", op_symbol(op), display_ty(l), display_ty(r));
        Err(TypeError::Annotated { msg })
    };
    match op {
        And => return invalid("\n  hint: use `&` to combine columns, with each comparison in parentheses"),
        Or => return invalid("\n  hint: use `|` to combine columns, with each comparison in parentheses"),
        In => return Ok(Ty::Dyn),
        Add | Sub | Mul | Div | Lt | Gt | Le | Ge | Eq | Ne | BitAnd | BitOr => {}
        _ => return invalid(""),
    }
    if is_column(l, env) && is_column(r, env) {
        return if l == r { Ok(l.clone()) } else { invalid("\n  hint: a Lazy only sees its own columns") };
    }
    let (column, other) = if is_column(l, env) { (l, r) } else { (r, l) };
    let mask = matches!(op, BitAnd | BitOr);
    // Um `?float` serve: é o que dão os agregados (`c - c.mean()`).
    let inner = if let Ty::Optional(t) = other { t } else { other };
    match inner {
        t if !solid(t, env) => {}
        Ty::Bool => {}
        Ty::Int | Ty::Float | Ty::Str | Ty::Char if !mask => {}
        Ty::Named(n) if n == "Timestamp" && !mask => {}
        Ty::Result(..) => return invalid(": take the value out of the Result first, with `?`, `match` or `unwrap_or`"),
        _ if mask => return invalid(&format!("\n  hint: put each comparison in parentheses: (a > 1) {} (b == 2)", op_symbol(op))),
        _ => return invalid(""),
    }
    Ok(column.clone())
}

/// Um literal, ou uma conta só com literais, onde se quer um `decimal`: tem de caber sem arredondar.
fn decimal_literal(e: &Expr) -> Result<(), TypeError> {
    match e {
        Expr::Float(x) => match Decimal::parse_literal(&x.text) {
            Ok(_) => Ok(()),
            Err(_) => Err(TypeError::Coded { code: "E0640", msg: ayize_decimal::literal_too_long(&x.text) }),
        },
        Expr::Unary { op: UnOp::Neg, expr } => decimal_literal(expr),
        Expr::Binary { op, left, right } if !num::is_bitwise(op) && *op != BinOp::Pow => {
            decimal_literal(left)?;
            decimal_literal(right)
        }
        Expr::Binary { op, .. } => Err(TypeError::Annotated { msg: no_decimal_op(op) }),
        Expr::Unary { .. } => Err(TypeError::Annotated { msg: "invalid operation: `~` on decimal".into() }),
        _ => Ok(()),
    }
}

fn is_float(t: &Ty) -> bool {
    matches!(t, Ty::Float | Ty::Num(NumKind::F32))
}

/// Um `decimal` com um `float`.
fn not_exact(sym: &str, l: &Ty, r: &Ty) -> TypeError {
    TypeError::Annotated {
        msg: format!(
            "invalid operation `{sym}` between {} and {}: the result would not be exact (write the number as a literal, or convert it: `x.to_decimal(dp: 2)`)",
            display_ty(l),
            display_ty(r)
        ),
    }
}

fn no_decimal_op(op: &BinOp) -> String {
    let hint = if *op == BinOp::Pow { ": use `x.pow(n, dp: 10)`, which says where to round" } else { "" };
    format!("invalid operation `{}` on a decimal{hint}", op_symbol(op))
}

/// Um contentor ou função: sem operadores aritméticos nem de ordem no runtime.
fn no_operators(t: &Ty) -> bool {
    matches!(t, Ty::List(_) | Ty::Set(_) | Ty::Dict(..) | Ty::Tuple(_) | Ty::Func(..))
}

fn op_symbol(op: &BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::Pow => "**",
        BinOp::Lt => "<",
        BinOp::Gt => ">",
        BinOp::Le => "<=",
        BinOp::BitAnd => "&",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::MatMul => "@",
        _ => ">=",
    }
}

impl Infer {
    /// `train`, `infer` e `embed` sobre um `struct` do programa: tem de ter o método (E0543), e só um dos
    /// do `infer` (E0630). É a regra da execução, com o mesmo texto. De outro tipo não se diz nada aqui.
    fn can(
        &mut self,
        model: &Expr,
        word: &str,
        candidates: &[ayize_parser::model::Verb],
        by: Option<ayize_parser::model::Verb>,
        env: &TypeEnv,
    ) -> Result<(), TypeError> {
        let t = self.check_expr(model, env)?;
        let t = self.zonk(&t);
        let Ty::Named(name) = &t else { return Ok(()) };
        // Um contrato, ou um parâmetro de tipo, não diz tudo o que o valor tem.
        if !env.nominal.contains(name) || env.open.contains(name) {
            return Ok(());
        }
        let Some((_, info)) = env.struct_of(&t) else {
            return Ok(());
        };
        let arity =
            |v: ayize_parser::model::Verb| info.methods.get(v.method()).map(|m| m.params.len());
        ayize_parser::model::choose(word, name, candidates, by, arity)
            .map(drop)
            .map_err(|(code, msg)| TypeError::Coded { code, msg })
    }

    /// Verifica um `let nome [: tipo] = valor`. Se houver anotação, unifica-a com o
    /// tipo do valor — é aqui que `let t: int = nil` é rejeitado (Optional≠Int).
    pub fn check_let(
        &mut self,
        annotation: Option<&Type>,
        value: &Expr,
        env: &TypeEnv,
    ) -> Result<Ty, TypeError> {
        if let (Some(a), Expr::Lambda { .. }) = (annotation, value) {
            let t = ty_of_annotation(a);
            return self.fits(&t, value, env).map(|()| t);
        }
        let t_val = self.check_expr(value, env)?;
        match annotation {
            Some(a) => {
                let t_ann = ty_of_annotation(a);
                // Valor cujo tipo só a propagação local conhece (AEP-0039 F1): só os
                // conflitos que o runtime garante (E0554) — `int` serve um `float`, e um
                // struct serve uma anotação de contrato.
                if env.uses_new_info(value) || num::in_type(a) || has_num(&t_val) {
                    self.fits(&t_ann, value, env)?;
                    return Ok(t_ann);
                }
                self.unify(&t_ann, &t_val)?;
                Ok(self.resolve(&t_ann))
            }
            None => Ok(t_val),
        }
    }

    /// O tipo do lambda `e` já com os parâmetros que `expected` lhe dá, quando se acredita em tudo: é o que
    /// diz o `U` de `xs.map(f)`.
    pub(crate) fn lambda_as(&mut self, expected: &Ty, e: &Expr, env: &TypeEnv) -> Option<Ty> {
        let (Ty::Func(ps, r), Expr::Lambda { params, types, body, def }, true) = (env.peel(expected), e, env.trusting) else {
            return None;
        };
        let mark = self.lambdas.len();
        let t = self.lambda(params, types.as_deref(), body, def.as_deref(), Some((ps, r)), env);
        self.lambdas.truncate(mark);
        Some(t)
    }

    /// Verifica que `value` serve onde se pede `expected`. Um literal de contentor é
    /// verificado elemento a elemento: `[1, "a"]` tem elementos `Dyn`, mas não serve um
    /// `list<int>`.
    pub fn fits(&mut self, expected: &Ty, value: &Expr, env: &TypeEnv) -> Result<(), TypeError> {
        match (expected, value) {
            (Ty::Optional(t), v @ Expr::Lambda { .. }) => self.fits(t, v, env),
            // O tipo esperado entra no lambda.
            (Ty::Func(ps, r), Expr::Lambda { params, types, body, def }) => {
                let found = self.lambda(params, types.as_deref(), body, def.as_deref(), Some((ps, r)), env);
                if conflict(expected, &found, env) {
                    return Err(TypeError::Mismatch { expected: expected.clone(), found });
                }
                Ok(())
            }
            (Ty::Num(_) | Ty::Decimal, v) if num::untyped(v) => {
                self.check_expr(v, env)?;
                self.literal_fits(expected, v)
            }
            (Ty::Optional(t), v) if !matches!(v, Expr::Nil) => {
                let mark = self.lambdas.len();
                let found = self.check_expr(v, env)?;
                match self.zonk(&found) {
                    Ty::Optional(f) if conflict(t, &f, env) => {
                        Err(TypeError::Mismatch { expected: expected.clone(), found: Ty::Optional(f) })
                    }
                    Ty::Optional(_) => Ok(()),
                    _ => {
                        self.lambdas.truncate(mark); // `fits` volta a encontrá-los
                        self.fits(t, v, env)
                    }
                }
            }
            (Ty::List(t), Expr::List(xs)) | (Ty::Set(t), Expr::SetLit(xs)) => {
                xs.iter().try_for_each(|x| self.fits(t, x, env))
            }
            // `xs + [1]`: os literais dos dois lados tomam o tipo pedido.
            (Ty::List(t), Expr::Binary { op: BinOp::Add, left, right }) if has_num(t) => {
                self.check_expr(value, env)?;
                self.fits(expected, left, env)?;
                self.fits(expected, right, env)
            }
            (Ty::Dict(_, t), Expr::Map(kvs)) => kvs.iter().try_for_each(|(_, v)| self.fits(t, v, env)),
            (Ty::Tuple(ts), Expr::Tuple(xs)) if ts.len() == xs.len() => {
                ts.iter().zip(xs).try_for_each(|(t, x)| self.fits(t, x, env))
            }
            _ => {
                let found = self.check_expr(value, env)?;
                let found = self.zonk(&found);
                if conflict(expected, &found, env) {
                    return Err(TypeError::Mismatch { expected: expected.clone(), found });
                }
                Ok(())
            }
        }
    }

    /// Um literal sem tipo toma o de `want`, e tem de caber nele. Um literal inteiro não é um `f32`, nem um
    /// decimal um inteiro.
    fn literal_fits(&mut self, want: &Ty, e: &Expr) -> Result<(), TypeError> {
        if *want == Ty::Decimal {
            return decimal_literal(e);
        }
        let fit = |n: i128| match want {
            Ty::Num(NumKind::F32) => Err(TypeError::Mismatch { expected: want.clone(), found: Ty::Int }),
            Ty::Num(k) if k.fits(n) => Ok(()),
            Ty::Num(k) => Err(out_of_range(n, *k)),
            _ => Ok(()),
        };
        match e {
            Expr::Int(n) => fit((*n).into()),
            Expr::Float(_) if *want == Ty::Num(NumKind::F32) => Ok(()),
            Expr::Float(_) => Err(TypeError::Mismatch { expected: want.clone(), found: Ty::Float }),
            Expr::Unary { op: UnOp::Neg, expr } => match expr.as_ref() {
                Expr::Int(n) => fit(-i128::from(*n)),
                inner => self.literal_fits(want, inner),
            },
            Expr::Unary { expr, .. } => self.literal_fits(want, expr),
            Expr::Binary { op: BinOp::Shl | BinOp::Shr | BinOp::Pow, left, .. } => self.literal_fits(want, left),
            Expr::Binary { left, right, .. } => {
                self.literal_fits(want, left)?;
                self.literal_fits(want, right)
            }
            _ => Ok(()),
        }
    }

    /// Uma conta em que entra um `decimal`. Aceita outro `decimal`, um inteiro de qualquer tipo, e um literal; com um
    /// `float` o resultado já não seria exacto. `None` se nenhum dos lados o é.
    fn decimal_op(&mut self, op: &BinOp, (lt, left): (&Ty, &Expr), (rt, right): (&Ty, &Expr), env: &TypeEnv) -> Result<Option<Ty>, TypeError> {
        let equality = matches!(op, BinOp::Eq | BinOp::Ne);
        let order = matches!(op, BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge);
        let bitwise = num::is_bitwise(op);
        if *lt != Ty::Decimal && *rt != Ty::Decimal || !(equality || order || bitwise || num::keeps_type(op)) {
            return Ok(None);
        }
        if bitwise || *op == BinOp::Pow {
            return Err(TypeError::Annotated { msg: no_decimal_op(op) });
        }
        let (other, e) = if *lt == Ty::Decimal { (rt, right) } else { (lt, left) };
        if num::untyped(e) {
            decimal_literal(e)?;
        } else if is_float(other) {
            let sym = match op {
                BinOp::Eq => "==",
                BinOp::Ne => "!=",
                op => op_symbol(op),
            };
            return Err(not_exact(sym, lt, rt));
        } else if solid(other, env) && *other != Ty::Decimal && !is_integer(other) {
            // Comparar com outra coisa é `false`, como em qualquer tipo.
            if equality {
                return Ok(None);
            }
            return Err(TypeError::Annotated {
                msg: format!("invalid operation `{}` between {} and {}", op_symbol(op), display_ty(lt), display_ty(rt)),
            });
        }
        Ok(Some(if equality || order { Ty::Bool } else { Ty::Decimal }))
    }

    /// Uma conta em que entra um número de tamanho fixo. `None` se nenhum dos lados o é.
    fn num_op(&mut self, op: &BinOp, (lt, left): (&Ty, &Expr), (rt, right): (&Ty, &Expr), env: &TypeEnv) -> Result<Option<Ty>, TypeError> {
        let bitwise = num::is_bitwise(op);
        let order = matches!(op, BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge);
        let any_num = matches!(lt, Ty::Num(_)) || matches!(rt, Ty::Num(_));
        if !(bitwise || any_num && (order || num::keeps_type(op))) {
            return Ok(None);
        }
        let bad = || {
            Err(TypeError::Annotated {
                msg: format!("invalid operation `{}` between {} and {}", op_symbol(op), display_ty(lt), display_ty(rt)),
            })
        };
        let open = |t: &Ty| !solid(t, env);
        // O deslocamento é uma contagem, de qualquer tipo inteiro; o expoente de um inteiro também.
        let count = matches!(op, BinOp::Shl | BinOp::Shr) || *op == BinOp::Pow && is_integer(lt);
        if count {
            let ok = (open(lt) || is_integer(lt)) && (open(rt) || is_integer(rt));
            return if ok { Ok(Some(if open(lt) { Ty::Dyn } else { lt.clone() })) } else { bad() };
        }
        let t = match (lt, rt) {
            _ if num::untyped(left) && matches!(rt, Ty::Num(_)) => {
                self.literal_fits(rt, left)?;
                rt
            }
            _ if num::untyped(right) && matches!(lt, Ty::Num(_)) => {
                self.literal_fits(lt, right)?;
                lt
            }
            (l, r) if open(l) && open(r) => &Ty::Dyn,
            // Um lado `Dyn`: o runtime exige que seja do mesmo tipo.
            (l, r) if open(l) => r,
            (l, r) if open(r) || l == r => l,
            _ => return bad(),
        };
        if bitwise && solid(t, env) && !is_integer(t) {
            return bad();
        }
        Ok(Some(if order { Ty::Bool } else { t.clone() }))
    }

    /// `u16.from_be(b, at: 2)` e `u16.from_le(b, at)`.
    fn int_from_bytes(&mut self, to: &Ty, how: &str, args: &[CallArg], env: &TypeEnv) -> Result<Ty, TypeError> {
        let name = format!("{}.{how}", display_ty(to));
        let (b, at) = match args {
            [CallArg::Positional(b)] => (b, None),
            [CallArg::Positional(b), CallArg::Positional(at)] => (b, Some(at)),
            [CallArg::Positional(b), CallArg::Named(n, at)] if n == "at" => (b, Some(at)),
            [CallArg::Positional(_), CallArg::Named(n, _)] => {
                return Err(TypeError::Coded { code: "E0581", msg: format!("`{name}` has no parameter `{n}` (parameters: b, at)") })
            }
            _ => {
                return Err(TypeError::Coded { code: "E0581", msg: format!("`{name}` expects 1 to 2 argument(s), got {}", args.len()) })
            }
        };
        let found = self.check_expr(b, env)?;
        let found = self.zonk(&found);
        if solid(&found, env) && !matches!(&found, Ty::Named(n) if n == "bytes") {
            return Err(TypeError::Annotated { msg: format!("`{name}` expects bytes, found {}", display_ty(&found)) });
        }
        if let Some(at) = at {
            let found = self.check_expr(at, env)?;
            let found = self.zonk(&found);
            if solid(&found, env) && !is_integer(&found) {
                return Err(TypeError::Annotated { msg: format!("`{name}`: `at` expects int, found {}", display_ty(&found)) });
            }
        }
        Ok(to.clone())
    }

    /// `u8(x)`, `u8.try_from(x)` e `u8.wrapping(x)`.
    fn convert(&mut self, to: &Ty, how: &str, args: &[CallArg], env: &TypeEnv) -> Result<Ty, TypeError> {
        if matches!(how, "from_be" | "from_le") && is_integer(to) {
            return self.int_from_bytes(to, how, args, env);
        }
        let name = if how.is_empty() { display_ty(to) } else { format!("{}.{how}", display_ty(to)) };
        if !matches!(how, "" | "try_from" | "wrapping") || how == "wrapping" && !is_integer(to) {
            return Err(TypeError::Coded { code: "E0541", msg: format!("the type `{}` has no function `{how}`", display_ty(to)) });
        }
        let [CallArg::Positional(e)] = args else {
            return Err(TypeError::Coded { code: "E0581", msg: format!("`{name}` expects 1 argument(s), got {}", args.len()) });
        };
        let found = self.check_expr(e, env)?;
        let found = self.zonk(&found);
        let number = matches!(found, Ty::Int | Ty::Float | Ty::Num(_));
        let text = matches!(found, Ty::Str | Ty::Char) && *to == Ty::Num(NumKind::U32);
        if solid(&found, env) && !number && !text {
            let hint = if found == Ty::Decimal { ": use `x.to_int()?` or `x.to_float()`" } else { "" };
            return Err(TypeError::Annotated { msg: format!("`{name}` expects a number, found {}{hint}", display_ty(&found)) });
        }
        // `u8(300)` falha sempre.
        if how.is_empty() && is_integer(to) && found == Ty::Int && num::untyped(e) {
            self.literal_fits(to, e)?;
        }
        Ok(if how == "try_from" { Ty::Result(Box::new(Ty::Dyn), Box::new(Ty::Dyn)) } else { to.clone() })
    }

    /// O tipo de cada elemento, sem variáveis por resolver.
    fn elem_tys(&mut self, xs: &[Expr], env: &TypeEnv) -> Result<Vec<Ty>, TypeError> {
        xs.iter()
            .map(|x| {
                let t = self.check_expr(x, env)?;
                Ok(self.zonk(&t))
            })
            .collect()
    }

    /// O tipo de um lambda. `expected` é o tipo pedido onde ele está: dá o tipo aos parâmetros sem anotação.
    ///
    /// O retorno é o anotado; sem anotação, o da expressão de `fn(x) => e`, se for conhecido. Um corpo com
    /// chavetas fica `dyn`. O corpo fica em `self.lambdas` para ser verificado.
    fn lambda(
        &mut self,
        params: &[Name],
        types: Option<&LambdaTypes>,
        body: &Arc<Block>,
        def: Option<&LocalFn>,
        expected: Option<(&[Ty], &Ty)>,
        env: &TypeEnv,
    ) -> Ty {
        // Com outro número de parâmetros, nenhum tipo esperado diz respeito a este lambda.
        let expected = expected.filter(|(ps, _)| ps.len() == params.len());
        let mut inner = env.clone();
        let mut changed = crate::program::Assigns::default();
        crate::program::collect_assigns(body, &mut changed);
        let tps: Vec<String> = def.iter().flat_map(|d| &d.type_params).map(|t| t.name.clone()).collect();
        let ty = |t: &Type| erase_generics(&ty_of_annotation(t), &tps);
        let declared = types.and_then(|t| t.ret.as_ref());
        if let Some(d) = def {
            // Uma `fn` local vê-se a si própria (um parâmetro com o mesmo nome esconde-a, a seguir).
            let of = |i: usize| types.and_then(|t| t.params[i].as_ref()).map_or(Ty::Dyn, ty);
            let me = Ty::Func((0..params.len()).map(of).collect(), Box::new(declared.map_or(Ty::Dyn, ty)));
            inner.bind_annotated(&d.name, me);
        }
        let mut ps = Vec::with_capacity(params.len());
        for (i, p) in params.iter().enumerate() {
            let known = expected.and_then(|(ps, _)| ps.get(i));
            match types.and_then(|t| t.params[i].as_ref()) {
                Some(t) => {
                    let t = ty(t);
                    inner.bind_annotated(p, t.clone());
                    ps.push(t);
                }
                None => {
                    match known {
                        Some(t) if propagable(t, env) && !changed.changes(p) => inner.bind_propagated(p, t.clone()),
                        _ => inner.bind_dyn(p),
                    }
                    ps.push(known.cloned().unwrap_or(Ty::Dyn));
                }
            }
        }
        let key = (Arc::as_ptr(body), ps.iter().map(|t| self.zonk(t)).collect(), env.within);
        let seen = if env.trusting { env.memo.borrow().get(&key).cloned() } else { None };
        if env.trusting {
            let next = env.memo.borrow().len() + 1;
            inner.within = seen.as_ref().map_or(next, |(id, _)| *id);
            if seen.is_none() {
                env.memo.borrow_mut().insert(key.clone(), (next, Ty::Dyn)); // o corpo já o vê como `within`
            }
        }
        let ret = match (declared, body.as_slice()) {
            (Some(t), _) => ty(t),
            (None, _) if seen.is_some() => seen.map_or(Ty::Dyn, |(_, t)| t),
            (None, [Spanned { node: Stmt::Return(Some(e)), .. }]) => {
                // Só o tipo: os erros e os lambdas de dentro aparecem ao verificar o corpo.
                let mut inf = Infer::new();
                match inf.check_expr(e, &inner) {
                    Ok(t) if inner.trusting || inner.is_known_expr(e) => reliable(&inf.zonk(&t), &inner),
                    _ => Ty::Dyn,
                }
            }
            (None, stmts) if inner.trusting => Self::last_ty(stmts, &inner),
            _ => Ty::Dyn,
        };
        if env.trusting {
            env.memo.borrow_mut().insert(key, (inner.within, ret.clone()));
        }
        let ret_check = match (declared, expected) {
            (Some(t), _) => Some(LambdaRet::Declared(t.clone(), tps)),
            // Se o tipo do retorno se conhece, `fits` compara-o.
            (None, Some((_, r))) if ret == Ty::Dyn && !is_unit(r) => Some(LambdaRet::Expected(r.clone())),
            _ => None,
        };
        self.lambdas.push(LambdaBody { body: body.clone(), env: inner, ret: ret_check });
        Ty::Func(ps, Box::new(ret))
    }

    /// O tipo de um `if` ou de um `match` em expressão: o que os ramos têm em comum.
    fn branches_ty(e: &Expr, env: &TypeEnv) -> Ty {
        let common = |ts: Vec<Ty>| ts.into_iter().reduce(|a, b| join(&a, &b)).unwrap_or(Ty::Dyn);
        match e {
            Expr::If { then_block, else_block: Some(b), .. } => {
                common(vec![Self::last_ty(&then_block.stmts, env), Self::last_ty(&b.stmts, env)])
            }
            Expr::Match { scrutinee, arms } => {
                let mut inf = Infer::new();
                let t = inf.check_expr(scrutinee, env).map_or(Ty::Dyn, |t| inf.zonk(&t));
                let arm = |a: &ayize_parser::ast::MatchArm| {
                    let mut inner = env.clone();
                    let found = crate::patterns::declared(&a.pattern, &t, env);
                    found.into_iter().for_each(|(n, t)| inner.bind_annotated(&n, t));
                    Self::last_ty(&a.body.stmts, &inner)
                };
                common(arms.iter().map(arm).collect())
            }
            _ => Ty::Dyn,
        }
    }

    /// O tipo da última expressão de um corpo só com `let` antes dela. Qualquer outro statement podia devolver
    /// outra coisa mais cedo.
    fn last_ty(stmts: &[Spanned<Stmt>], env: &TypeEnv) -> Ty {
        let Some((last, lets)) = stmts.split_last() else { return Ty::Dyn };
        let mut env = env.clone();
        let of = |e: &Expr, env: &TypeEnv| {
            let mut inf = Infer::new();
            inf.check_expr(e, env).map_or(Ty::Dyn, |t| reliable(&inf.zonk(&t), env))
        };
        for s in lets {
            match &s.node {
                Stmt::Let { name, ty, value, .. } => {
                    let t = ty.as_ref().map_or_else(|| of(value, &env), ty_of_annotation);
                    env.bind_annotated(name, t);
                }
                Stmt::LetPat { pattern, ty, value } => {
                    let t = ty.as_ref().map_or_else(|| of(value, &env), ty_of_annotation);
                    let found = crate::patterns::declared(pattern, &t, &env);
                    found.into_iter().for_each(|(n, t)| env.bind_annotated(&n, t));
                }
                _ => return Ty::Dyn,
            }
        }
        match &last.node {
            Stmt::Return(Some(e)) | Stmt::Expr(e) => of(e, &env),
            _ => Ty::Dyn,
        }
    }

    /// Verifica os argumentos de uma chamada cuja assinatura não se conhece.
    pub(crate) fn check_args(&mut self, args: &[CallArg], env: &TypeEnv) -> Result<(), TypeError> {
        args.iter().try_for_each(|a| self.check_expr(a.expr(), env).map(drop))
    }

    /// Chama um valor de tipo `fn(ps) -> r`.
    fn call_value(&mut self, name: &str, ps: Vec<Ty>, r: Ty, args: &[CallArg], env: &TypeEnv) -> Result<Ty, TypeError> {
        if ps.len() != args.len() {
            return Err(TypeError::Coded {
                code: "E0581",
                msg: format!("`{name}` expects {} argument(s), got {}", ps.len(), args.len()),
            });
        }
        let sig = FnSig { params: ps.into_iter().map(Some).collect(), ret: Some(r), ..FnSig::default() };
        self.call_sig(name, &sig, args, env)
    }

    /// O campo (ou propriedade) `name` de um valor de tipo `base`. `None` se `base` não é um
    /// struct deste módulo; um nome que o struct não tem é o E0541 do runtime.
    pub fn field_ty(&self, base: &Ty, name: &str, env: &TypeEnv) -> Result<Option<Ty>, TypeError> {
        let Some((sname, info)) = env.struct_of(base) else { return Ok(None) };
        let field = info.fields.iter().find(|(f, _)| f == name).map(|(_, t)| t);
        match field.or_else(|| info.props.get(name)) {
            Some(t) => Ok(Some(t.clone())),
            // `p.norma`, sem parênteses: o método com `p` já ligado.
            None if info.methods.contains_key(name) => Ok(info.methods.get(name).map(FnSig::as_value)),
            None => Err(TypeError::Coded {
                code: "E0541",
                msg: format!(
                    "struct `{sname}` has no field `{name}` (fields: {})",
                    info.fields.iter().map(|(f, _)| f.as_str()).collect::<Vec<_>>().join(", ")
                ),
            }),
        }
    }

    /// `base[index]`: o tipo do elemento, e um índice de tipo impossível é o E0503.
    fn index_ty(&mut self, base: &Expr, index: &Expr, env: &TypeEnv) -> Result<Ty, TypeError> {
        let b = self.check_expr(base, env)?;
        let b = self.zonk(&b);
        let i = self.check_expr(index, env)?;
        let i = self.zonk(&i);
        // `df["qtd"]` e `lz["qtd"]`.
        let column = match &b {
            Ty::Named(n) if !env.is_native(n) => None,
            Ty::Named(n) if n == "Frame" => Some("Column"),
            Ty::Named(n) if n == "Lazy" => Some("LazyColumn"),
            _ => None,
        };
        let want = match &b {
            Ty::Dict(..) => Ty::Str,
            _ if column.is_some() => Ty::Str,
            Ty::List(_) | Ty::Tuple(_) | Ty::Str => Ty::Int,
            Ty::Named(n) if n == "bytes" => Ty::Int,
            _ => return Ok(Ty::Dyn),
        };
        if conflict(&want, &i, env) && !(want == Ty::Int && is_integer(&i)) {
            return Err(TypeError::Coded {
                code: "E0503",
                msg: format!(
                    "{} is indexed by {}, but the index is {}",
                    display_ty(&b),
                    display_ty(&want),
                    display_ty(&i)
                ),
            });
        }
        if let Some(c) = column {
            return Ok(Ty::Named(c.into()));
        }
        Ok(match (&b, index) {
            (Ty::List(t) | Ty::Dict(_, t), _) => reliable(t, env),
            (Ty::Str, _) => Ty::Str,
            (Ty::Tuple(ts), Expr::Int(n)) => match usize::try_from(*n) {
                Ok(n) if n >= ts.len() => {
                    return Err(TypeError::Coded {
                        code: "E0502",
                        msg: format!("index {n} is out of range for {}", display_ty(&b)),
                    })
                }
                Ok(n) => reliable(&ts[n], env),
                Err(_) => Ty::Dyn,
            },
            (Ty::Named(_), _) => Ty::Int,
            _ => Ty::Dyn,
        })
    }

    /// `base[a..b]` (AEP-0048 §3): uma fatia tem o tipo da base, que é uma lista, uma string ou
    /// `bytes`; os limites são `int`. Os limites fora do comprimento só se sabem a correr (E0502).
    fn slice_ty(&mut self, base: &Expr, bounds: [&Option<Box<Expr>>; 2], env: &TypeEnv) -> Result<Ty, TypeError> {
        let b = self.check_expr(base, env)?;
        let b = self.zonk(&b);
        for bound in bounds.into_iter().flatten() {
            let t = self.check_expr(bound, env)?;
            let t = self.zonk(&t);
            let got = match &t {
                Ty::Num(k) => format!("{}: convert it with `int(x)`", k.name()),
                Ty::Decimal => "decimal: convert it with `x.to_int()?`".into(),
                t if conflict(&Ty::Int, t, env) => display_ty(t),
                _ => continue,
            };
            return Err(TypeError::Coded { code: "E0503", msg: format!("the bounds of a slice are int, got {got}") });
        }
        match &b {
            Ty::List(_) | Ty::Str => Ok(b),
            Ty::Named(n) if n == "bytes" => Ok(b),
            Ty::Int | Ty::Float | Ty::Bool | Ty::Char | Ty::Num(_) | Ty::Decimal | Ty::Set(_) | Ty::Dict(..) | Ty::Tuple(_) => {
                Err(TypeError::Coded {
                    code: "E0503",
                    msg: format!("{} cannot be sliced: `[a..b]` is for list, string, bytes, Tensor and Var", display_ty(&b)),
                })
            }
            _ => Ok(Ty::Dyn),
        }
    }

    /// `base[i, a..b]` (AEP-0047 §1): só um tensor ou um `Var`, que o verificador não segue por
    /// dentro (dá `dyn`); uma colecção conhecida é E0503, e os componentes são `int`.
    fn multi_index_ty(
        &mut self,
        base: &Expr,
        items: &[ayize_parser::ast::Subscript],
        env: &TypeEnv,
    ) -> Result<Ty, TypeError> {
        let b = self.check_expr(base, env)?;
        let b = self.zonk(&b);
        for e in items.iter().flat_map(|s| s.exprs()) {
            let t = self.check_expr(e, env)?;
            let t = self.zonk(&t);
            let got = match &t {
                Ty::Num(k) => format!("{}: convert it with `int(x)`", k.name()),
                t if conflict(&Ty::Int, t, env) => display_ty(t),
                _ => continue,
            };
            return Err(TypeError::Coded { code: "E0503", msg: format!("the index of a tensor is int, got {got}") });
        }
        match &b {
            Ty::List(_) | Ty::Str | Ty::Dict(..) | Ty::Tuple(_) | Ty::Set(_) | Ty::Int | Ty::Float | Ty::Bool => {
                Err(TypeError::Coded {
                    code: "E0503",
                    msg: format!(
                        "{} takes one index, not {}: `t[i, j]` is for a Tensor or a Var; for a list of lists, write `xs[i][j]`",
                        display_ty(&b),
                        items.len()
                    ),
                })
            }
            Ty::Named(n) if n == "bytes" => Err(TypeError::Coded {
                code: "E0503",
                msg: format!("bytes takes one index, not {}", items.len()),
            }),
            _ => Ok(Ty::Dyn),
        }
    }

    /// `base.metodo(args)`: os métodos declarados do struct, `push` e `len`.
    fn method_call(&mut self, base: &Expr, name: &str, args: &[CallArg], env: &TypeEnv) -> Result<Ty, TypeError> {
        if let Expr::Ident(n, _) = base {
            if let Some(to) = env.conversion(n) {
                return self.convert(&to, name, args, env);
            }
        }
        let b = self.check_expr(base, env)?;
        let b = self.zonk(&b);
        if let Some((sname, info)) = env.struct_of(&b) {
            if let Some(sig) = info.methods.get(name) {
                let label = format!("{sname}.{name}");
                return self.call_sig(&label, sig, args, env);
            }
        }
        if let Some(t) = self.native_method(base, &b, name, args, env)? {
            // Os argumentos já estão verificados: voltar a vê-los não pode repetir os lambdas.
            let mark = self.lambdas.len();
            let copy = self.updated_copy(&b, name, args, env);
            self.lambdas.truncate(mark);
            return Ok(copy?.unwrap_or(t));
        }
        self.check_args(args, env)?;
        match (&b, name, args) {
            (t, name, args) if is_integer(t) => match num::int_method(name) {
                Some(params) => self.int_method(t, name, params, args, env),
                None => Ok(Ty::Dyn),
            },
            (t, "to_decimal", []) if is_integer(t) => Ok(Ty::Decimal),
            _ => Ok(Ty::Dyn),
        }
    }

    /// O tipo de uma cópia alterada (AEP-0057). Um valor de outro tipo dá um contentor misto.
    fn updated_copy(&mut self, b: &Ty, name: &str, args: &[CallArg], env: &TypeEnv) -> Result<Option<Ty>, TypeError> {
        let t = match (b, name, args) {
            (Ty::List(t) | Ty::Dict(_, t), "with", [_, CallArg::Positional(v)]) => {
                if has_num(t) {
                    return self.fits(t, v, env).map(|()| Some(b.clone()));
                }
                let v = self.check_expr(v, env)?;
                let t = Box::new(common(&[(**t).clone(), self.zonk(&v)], env));
                if matches!(b, Ty::List(_)) { Ty::List(t) } else { Ty::Dict(Box::new(Ty::Str), t) }
            }
            (Ty::Set(t), "with", [CallArg::Positional(v)]) => {
                if has_num(t) {
                    return self.fits(t, v, env).map(|()| Some(b.clone()));
                }
                let v = self.check_expr(v, env)?;
                Ty::Set(Box::new(common(&[(**t).clone(), self.zonk(&v)], env)))
            }
            (Ty::Dict(_, t), "with_all", [CallArg::Positional(v)]) => {
                if has_num(t) {
                    return self.fits(b, v, env).map(|()| Some(b.clone()));
                }
                let v = self.check_expr(v, env)?;
                match self.zonk(&v) {
                    Ty::Dict(k, u) => Ty::Dict(k, Box::new(common(&[(**t).clone(), *u], env))),
                    _ => Ty::Dyn,
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(t))
    }

    /// `x.wrapping_add(y)`, `x.pow_mod(e, m)`, `x.to_be()`…, com `x` de um tipo inteiro `t`.
    fn int_method(&mut self, t: &Ty, name: &str, params: &[IntArg], args: &[CallArg], env: &TypeEnv) -> Result<Ty, TypeError> {
        if args.len() != params.len() {
            return Err(TypeError::Coded {
                code: "E0581",
                msg: format!("`{name}` expects {} argument(s), got {}", params.len(), args.len()),
            });
        }
        for (p, a) in params.iter().zip(args) {
            let CallArg::Positional(v) = a else {
                return Err(TypeError::Coded { code: "E0581", msg: format!("`{name}` takes its arguments by position") });
            };
            if *p == IntArg::T {
                self.fits(t, v, env)?;
                continue;
            }
            let found = self.check_expr(v, env)?;
            let found = self.zonk(&found);
            if solid(&found, env) && !is_integer(&found) {
                return Err(TypeError::Annotated { msg: format!("`{name}` expects an integer, found {}", display_ty(&found)) });
            }
        }
        Ok(match name {
            "to_be" | "to_le" => Ty::Named("bytes".into()),
            "count_ones" | "leading_zeros" | "trailing_zeros" => Ty::Int,
            _ => t.clone(),
        })
    }

    /// Guardar `value` num contentor `base` de elementos `elem`. Se o tipo do contentor foi
    /// inferido, um `float` ainda entra numa lista de `int` (o runtime mistura-os).
    pub fn store(
        &mut self,
        base: &Expr,
        elem: &Ty,
        value: &Expr,
        env: &TypeEnv,
        what: &str,
    ) -> Result<(), TypeError> {
        let found = self.check_expr(value, env)?;
        let found = self.zonk(&found);
        let inferred = matches!(base, Expr::Ident(n, _) if env.is_propagated(n));
        if inferred && *elem == Ty::Int && found == Ty::Float {
            return Ok(());
        }
        self.fits(elem, value, env).map_err(|e| match e {
            TypeError::Mismatch { expected, found } => TypeError::Annotated {
                msg: format!(
                    "{what}: the elements are {}, but this is {} (for mixed elements declare `list<dyn>`)",
                    display_ty(&expected),
                    display_ty(&found)
                ),
            },
            e => e,
        })
    }

    /// Calcula o tipo de uma expressão (ou um `TypeError`).
    pub fn check_expr(&mut self, e: &Expr, env: &TypeEnv) -> Result<Ty, TypeError> {
        match e {
            Expr::Int(_) => Ok(Ty::Int),
            Expr::Big(_) => Ok(Ty::Num(NumKind::U64)),
            Expr::Spelled(_, e) => self.check_expr(e, env),
            Expr::Float(_) => Ok(Ty::Float),
            Expr::Str(_) => Ok(Ty::Str),
            Expr::Bytes(_) => Ok(Ty::Named("bytes".into())),
            Expr::Bool(_) => Ok(Ty::Bool),
            Expr::If { .. } | Expr::Match { .. } if env.trusting => Ok(Self::branches_ty(e, env)),
            // `nil` é o valor de um opcional: tipo `?T` com T fresco. Como `Optional`
            // só unifica com `Optional`, `let t: int = nil` é REJEITADO (mismatch) —
            // o "erro de mil milhões" apanhado em compile time. Um valor só pode ser
            // `nil` se o seu tipo for `?T`.
            Expr::Nil => Ok(Ty::Optional(Box::new(self.fresh()))),
            // Uma string interpolada é uma string, mas as partes têm de ser válidas.
            Expr::Interp(parts) => {
                for p in parts {
                    if let InterpPart::Expr(e, spec) = p {
                        let t = self.check_expr(e, env)?;
                        // `${s:.2f}` com `s` uma string é erro já aqui (AEP-0048, §1). Só os
                        // tipos que o runtime não alarga: um `float` pode chegar como `int`,
                        // e esse caso fica para a execução (E0531).
                        use ayize_parser::fmtspec::Kind;
                        let kind = match self.zonk(&t) {
                            Ty::Str => Some(Kind::Str),
                            Ty::Bool | Ty::List(_) | Ty::Set(_) | Ty::Dict(..) | Ty::Tuple(_) => Some(Kind::Other),
                            _ => None,
                        };
                        if let (Some(f), Some(k)) = (spec, kind) {
                            if let Err(msg) = f.accepts(k) {
                                let msg = match k {
                                    Kind::Other => msg.replace("this value", &format!("a {}", display_ty(&self.zonk(&t)))),
                                    _ => msg,
                                };
                                return Err(TypeError::Coded { code: "E0531", msg });
                            }
                        }
                    }
                }
                Ok(Ty::Str)
            }
            // Uma variante sem campos de um enum declarado (`Vazio`) tem o tipo do enum.
            Expr::Ident(n, _) => match env.ctor(n, 0) {
                Some(e) => Ok(Ty::Named(e.to_string())),
                None => match env.func_value(n) {
                    Some(t) => Ok(t),
                    None => env.lookup(n).ok_or_else(|| TypeError::Unknown(n.to_string())),
                },
            },
            // Literal de um struct/type declarado: o tipo nominal (o runtime verifica os
            // campos, E0556).
            Expr::StructLit { name, base, fields } if env.nominal.contains(name) => {
                let t = Ty::Named(name.clone());
                let coded = |msg| TypeError::Coded { code: "E0556", msg };
                if let Some(b) = base {
                    let found = self.check_expr(b, env)?;
                    let found = self.zonk(&found);
                    if conflict(&t, &found, env) {
                        let found = display_ty(&found);
                        return Err(coded(format!("`{name} {{ ..base }}` needs a `{name}` as base, got {found}")));
                    }
                }
                let Some((_, info)) = env.struct_of(&t) else { return Ok(t) };
                for (f, v) in fields {
                    let Some((_, decl)) = info.fields.iter().find(|(n, _)| n == f) else {
                        return Err(coded(format!("struct `{name}` has no field `{f}`")));
                    };
                    self.fits(decl, v, env).map_err(|e| match e {
                        TypeError::Mismatch { expected, found } => coded(format!(
                            "field `{name}.{f}` expects {}, got {}",
                            display_ty(&expected),
                            display_ty(&found)
                        )),
                        e => e,
                    })?;
                }
                let missing: Vec<&str> = info
                    .fields
                    .iter()
                    .filter(|(n, _)| !fields.iter().any(|(f, _)| f == n))
                    .map(|(n, _)| n.as_str())
                    .collect();
                if base.is_none() && !missing.is_empty() {
                    return Err(coded(format!("struct `{name}` literal is missing field(s): {}", missing.join(", "))));
                }
                Ok(t)
            }

            // Um `TrainConfig` ou um `TrainResult` escrito no programa (AEP-0069).
            Expr::StructLit { name, base, fields } if env.is_library_struct(name) => {
                let coded = |msg| TypeError::Coded { code: "E0556", msg };
                if let Some(b) = base {
                    self.check_expr(b, env)?;
                }
                for (_, v) in fields {
                    self.check_expr(v, env)?;
                }
                let written = fields.iter().map(|(f, _)| f.as_str());
                ayize_parser::model::check_literal(name, written, base.is_some()).map_err(coded)?;
                Ok(Ty::Dyn)
            }
            Expr::Train { model, .. } => {
                self.can(model, "train", ayize_parser::model::TRAIN, None, env)?;
                Ok(Ty::Dyn)
            }
            Expr::Infer { model, by, .. } => {
                self.can(model, "infer", ayize_parser::model::INFER, *by, env)?;
                Ok(Ty::Dyn)
            }
            Expr::Embed { model, .. } => {
                self.can(model, "embed", ayize_parser::model::EMBED, None, env)?;
                Ok(Ty::Dyn)
            }

            Expr::List(xs) => {
                let ts = self.elem_tys(xs, env)?;
                Ok(Ty::List(Box::new(common(&ts, env))))
            }
            Expr::SetLit(xs) => {
                let ts = self.elem_tys(xs, env)?;
                Ok(Ty::Set(Box::new(common(&ts, env))))
            }
            Expr::Tuple(xs) => {
                let ts = self.elem_tys(xs, env)?;
                Ok(Ty::Tuple(ts.iter().map(|t| reliable(t, env)).collect()))
            }
            // Os valores de um literal sem anotação ficam `Dyn`: é assim que se escreve um
            // registo (`{"nome": "Ana"}` e depois `m["idade"] = 3`).
            Expr::Map(kvs) => {
                for (k, v) in kvs {
                    let t = self.check_expr(k, env)?;
                    map_key(&self.zonk(&t), env)?;
                    self.check_expr(v, env)?;
                }
                Ok(Ty::Dict(Box::new(Ty::Str), Box::new(Ty::Dyn)))
            }
            Expr::Range { start, end, .. } => {
                for bound in [start, end] {
                    let got = match self.check_expr(bound, env)? {
                        Ty::Num(k) => format!("{}: convert it with `int(x)`", k.name()),
                        Ty::Decimal => "decimal: convert it with `x.to_int()?`".into(),
                        _ => continue,
                    };
                    return Err(TypeError::Coded { code: "E0531", msg: format!("the bounds of a range are int, got {got}") });
                }
                Ok(Ty::List(Box::new(Ty::Int)))
            }
            Expr::ListComp { map, expr, pattern, iter, cond } => {
                let it = self.check_expr(iter, env)?;
                let mut inner = env.clone();
                let item = match (self.zonk(&it), pattern) {
                    (Ty::Dict(k, v), Pattern::Tuple(_)) => Ty::Tuple(vec![*k, *v]),
                    (t, _) => item_ty(&t, env),
                };
                if let Some(msg) = crate::patterns::never(pattern, &item, env, true) {
                    return Err(TypeError::Coded { code: "E0515", msg });
                }
                for (n, t) in crate::patterns::bindings(pattern, &item, env).unwrap_or_default() {
                    match t {
                        Ty::Dyn => inner.bind_dyn(&n),
                        t => inner.bind_propagated(&n, t),
                    }
                }
                if let Some(c) = cond {
                    self.check_expr(c, &inner)?;
                }
                let t = self.check_expr(expr, &inner)?;
                match (self.zonk(&t), map) {
                    (Ty::Tuple(kv), true) if kv.len() == 2 => {
                        map_key(&kv[0], env)?;
                        Ok(Ty::Dict(Box::new(Ty::Str), Box::new(reliable(&kv[1], env))))
                    }
                    (t, _) => Ok(Ty::List(Box::new(reliable(&t, env)))),
                }
            }
            Expr::Lambda { params, types, body, def } => {
                Ok(self.lambda(params, types.as_deref(), body, def.as_deref(), None, env))
            }
            Expr::Index { base, index } => self.index_ty(base, index, env),
            Expr::Slice { base, start, end, .. } => self.slice_ty(base, [start, end], env),
            Expr::MultiIndex { base, items } => self.multi_index_ty(base, items, env),
            // `Ponto.norma`: o método, com `self` como primeiro parâmetro.
            Expr::Field { base, name } if env.type_method(base, name).is_some() => {
                Ok(env.type_method(base, name).unwrap_or(Ty::Dyn))
            }
            Expr::Field { base, name } => {
                let b = self.check_expr(base, env)?;
                let b = self.zonk(&b);
                let t = match self.field_ty(&b, name, env)? {
                    None => self.native_field(base, &b, name, env)?,
                    t => t,
                };
                Ok(t.map_or(Ty::Dyn, |t| reliable(&t, env)))
            }

            Expr::Unary { op, expr } => {
                let t = self.check_expr(expr, env)?;
                match op {
                    // `-x` só faz sentido em numéricos. `-true`/`-"s"` é erro (o runtime
                    // também o rejeita). Var/Dyn ficam permissivos (gradual, sem falsos +).
                    UnOp::Neg => {
                        let r = self.resolve(&t);
                        match r {
                            Ty::Named(n) if env.is_native(&n) => Ok(Ty::Dyn),
                            Ty::Int | Ty::Float | Ty::Decimal | Ty::Dyn | Ty::Var(_) | Ty::Tensor(..) => Ok(r),
                            Ty::Num(k) if k.range().0 != 0 || !k.is_int() => Ok(r),
                            Ty::Num(k) => Err(TypeError::Annotated {
                                msg: format!("invalid operation: `-` on {}, which has no negative values", k.name()),
                            }),
                            r if is_column(&r, env) => Ok(r),
                            other => Err(TypeError::Mismatch {
                                expected: Ty::Float,
                                found: other,
                            }),
                        }
                    }
                    UnOp::Not if is_column(&self.resolve(&t), env) => Ok(self.resolve(&t)),
                    // Um `dyn` pode ser uma `Column`, e então `!x` também o é.
                    UnOp::Not if self.resolve(&t) == Ty::Dyn => Ok(Ty::Dyn),
                    UnOp::Not => {
                        self.unify(&t, &Ty::Bool)?;
                        Ok(Ty::Bool)
                    }
                    UnOp::BitNot => match self.resolve(&t) {
                        t if is_integer(&t) => Ok(t),
                        Ty::Named(n) if env.is_native(&n) => Ok(Ty::Dyn),
                        t if solid(&t, env) => {
                            Err(TypeError::Annotated { msg: format!("invalid operation: `~` on {}", display_ty(&t)) })
                        }
                        _ => Ok(Ty::Dyn),
                    },
                }
            }

            // `x |> f(y)` é `f(x, y)`.
            Expr::Binary { op: BinOp::Pipe, left, right } => {
                let (callee, rest) = match right.as_ref() {
                    Expr::Call { callee, args } => (callee.clone(), args.as_slice()),
                    f => (Box::new(f.clone()), &[][..]),
                };
                let args = std::iter::once(CallArg::Positional((**left).clone())).chain(rest.iter().cloned()).collect();
                self.check_expr(&Expr::Call { callee, args }, env)
            }

            Expr::Binary { op, left, right } => {
                let lt = self.check_expr(left, env)?;
                let rt = self.check_expr(right, env)?;
                // Um `char` é, em runtime, uma string.
                let as_str = |t: Ty| if t == Ty::Char { Ty::Str } else { t };
                let (lt, rt) = (as_str(self.resolve(&lt)), as_str(self.resolve(&rt)));
                if let (BinOp::Eq | BinOp::Ne, Ty::Named(a), Ty::Named(b)) = (op, &lt, &rt) {
                    if is_secret(a) && is_secret(b) {
                        let msg = format!(
                            "invalid operation `{}` between {a} and {b} (compare secret keys with `crypto.equal(a, b)`)",
                            op_symbol(op)
                        );
                        return Err(TypeError::Annotated { msg });
                    }
                }
                if is_column(&lt, env) || is_column(&rt, env) {
                    return column_op(op, &self.zonk(&lt), &self.zonk(&rt), env);
                }
                // `Tensor` e os outros têm operadores próprios.
                let own_operators = |t: &Ty| matches!(t, Ty::Named(n) if env.is_native(n));
                if (own_operators(&lt) || own_operators(&rt)) && !matches!(op, BinOp::And | BinOp::Or | BinOp::In) {
                    return Ok(Ty::Dyn);
                }
                if let Some(t) = self.decimal_op(op, (&lt, left), (&rt, right), env)? {
                    return Ok(t);
                }
                if let Some(t) = self.num_op(op, (&lt, left), (&rt, right), env)? {
                    return Ok(t);
                }
                let arith = matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow);
                let order = matches!(op, BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge);
                // `xs + ys`: a lista das duas.
                if let (BinOp::Add, Ty::List(a), Ty::List(b)) = (op, &lt, &rt) {
                    for (ours, t, other) in [(&lt, a, right), (&rt, b, left)] {
                        if has_num(t) && a != b && num::adapts(other) {
                            return self.fits(ours, other, env).map(|()| ours.clone());
                        }
                    }
                    return Ok(Ty::List(Box::new(common(&[(**a).clone(), (**b).clone()], env))));
                }
                if (arith || order) && (no_operators(&lt) || no_operators(&rt)) {
                    // Um lado `Dyn` pode ser um objecto da stdlib com aritmética própria.
                    if [&lt, &rt].iter().all(|t| solid(t, env)) {
                        return Err(TypeError::Annotated {
                            msg: format!(
                                "invalid operation `{}` between {} and {}",
                                op_symbol(op),
                                display_ty(&self.zonk(&lt)),
                                display_ty(&self.zonk(&rt))
                            ),
                        });
                    }
                    return Ok(if order { Ty::Bool } else { Ty::Dyn });
                }
                // `"total: " + 5`: a mensagem do runtime, com o operador e os dois tipos.
                if arith {
                    let prim = |t: &Ty| matches!(t, Ty::Int | Ty::Float | Ty::Bool | Ty::Str);
                    if prim(&lt) && prim(&rt) && lt != rt && numeric_widen(&lt, &rt).is_none() {
                        return Err(TypeError::Annotated {
                            msg: format!(
                                "invalid operation `{}` between {} and {}",
                                op_symbol(op),
                                display_ty(&lt),
                                display_ty(&rt)
                            ),
                        });
                    }
                }
                // `"3".to_int() * 2`: o que falta é abrir o `Result`.
                if !matches!(op, BinOp::Eq | BinOp::Ne) {
                    let (l, r) = (self.zonk(&lt), self.zonk(&rt));
                    let other = match (&l, &r) {
                        (Ty::Result(..), o) | (o, Ty::Result(..)) => Some(o),
                        _ => None,
                    };
                    if other.is_some_and(|o| !matches!(o, Ty::Dyn | Ty::Var(_))) {
                        let msg = format!(
                            "invalid operation `{}` between {} and {}: take the value out of the Result first, with `?`, `match` or `unwrap_or`",
                            op_symbol(op),
                            display_ty(&l),
                            display_ty(&r)
                        );
                        return Err(TypeError::Annotated { msg });
                    }
                }
                match op {
                    // @ exige tensores (mesmo elemento) dos dois lados; valida a forma
                    // (matmul 2D `[m,k] @ [k,n] -> [m,n]`) de modo gradual.
                    BinOp::MatMul => {
                        let elem = self.fresh();
                        // forma vazia aqui → o unify não compara formas (gradual).
                        self.unify(&lt, &Ty::Tensor(Box::new(elem.clone()), vec![]))?;
                        self.unify(&rt, &Ty::Tensor(Box::new(elem.clone()), vec![]))?;
                        let lt_r = self.resolve(&lt);
                        let rt_r = self.resolve(&rt);
                        let shape = crate::shape::matmul_shape(&lt_r, &rt_r)?;
                        Ok(Ty::Tensor(Box::new(self.resolve(&elem)), shape))
                    }
                    // `+`/`-`/`*`/`/`: elemento-a-elemento sobre tensores, com
                    // broadcasting ESTÁTICO (`shape::broadcast_dims` — o espelho do
                    // `linalg::ewise` do runtime). Tensor ⊗ Tensor unifica só os
                    // ELEMENTOS e difunde as formas (NÃO unify(lt, rt): a unificação
                    // exige formas iguais e rejeitaria `[2,3] + [3]`, que o runtime
                    // aceita). Tensor ⊗ escalar (int/float/dyn) promove: o resultado
                    // é o tensor — como a promoção rank-0 do runtime.
                    // No caminho não-tensor: `+` aceita numéricos OU concatenação de
                    // strings; `-`/`*`/`/` só numéricos. Var/Dyn ficam permissivos.
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                        let lr = self.resolve(&lt);
                        let rr = self.resolve(&rt);
                        match (&lr, &rr) {
                            (Ty::Tensor(le, ls), Ty::Tensor(re, rs)) => {
                                self.unify(le, re)?;
                                let shape = crate::shape::broadcast_dims(ls, rs)?;
                                Ok(Ty::Tensor(Box::new(self.resolve(le)), shape))
                            }
                            (Ty::Tensor(..), Ty::Int | Ty::Float | Ty::Dyn) => Ok(lr),
                            (Ty::Int | Ty::Float | Ty::Dyn, Ty::Tensor(..)) => Ok(rr),
                            (a, b) if numeric_widen(a, b).is_some() => Ok(Ty::Float),
                            _ => {
                                self.unify(&lt, &rt)?;
                                let r = self.resolve(&lt);
                                let bad = if matches!(op, BinOp::Add) {
                                    matches!(r, Ty::Bool)
                                } else {
                                    matches!(r, Ty::Bool | Ty::Str)
                                };
                                if bad {
                                    return Err(TypeError::Mismatch { expected: Ty::Int, found: r });
                                }
                                Ok(r)
                            }
                        }
                    }
                    // `%`/`**`: só numéricos escalares — o runtime NÃO tem kernel de
                    // tensor para estes operadores, por isso um operando tensor
                    // CONHECIDO é rejeitado aqui (nada de accept-but-crash).
                    BinOp::Mod | BinOp::Pow => {
                        let lr = self.resolve(&lt);
                        let rr = self.resolve(&rt);
                        if matches!(lr, Ty::Tensor(..)) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: lr });
                        }
                        if matches!(rr, Ty::Tensor(..)) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: rr });
                        }
                        if let Some(w) = numeric_widen(&lr, &rr) {
                            return Ok(w);
                        }
                        self.unify(&lt, &rt)?;
                        let r = self.resolve(&lt);
                        if matches!(r, Ty::Bool | Ty::Str) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: r });
                        }
                        Ok(r)
                    }
                    // Comparações devolvem bool. Em TENSORES: `<`/`>`/`<=`/`>=` são
                    // REJEITADOS estaticamente (o runtime não tem kernel de comparação
                    // — accept-but-crash fechado, como %/**); `==`/`!=` unificam só os
                    // ELEMENTOS (a igualdade estrutural de runtime compara qualquer
                    // par de shapes e devolve false — shape mismatch não é erro aqui).
                    BinOp::Eq | BinOp::Ne => {
                        if let (Ty::Tensor(le, _), Ty::Tensor(re, _)) = (&lt, &rt) {
                            self.unify(le, re)?;
                        }
                        if lt == Ty::Dyn || rt == Ty::Dyn {
                            return Ok(Ty::Dyn); // pode ser uma `Column`
                        }
                        // Entre tipos diferentes o resultado é `false`, e não um erro
                        // (também `b"GET" == "GET"`, por especificação: AEP-0041).
                        Ok(Ty::Bool)
                    }
                    BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                        let (lr, rr) = (self.resolve(&lt), self.resolve(&rt));
                        if matches!(lr, Ty::Tensor(..)) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: lr });
                        }
                        if matches!(rr, Ty::Tensor(..)) {
                            return Err(TypeError::Mismatch { expected: Ty::Int, found: rr });
                        }
                        if lr == Ty::Dyn || rr == Ty::Dyn {
                            return Ok(Ty::Dyn); // pode ser uma `Column`
                        }
                        if numeric_widen(&lr, &rr).is_some() {
                            return Ok(Ty::Bool);
                        }
                        self.unify(&lt, &rt)?;
                        Ok(Ty::Bool)
                    }
                    // Lógicos exigem bool dos dois lados.
                    BinOp::And | BinOp::Or => {
                        self.unify(&lt, &Ty::Bool)?;
                        self.unify(&rt, &Ty::Bool)?;
                        Ok(Ty::Bool)
                    }
                    // `num_op` já deu o tipo.
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => Ok(Ty::Dyn),
                    BinOp::Pipe => Ok(Ty::Dyn), // já se viu acima
                    // `a in b` — pertença; devolve sempre bool (o contentor fica gradual).
                    BinOp::In => {
                        // Um `decimal` e um `float` nunca são iguais: seria sempre falso.
                        let elem = match self.zonk(&rt) {
                            Ty::List(t) | Ty::Set(t) => *t,
                            _ => Ty::Dyn,
                        };
                        let typed = match right.as_ref() {
                            Expr::List(xs) | Expr::SetLit(xs) => xs.iter().any(|x| !num::untyped(x)),
                            _ => true,
                        };
                        if lt == Ty::Decimal && is_float(&elem) && typed || is_float(&lt) && elem == Ty::Decimal && !num::untyped(left) {
                            return Err(not_exact("in", &lt, &elem));
                        }
                        Ok(Ty::Bool)
                    }
                }
            }

            // O operador `?`: o operando tem de ser um Result<T, E>; devolve T.
            Expr::Try { expr } => {
                let inner = self.check_expr(expr, env)?;
                // Um parâmetro anotado `Result<…>`: é um `Result`, com o interior apagado.
                if env.is_result(&inner) {
                    return Ok(Ty::Dyn);
                }
                let t = self.fresh();
                let e2 = self.fresh();
                self.unify(&inner, &Ty::Result(Box::new(t.clone()), Box::new(e2)))?;
                Ok(self.resolve(&t))
            }

            // Chamada DIRETA a uma função de topo com anotações: os argumentos
            // posicionais cujo tipo é um primitivo conhecido têm de respeitar as
            // anotações primitivas (o runtime verifica o resto: E0554). O resultado é
            // o retorno anotado se for primitivo (o runtime garante-o: E0555).
            Expr::Call { callee, args } => {
                let sig = match callee.as_ref() {
                    Expr::Ident(fname, _) => env.fn_sig(fname).cloned().map(|s| (*fname, s)),
                    _ => None,
                };
                let Some((fname, sig)) = sig else {
                    // Chamada sem assinatura conhecida (`print(...)`, stdlib, closures):
                    // continua dinâmica, mas os argumentos são verificados.
                    if let Expr::Ident(n, _) = callee.as_ref() {
                        if let Some(to) = env.conversion(n) {
                            self.check_args(args, env)?;
                            return self.convert(&to, "", args, env);
                        }
                    }
                    if let Expr::Field { base, name } = callee.as_ref() {
                        return self.method_call(base, name, args, env);
                    }
                    // Uma variável anotada `fn(A) -> B`.
                    if let Expr::Ident(n, _) = callee.as_ref() {
                        if let Some(Ty::Func(ps, r)) = env.lookup(n).filter(|_| env.locals.contains(n.as_str())) {
                            return self.call_value(n, ps, *r, args, env);
                        }
                    } else {
                        // `f(1)(2)`, `(fn(x) => x)(3)`, `fs[0](x)`.
                        let f = self.check_expr(callee, env)?;
                        if let Ty::Func(ps, r) = self.zonk(&f) {
                            return self.call_value("<lambda>", ps, *r, args, env);
                        }
                    }
                    // As assinaturas da biblioteca verificam os argumentos elas próprias.
                    if let Expr::Ident(n, _) = callee.as_ref() {
                        if env.ctor_fields(n).is_none() {
                            if let Some(t) = self.builtin_call(n, args, env)? {
                                return Ok(t);
                            }
                        }
                    }
                    self.check_args(args, env)?;
                    // Construtor de uma variante de enum declarado (`Circulo(2.0)`): a
                    // aridade errada falha sempre em runtime (E0579), por isso é erro;
                    // um campo de tipo conhecido diferente do declarado corre (o runtime
                    // não o verifica), por isso é o aviso W0026 (AEP-0039 F3).
                    if let Expr::Ident(n, _) = callee.as_ref() {
                        if let Some((ename, fields)) = env.ctor_fields(n) {
                            if fields.len() != args.len() {
                                return Err(TypeError::Coded {
                                    code: "E0579",
                                    msg: format!(
                                        "enum constructor `{n}` (of `{ename}`) expects {} field(s), got {}",
                                        fields.len(),
                                        args.len()
                                    ),
                                });
                            }
                            for (i, (arg, decl)) in args.iter().zip(fields).enumerate() {
                                let CallArg::Positional(e) = arg else { continue };
                                if !env.is_known_expr(e) {
                                    continue;
                                }
                                let Ok(found) = self.check_expr(e, env) else { continue };
                                let found = self.resolve(&found);
                                if propagable(&found, env) && conflict(decl, &found, env) {
                                    self.warns.push((
                                        "W0026",
                                        format!(
                                            "field {} of `{n}` (enum `{ename}`) is declared {}, but this is {} (the runtime does not check enum fields; this becomes an error in a later edition)",
                                            i + 1,
                                            display_ty(decl),
                                            display_ty(&found)
                                        ),
                                    ));
                                }
                            }
                            return Ok(Ty::Named(ename.to_string()));
                        }
                    }
                    return Ok(Ty::Dyn);
                };
                self.call_sig(&fname, &sig, args, env)
            }
            _ => Ok(Ty::Dyn),
        }
    }

    /// O argumento `i` de `fname` contra o tipo do parâmetro, se se conhece.
    fn fit_arg(&mut self, fname: &str, i: usize, params: &[Option<Ty>], e: &Expr, env: &TypeEnv) -> Result<(), TypeError> {
        let Some(Some(expected)) = params.get(i) else { return Ok(()) };
        self.fits(expected, e, env).map_err(|err| match err {
            // `[1, "a"]` onde se pede `list<int>`: o elemento diz mais do que o todo.
            TypeError::Mismatch { found, .. } => TypeError::Annotated {
                msg: format!(
                    "argument {} of `{fname}` expects {}, found {}",
                    i + 1,
                    display_ty(expected),
                    describe_found(expected, &found, e)
                ),
            },
            err => err,
        })
    }

    /// Verifica os argumentos posicionais contra a assinatura e devolve o tipo do retorno.
    fn call_sig(&mut self, fname: &str, sig: &FnSig, args: &[CallArg], env: &TypeEnv) -> Result<Ty, TypeError> {
        let FnSig { params, ret, generics, ret_result } = sig;
        let positional = args.iter().take_while(|a| matches!(a, CallArg::Positional(_)));
        // Genéricos: cada chamada liga os seus `T` de novo (instanciação por
        // chamada). `pair(1, "x")` com `fn pair<T>(a: T, b: T)` é demonstrável.
        let mut bound: HashMap<String, Ty> = HashMap::new();
        for (i, arg) in positional.enumerate() {
            let CallArg::Positional(e) = arg else { break };
            // Um lambda verifica-se uma vez, já com o tipo que se espera dele (em `fits`).
            let fits = generics.is_empty() && matches!(params.get(i), Some(Some(_)));
            if fits && matches!(e, Expr::Lambda { .. }) {
                self.fit_arg(fname, i, params, e, env)?;
                continue;
            }
            let found = self.check_expr(e, env)?;
            let found = self.resolve(&found);
            if !generics.is_empty() {
                if let Some(Some(pat)) = params.get(i) {
                    // Um primitivo nunca satisfaz um contrato (o runtime só
                    // aceita structs com os métodos): `T: Show` com `3` falha.
                    if let Ty::Named(n) = pat {
                        if generics.iter().any(|(g, has_bounds)| g == n && *has_bounds)
                            && concrete_prim(&found)
                        {
                            return Err(TypeError::Annotated {
                                msg: format!(
                                    "argument {} of `{fname}`: {} does not satisfy the bounds of type parameter `{n}` (a contract is satisfied only by a struct with its methods)",
                                    i + 1,
                                    display_ty(&found)
                                ),
                            });
                        }
                    }
                    if let Err((n, was, now)) = bind_generics(pat, &found, generics, &mut bound) {
                        return Err(TypeError::Annotated {
                            msg: format!(
                                "argument {} of `{fname}`: type parameter `{n}` is {} from an earlier argument, found {}",
                                i + 1,
                                display_ty(&was),
                                display_ty(&now)
                            ),
                        });
                    }
                }
                continue;
            }
            // Só um literal de contentor diz mais do que o seu tipo; voltar a verificar o resto custava o dobro
            // por cada nível de `f(f(f(x)))`.
            let literal = matches!(e, Expr::List(_) | Expr::SetLit(_) | Expr::Map(_) | Expr::Tuple(_));
            if literal || matches!(params.get(i), Some(Some(t)) if conflict(t, &self.zonk(&found), env)) {
                self.fit_arg(fname, i, params, e, env)?;
            }
        }
        // Os argumentos por nome ainda não se comparam com a assinatura.
        for a in args.iter().filter(|a| matches!(a, CallArg::Named(..))) {
            self.check_expr(a.expr(), env)?;
        }
        let ret = match (ret, generics.is_empty()) {
            (Some(r), false) => Some(instantiate(r, &bound)),
            _ => ret.clone(),
        };
        // Um retorno struct/enum declarado também é garantido pelo runtime (E0555).
        // `-> Result<T, E>`: o runtime garante que é um `Result` (E0555), mas não o
        // que está dentro — o `T`/`E` só existem em modo "soft".
        Ok(match ret.map(|t| env.peel(&t).clone()) {
            Some(t) if propagable(&t, env) => t,
            Some(t) if env.is_result(&t) => match (ret_result, env.is_soft()) {
                (Some((ok, err)), true) => Ty::Result(Box::new(ok.clone()), Box::new(err.clone())),
                _ => Ty::Result(Box::new(Ty::Dyn), Box::new(Ty::Dyn)),
            },
            _ => Ty::Dyn,
        })
    }
}

/// O tipo encontrado num argumento: para um literal de contentor, o do elemento errado.
pub(crate) fn describe_found(expected: &Ty, found: &Ty, arg: &Expr) -> String {
    let what = match (expected, arg) {
        (Ty::List(_), Expr::List(_)) => "a list with an element of type ",
        (Ty::Set(_), Expr::SetLit(_)) => "a set with an element of type ",
        (Ty::Tuple(ts), Expr::Tuple(xs)) if ts.len() == xs.len() => "a tuple with an element of type ",
        (Ty::Dict(..), Expr::Map(_)) => "a map with a value of type ",
        _ => "",
    };
    format!("{what}{}", display_ty(found))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn um_escopo_so_copia_o_que_mudou() {
        let mut global = TypeEnv::new();
        for i in 0..100 {
            global.define(&format!("f{i}"), Ty::Dyn);
            global.define_fn(&format!("f{i}"), vec![], Some(Ty::Int));
        }
        global.share_globals();
        let mut scope = global.clone();
        scope.bind_annotated("f1", Ty::Str);
        scope.bind_dyn("x");
        let inner = scope.clone();
        // o custo de uma cópia são os nomes locais, e não os do programa.
        assert!(Rc::ptr_eq(&inner.vars.shared, &global.vars.shared));
        assert!(Rc::ptr_eq(&inner.fns.shared, &global.fns.shared));
        assert_eq!((inner.vars.local.len(), inner.fns.local.len()), (2, 1));
        // o local sombreia a função, e só no seu escopo.
        assert_eq!(inner.lookup("f1"), Some(Ty::Str));
        assert!(inner.fn_sig("f1").is_none() && inner.fn_sig("f2").is_some());
        assert_eq!(global.lookup("f1"), Some(Ty::Dyn));
        assert!(global.fn_sig("f1").is_some() && global.lookup("x").is_none());
    }
}
