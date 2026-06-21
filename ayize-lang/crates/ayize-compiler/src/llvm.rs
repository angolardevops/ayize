//! Backend compilado: um **JIT de um subset numérico** via LLVM (inkwell).
//!
//! Compila funções sobre `int` (i64) e `float` (f64), **structs** (campos numéricos +
//! métodos com `self`), com aritmética, comparações, `if`/`else`, `let`/mutação,
//! `while`/`loop` (+`break`/`continue`) e chamadas/recursão para **código nativo**, e
//! executa `main` por JIT. Fora do subset (strings, listas, `?`, structs com campos
//! não-numéricos, …) → `None`, e o chamador cai no interpretador (modo híbrido).
//!
//! Tipos: cada valor é `i64` ou `f64` (`Val`). Os parâmetros e o retorno de cada função
//! vêm das **anotações** (`int`/`float`; sem anotação = `int`). Numa operação mista
//! int×float, o int é promovido a float — **a mesma coerção do interpretador**.
//!
//! A aritmética inteira é **verificada**: `+`/`-`/`*` (overflow) e `/`/`%` (divisão por
//! zero e `MIN/-1`) acumulam num flag global; se disparar, `run_main` devolve `None` e o
//! interpretador reporta `E0521`/`E0501`. O `float` usa `fadd`…`fdiv`/`fcmp` (sem guarda).

use ayize_parser::ast::{BinOp, Block, Expr, Pattern, Program, Stmt, Type, UnOp};
use ayize_parser::Parser;
use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::passes::PassBuilderOptions;
use inkwell::targets::{CodeModel, InitializationConfig, RelocMode, Target, TargetMachine};
use inkwell::types::{BasicTypeEnum, StructType};
use inkwell::values::{BasicMetadataValueEnum, FloatValue, FunctionValue, IntValue, PointerValue};
use inkwell::{AddressSpace, FloatPredicate, IntPredicate, OptimizationLevel};
use std::cell::RefCell;
use std::collections::HashMap;

/// O resultado de correr `main()` por JIT — inteiro ou float, conforme o tipo de retorno.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JitValue {
    Int(i64),
    Float(f64),
}

/// Compila o programa e corre `main()` por JIT. `None` se algo estiver fora do subset.
pub fn jit_main(src: &str) -> Option<JitValue> {
    let toks = ayize_lexer::tokenize(src).ok()?;
    let prog = Parser::new(toks).with_src(src).parse_program().ok()?;
    let context = Context::create();
    let cg = Codegen::new(&context, &prog)?;
    cg.run_main()
}

/// Um valor gerado: inteiro (`i64`), float (`f64`) ou um **struct** (ponteiro para a
/// memória do struct + índice do tipo no registo). Structs têm semântica de referência
/// (partilham o ponteiro), como o `Rc` do interpretador.
#[derive(Clone, Copy)]
enum Val<'ctx> {
    I(IntValue<'ctx>),
    F(FloatValue<'ctx>),
    S(PointerValue<'ctx>, u32),
    /// Um **tuplo** (por-valor, imutável, elementos escalares): ponteiro para a `alloca`
    /// que guarda o agregado LLVM + o índice da sua *forma* (kinds dos elementos) no
    /// registo `tuple_shapes`. Imutável → a `alloca` é só uma cópia local; não há
    /// semântica de referência (ao contrário dos structs).
    T(PointerValue<'ctx>, u32),
}
impl Val<'_> {
    fn is_float(&self) -> bool {
        matches!(self, Val::F(_))
    }
}

/// O tipo de uma variável/parâmetro (cabe num `Copy`).
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Scalar(bool), // is_float
    Struct(u32),  // índice no registo de structs
    Tuple(u32),   // índice no registo `tuple_shapes` (formas de tuplo)
}

/// Variáveis em escopo: nome → (ponteiro, tipo). Para escalares o ponteiro é a `alloca`
/// (load/store); para structs é o próprio ponteiro para a memória do struct.
type Scope<'ctx> = HashMap<String, (PointerValue<'ctx>, Slot)>;
/// Pilha de ciclos: `(bloco de continuação, bloco de saída)` para `continue`/`break`.
type Loops<'ctx> = Vec<(BasicBlock<'ctx>, BasicBlock<'ctx>)>;

/// Classifica uma anotação num `Slot`: float/int (escalares), ou um struct registado.
/// `None` se for um tipo fora do subset (string, lista, struct não-compilável).
fn classify_ty(struct_idx: &HashMap<String, u32>, t: Option<&Type>) -> Option<Slot> {
    match t {
        None => Some(Slot::Scalar(false)), // sem anotação = int
        Some(Type::Named(n)) if n == "float" || n == "f64" || n == "f32" => {
            Some(Slot::Scalar(true))
        }
        Some(Type::Named(n)) if n == "int" => Some(Slot::Scalar(false)),
        Some(Type::Named(n)) => struct_idx.get(n).map(|&i| Slot::Struct(i)),
        _ => None,
    }
}

/// Um struct registado: nome, o tipo LLVM + os campos `(nome, é float?)` por ordem.
struct StructDef<'ctx> {
    name: String,
    llvm: StructType<'ctx>,
    fields: Vec<(String, bool)>,
}

struct Codegen<'ctx> {
    ctx: &'ctx Context,
    module: Module<'ctx>,
    builder: Builder<'ctx>,
    funcs: HashMap<String, FunctionValue<'ctx>>,
    /// Assinatura de cada função/método: `(tipos dos parâmetros, retorno é float?)`.
    /// Métodos são indexados por `"Tipo.metodo"` e têm `self` (um struct) como 1º param.
    sigs: HashMap<String, (Vec<Slot>, bool)>,
    /// Structs compiláveis (campos numéricos), por índice; + mapa nome→índice.
    structs: Vec<StructDef<'ctx>>,
    struct_idx: HashMap<String, u32>,
    /// Formas de tuplo descobertas durante o *lowering*: cada entrada é a lista dos
    /// kinds (`is_float`) dos elementos, por ordem. O índice nesta lista é o que um
    /// `Slot::Tuple`/`Val::T` carrega — mantém-nos `Copy` apesar de o tamanho variar.
    /// `RefCell` porque os corpos baixam-se sob `&self`.
    tuple_shapes: RefCell<Vec<Vec<bool>>>,
    /// Flag global `i32` de overflow/erro de divisão (ver `checked`/`checked_div`).
    overflow: PointerValue<'ctx>,
}

impl<'ctx> Codegen<'ctx> {
    fn new(ctx: &'ctx Context, prog: &Program) -> Option<Self> {
        let module = ctx.create_module("ayize");
        let builder = ctx.create_builder();
        let (i64t, f64t, i32t) = (ctx.i64_type(), ctx.f64_type(), ctx.i32_type());
        let ptr_t = ctx.ptr_type(AddressSpace::default());

        // 0) regista os structs com campos NUMÉRICOS (int/float). Um tipo com campo
        //    não-numérico não é registado → qualquer uso dele falha a compilação (None).
        let mut structs: Vec<StructDef> = Vec::new();
        let mut struct_idx: HashMap<String, u32> = HashMap::new();
        for t in &prog.types {
            let mut fields = Vec::new();
            let mut tys = Vec::new();
            let mut ok = true;
            for fld in &t.fields {
                match classify_ty(&HashMap::new(), fld.ty.as_ref()) {
                    Some(Slot::Scalar(isf)) => {
                        fields.push((fld.name.clone(), isf));
                        tys.push(if isf { f64t.into() } else { i64t.into() });
                    }
                    _ => {
                        ok = false; // campo não-numérico (string/lista/struct) → não compilável
                        break;
                    }
                }
            }
            if ok {
                struct_idx.insert(t.name.clone(), structs.len() as u32);
                structs.push(StructDef {
                    name: t.name.clone(),
                    llvm: ctx.struct_type(&tys, false),
                    fields,
                });
            }
        }

        // tipo LLVM (param) de um Slot.
        let slot_ty = |s: Slot| -> inkwell::types::BasicMetadataTypeEnum {
            match s {
                Slot::Scalar(true) => f64t.into(),
                Slot::Scalar(false) => i64t.into(),
                // structs e tuplos passam por ponteiro; tuplos não são, porém, anotáveis
                // como tipo (não há sintaxe), por isso nunca chegam aqui via `classify_ty`.
                Slot::Struct(_) | Slot::Tuple(_) => ptr_t.into(),
            }
        };

        let mut funcs = HashMap::new();
        let mut sigs = HashMap::new();

        // 1) declara funções de topo (params/ret pelas anotações; struct→ponteiro).
        for f in &prog.functions {
            let pslots = f
                .params
                .iter()
                .map(|p| classify_ty(&struct_idx, p.ty.as_ref()))
                .collect::<Option<Vec<Slot>>>()?;
            let rfloat = match classify_ty(&struct_idx, f.ret.as_ref())? {
                Slot::Scalar(b) => b,
                // retornar struct (alloca local) → dangling; tuplo não é anotável.
                Slot::Struct(_) | Slot::Tuple(_) => return None,
            };
            let params: Vec<_> = pslots.iter().map(|&s| slot_ty(s)).collect();
            let fty = if rfloat {
                f64t.fn_type(&params, false)
            } else {
                i64t.fn_type(&params, false)
            };
            funcs.insert(f.name.clone(), module.add_function(&f.name, fty, None));
            sigs.insert(f.name.clone(), (pslots, rfloat));
        }
        // 2) declara métodos "Tipo.metodo": self (ponteiro ao struct) é o 1º param.
        for t in &prog.types {
            let Some(&tidx) = struct_idx.get(&t.name) else {
                continue;
            };
            for m in &t.methods {
                if m.params.is_empty() {
                    return None; // método sem `self`
                }
                let mut pslots = vec![Slot::Struct(tidx)]; // self
                for p in &m.params[1..] {
                    pslots.push(classify_ty(&struct_idx, p.ty.as_ref())?);
                }
                let rfloat = match classify_ty(&struct_idx, m.ret.as_ref())? {
                    Slot::Scalar(b) => b,
                    Slot::Struct(_) | Slot::Tuple(_) => return None,
                };
                let params: Vec<_> = pslots.iter().map(|&s| slot_ty(s)).collect();
                let fty = if rfloat {
                    f64t.fn_type(&params, false)
                } else {
                    i64t.fn_type(&params, false)
                };
                let fname = format!("{}.{}", t.name, m.name);
                funcs.insert(fname.clone(), module.add_function(&fname, fty, None));
                sigs.insert(fname, (pslots, rfloat));
            }
        }

        // flag de overflow + getter para o ler após o JIT.
        let ovf_global = module.add_global(i32t, None, "ayize_overflow");
        ovf_global.set_initializer(&i32t.const_zero());
        let overflow = ovf_global.as_pointer_value();
        let getfn = module.add_function("ayize_overflow_get", i32t.fn_type(&[], false), None);
        let gbb = ctx.append_basic_block(getfn, "entry");
        builder.position_at_end(gbb);
        let loaded = builder
            .build_load(i32t, overflow, "v")
            .ok()?
            .into_int_value();
        builder.build_return(Some(&loaded)).ok()?;

        let cg = Codegen {
            ctx,
            module,
            builder,
            funcs,
            sigs,
            structs,
            struct_idx,
            tuple_shapes: RefCell::new(Vec::new()),
            overflow,
        };

        // 3) gera os corpos: funções de topo + métodos.
        for f in &prog.functions {
            cg.gen_function(&f.name, f)?;
        }
        for t in &prog.types {
            if !cg.struct_idx.contains_key(&t.name) {
                continue;
            }
            for m in &t.methods {
                cg.gen_function(&format!("{}.{}", t.name, m.name), m)?;
            }
        }

        cg.module.verify().ok()?;
        Some(cg)
    }

    /// Gera o corpo de uma função/método (entrada, params no escopo, statements).
    fn gen_function(&self, fname: &str, f: &ayize_parser::ast::Function) -> Option<()> {
        let fv = *self.funcs.get(fname)?;
        let (pslots, rfloat) = self.sigs.get(fname)?.clone();
        let entry = self.ctx.append_basic_block(fv, "entry");
        self.builder.position_at_end(entry);
        let mut scope: Scope = HashMap::new();
        for (i, p) in f.params.iter().enumerate() {
            let slot = pslots[i];
            let val = fv.get_nth_param(i as u32)?;
            match slot {
                Slot::Scalar(isf) => {
                    let ptr = self.entry_alloca(fv, &p.name, isf);
                    if isf {
                        self.builder.build_store(ptr, val.into_float_value()).ok()?;
                    } else {
                        self.builder.build_store(ptr, val.into_int_value()).ok()?;
                    }
                    scope.insert(p.name.clone(), (ptr, slot));
                }
                // struct: o parâmetro JÁ é o ponteiro para a memória do struct.
                Slot::Struct(_) => {
                    scope.insert(p.name.clone(), (val.into_pointer_value(), slot));
                }
                // tuplos não são anotáveis como tipo → nunca são parâmetros (classify_ty
                // nunca devolve Slot::Tuple). Defensivo: fora do subset.
                Slot::Tuple(_) => return None,
            }
        }
        let mut loops: Loops = Vec::new();
        if !self.gen_block(&f.body, fv, &mut scope, &mut loops, rfloat)? {
            return None; // algum caminho não retorna
        }
        Some(())
    }

    fn entry_alloca(
        &self,
        func: FunctionValue<'ctx>,
        name: &str,
        is_float: bool,
    ) -> PointerValue<'ctx> {
        let entry = func.get_first_basic_block().expect("bloco de entrada");
        let tmp = self.ctx.create_builder();
        match entry.get_first_instruction() {
            Some(first) => tmp.position_before(&first),
            None => tmp.position_at_end(entry),
        }
        if is_float {
            tmp.build_alloca(self.ctx.f64_type(), name).expect("alloca")
        } else {
            tmp.build_alloca(self.ctx.i64_type(), name).expect("alloca")
        }
    }

    /// Promove um `Val` para o tipo pretendido. Int→float é a coerção do interpretador;
    /// float→int não é seguro → `None`.
    fn coerce(&self, v: Val<'ctx>, want_float: bool) -> Option<Val<'ctx>> {
        match (v, want_float) {
            (Val::I(_), false) | (Val::F(_), true) => Some(v),
            (Val::I(i), true) => Some(Val::F(
                self.builder
                    .build_signed_int_to_float(i, self.ctx.f64_type(), "sitofp")
                    .ok()?,
            )),
            (Val::F(_), false) => None,
            (Val::S(..), _) | (Val::T(..), _) => None, // struct/tuplo não são escalares
        }
    }

    fn gen_block(
        &self,
        block: &Block,
        func: FunctionValue<'ctx>,
        scope: &mut Scope<'ctx>,
        loops: &mut Loops<'ctx>,
        ret_float: bool,
    ) -> Option<bool> {
        for sp in block {
            match &sp.node {
                Stmt::Return(Some(e)) => {
                    let v = self.coerce(self.gen_expr(e, scope)?, ret_float)?;
                    match v {
                        Val::I(i) => self.builder.build_return(Some(&i)).ok()?,
                        Val::F(f) => self.builder.build_return(Some(&f)).ok()?,
                        // funções não retornam structs nem tuplos no subset (o tipo de
                        // retorno vem da anotação e não há sintaxe de tipo tuplo).
                        Val::S(..) | Val::T(..) => return None,
                    };
                    return Some(true);
                }
                Stmt::Let { name, value, .. } => match self.gen_expr(value, scope)? {
                    // struct: o nome passa a apontar para a MESMA memória (referência, como o Rc).
                    Val::S(ptr, idx) => {
                        scope.insert(name.clone(), (ptr, Slot::Struct(idx)));
                    }
                    // tuplo: imutável; o nome liga à `alloca` que guarda o agregado.
                    Val::T(ptr, shape) => {
                        scope.insert(name.clone(), (ptr, Slot::Tuple(shape)));
                    }
                    scalar => {
                        let isf = scalar.is_float();
                        let ptr = self.entry_alloca(func, name, isf);
                        self.store(ptr, scalar)?;
                        scope.insert(name.clone(), (ptr, Slot::Scalar(isf)));
                    }
                },
                // `let (a, b, ...) = tuplo` — desempacota um tuplo escalar nas variáveis.
                // O valor TEM de ser um tuplo (no subset) com a aridade exacta; cada
                // elemento extraído fica numa `alloca` escalar própria. Outros valores
                // (listas, etc.) → fallback ao interpretador.
                Stmt::LetTuple { names, value } => {
                    let (ptr, shape) = match self.gen_expr(value, scope)? {
                        Val::T(p, s) => (p, s),
                        _ => return None,
                    };
                    let (len, _) = self.tuple_elem(shape, 0)?;
                    if len != names.len() {
                        return None; // aridade não bate → fallback (o interp reporta o erro)
                    }
                    for (i, name) in names.iter().enumerate() {
                        let v = self.tuple_extract(ptr, shape, i)?;
                        let isf = v.is_float();
                        let aptr = self.entry_alloca(func, name, isf);
                        self.store(aptr, v)?;
                        scope.insert(name.clone(), (aptr, Slot::Scalar(isf)));
                    }
                }
                Stmt::Assign { name, value } => {
                    let entry = *scope.get(name)?;
                    match entry.1 {
                        Slot::Scalar(isf) => {
                            let v = self.coerce(self.gen_expr(value, scope)?, isf)?;
                            self.store(entry.0, v)?;
                        }
                        Slot::Struct(idx) => match self.gen_expr(value, scope)? {
                            Val::S(np, ni) if ni == idx => {
                                scope.insert(name.clone(), (np, entry.1));
                            }
                            _ => return None,
                        },
                        // reatribuir um tuplo: liga à nova `alloca`, com a forma idêntica.
                        Slot::Tuple(shape) => match self.gen_expr(value, scope)? {
                            Val::T(np, ns) if ns == shape => {
                                scope.insert(name.clone(), (np, entry.1));
                            }
                            _ => return None,
                        },
                    }
                }
                Stmt::SetField {
                    object,
                    field,
                    value,
                } => {
                    let (ptr, idx) = match self.gen_expr(object, scope)? {
                        Val::S(p, i) => (p, i),
                        _ => return None,
                    };
                    let (fidx, isf) = self.field_info(idx, field)?;
                    let v = self.coerce(self.gen_expr(value, scope)?, isf)?;
                    let fptr = self.struct_gep(ptr, idx, fidx)?;
                    self.store(fptr, v)?;
                }
                Stmt::If {
                    cond,
                    then_block,
                    else_block,
                } => {
                    let c = self.gen_cond(cond, scope)?;
                    let has_else = else_block.is_some();
                    let then_bb = self.ctx.append_basic_block(func, "then");
                    let cont_bb = self.ctx.append_basic_block(func, "cont");
                    let else_bb = if has_else {
                        self.ctx.append_basic_block(func, "else")
                    } else {
                        cont_bb
                    };
                    self.builder
                        .build_conditional_branch(c, then_bb, else_bb)
                        .ok()?;

                    self.builder.position_at_end(then_bb);
                    let mut then_scope = scope.clone();
                    let t_term =
                        self.gen_block(then_block, func, &mut then_scope, loops, ret_float)?;
                    if !t_term {
                        self.builder.build_unconditional_branch(cont_bb).ok()?;
                    }
                    let mut e_term = false;
                    if let Some(eb) = else_block {
                        self.builder.position_at_end(else_bb);
                        let mut else_scope = scope.clone();
                        e_term = self.gen_block(eb, func, &mut else_scope, loops, ret_float)?;
                        if !e_term {
                            self.builder.build_unconditional_branch(cont_bb).ok()?;
                        }
                    }
                    if has_else && t_term && e_term {
                        unsafe { cont_bb.delete().ok()? };
                        return Some(true);
                    }
                    self.builder.position_at_end(cont_bb);
                }
                Stmt::While { cond, body } => {
                    let head = self.ctx.append_basic_block(func, "while.head");
                    let body_bb = self.ctx.append_basic_block(func, "while.body");
                    let exit = self.ctx.append_basic_block(func, "while.exit");
                    self.builder.build_unconditional_branch(head).ok()?;
                    self.builder.position_at_end(head);
                    let c = self.gen_cond(cond, scope)?;
                    self.builder
                        .build_conditional_branch(c, body_bb, exit)
                        .ok()?;
                    self.builder.position_at_end(body_bb);
                    loops.push((head, exit));
                    let mut body_scope = scope.clone();
                    let term = self.gen_block(body, func, &mut body_scope, loops, ret_float)?;
                    loops.pop();
                    if !term {
                        self.builder.build_unconditional_branch(head).ok()?;
                    }
                    self.builder.position_at_end(exit);
                }
                Stmt::Loop { body } => {
                    let body_bb = self.ctx.append_basic_block(func, "loop.body");
                    let exit = self.ctx.append_basic_block(func, "loop.exit");
                    self.builder.build_unconditional_branch(body_bb).ok()?;
                    self.builder.position_at_end(body_bb);
                    loops.push((body_bb, exit));
                    let mut body_scope = scope.clone();
                    let term = self.gen_block(body, func, &mut body_scope, loops, ret_float)?;
                    loops.pop();
                    if !term {
                        self.builder.build_unconditional_branch(body_bb).ok()?;
                    }
                    self.builder.position_at_end(exit);
                }
                Stmt::Break => {
                    let (_, exit) = *loops.last()?;
                    self.builder.build_unconditional_branch(exit).ok()?;
                    return Some(true);
                }
                Stmt::Continue => {
                    let (head, _) = *loops.last()?;
                    self.builder.build_unconditional_branch(head).ok()?;
                    return Some(true);
                }
                // Expressão como statement (ex.: uma chamada de método pelos efeitos): avalia
                // e descarta o valor.
                Stmt::Expr(e) => {
                    self.gen_expr(e, scope)?;
                }
                // `match` sobre um inteiro/bool com um catch-all (`_`/nome) → cadeia de
                // comparações + saltos. Fora do subset (padrões string, sem catch-all,
                // scrutinee não-inteiro) → fallback ao interpretador.
                Stmt::Match { scrutinee, arms } => {
                    let has_catchall = arms
                        .iter()
                        .any(|a| matches!(a.pattern, Pattern::Wildcard | Pattern::Binding(_)));
                    let any_str = arms.iter().any(|a| matches!(a.pattern, Pattern::Str(_)));
                    if !has_catchall || any_str {
                        return None; // não dá para garantir exaustividade/strings no nativo
                    }
                    let scrut = match self.gen_expr(scrutinee, scope)? {
                        Val::I(i) => i,
                        _ => return None,
                    };
                    let after = self.ctx.append_basic_block(func, "match.after");
                    let i64t = self.ctx.i64_type();
                    let mut any_fallthrough = false; // algum braço chega a `after`?
                    for arm in arms {
                        // valor do padrão literal (int/bool); catch-all sai do loop.
                        let lit = match &arm.pattern {
                            Pattern::Int(n) => i64t.const_int(*n as u64, true),
                            Pattern::Bool(b) => i64t.const_int(u64::from(*b), false),
                            Pattern::Wildcard | Pattern::Binding(_) => {
                                let mut body_scope = scope.clone();
                                if let Pattern::Binding(name) = &arm.pattern {
                                    let ptr = self.entry_alloca(func, name, false);
                                    self.builder.build_store(ptr, scrut).ok()?;
                                    body_scope.insert(name.clone(), (ptr, Slot::Scalar(false)));
                                }
                                let term =
                                    self.gen_block(&arm.body, func, &mut body_scope, loops, ret_float)?;
                                if !term {
                                    self.builder.build_unconditional_branch(after).ok()?;
                                    any_fallthrough = true;
                                }
                                break; // braços após o catch-all são inalcançáveis
                            }
                            // padrões fora do subset numérico (strings, construtores de
                            // enum) → cai no interpretador (modo híbrido).
                            Pattern::Str(_) | Pattern::Ctor(_, _) => return None,
                        };
                        let c = self
                            .builder
                            .build_int_compare(IntPredicate::EQ, scrut, lit, "matcmp")
                            .ok()?;
                        let body_bb = self.ctx.append_basic_block(func, "match.arm");
                        let next_bb = self.ctx.append_basic_block(func, "match.next");
                        self.builder.build_conditional_branch(c, body_bb, next_bb).ok()?;
                        self.builder.position_at_end(body_bb);
                        let mut body_scope = scope.clone();
                        let term = self.gen_block(&arm.body, func, &mut body_scope, loops, ret_float)?;
                        if !term {
                            self.builder.build_unconditional_branch(after).ok()?;
                            any_fallthrough = true;
                        }
                        self.builder.position_at_end(next_bb);
                    }
                    if any_fallthrough {
                        self.builder.position_at_end(after);
                    } else {
                        // todos os braços terminaram (return): `after` é inalcançável.
                        unsafe { after.delete().ok()? };
                        return Some(true);
                    }
                }
                // `for i in start..end` (inteiros) → loop contador. Outros iteráveis
                // (listas, etc.) ficam fora do subset → fallback ao interpretador.
                Stmt::For { vars, iter, body } => {
                    // só `for i in start..end` (uma variável) entra no subset.
                    let [var] = vars.as_slice() else {
                        return None;
                    };
                    let Expr::Range { start, end, inclusive } = iter else {
                        return None;
                    };
                    let start_v = match self.gen_expr(start, scope)? {
                        Val::I(i) => i,
                        _ => return None,
                    };
                    let end_v = match self.gen_expr(end, scope)? {
                        Val::I(i) => i,
                        _ => return None,
                    };
                    let i_ptr = self.entry_alloca(func, var, false);
                    self.builder.build_store(i_ptr, start_v).ok()?;
                    let head = self.ctx.append_basic_block(func, "for.head");
                    let body_bb = self.ctx.append_basic_block(func, "for.body");
                    let incr = self.ctx.append_basic_block(func, "for.incr");
                    let exit = self.ctx.append_basic_block(func, "for.exit");
                    self.builder.build_unconditional_branch(head).ok()?;

                    self.builder.position_at_end(head);
                    let i64t = self.ctx.i64_type();
                    let cur = self.builder.build_load(i64t, i_ptr, "i").ok()?.into_int_value();
                    let pred = if *inclusive { IntPredicate::SLE } else { IntPredicate::SLT };
                    let c = self.builder.build_int_compare(pred, cur, end_v, "forcmp").ok()?;
                    self.builder.build_conditional_branch(c, body_bb, exit).ok()?;

                    self.builder.position_at_end(body_bb);
                    let mut body_scope = scope.clone();
                    body_scope.insert(var.clone(), (i_ptr, Slot::Scalar(false)));
                    loops.push((incr, exit)); // `continue` → incremento; `break` → saída
                    let term = self.gen_block(body, func, &mut body_scope, loops, ret_float)?;
                    loops.pop();
                    if !term {
                        self.builder.build_unconditional_branch(incr).ok()?;
                    }

                    self.builder.position_at_end(incr);
                    let cur2 = self.builder.build_load(i64t, i_ptr, "i").ok()?.into_int_value();
                    let nxt =
                        self.builder.build_int_add(cur2, i64t.const_int(1, false), "inext").ok()?;
                    self.builder.build_store(i_ptr, nxt).ok()?;
                    self.builder.build_unconditional_branch(head).ok()?;
                    self.builder.position_at_end(exit);
                }
                _ => return None,
            }
        }
        Some(false)
    }

    fn store(&self, ptr: PointerValue<'ctx>, v: Val<'ctx>) -> Option<()> {
        match v {
            Val::I(i) => self.builder.build_store(ptr, i).ok()?,
            Val::F(f) => self.builder.build_store(ptr, f).ok()?,
            Val::S(..) | Val::T(..) => return None, // structs/tuplos não se guardam aqui
        };
        Some(())
    }

    /// `(índice, é float?)` de um campo de um struct (por nome).
    fn field_info(&self, sidx: u32, name: &str) -> Option<(u32, bool)> {
        let def = self.structs.get(sidx as usize)?;
        def.fields
            .iter()
            .position(|(n, _)| n == name)
            .map(|i| (i as u32, def.fields[i].1))
    }

    /// Ponteiro para um campo (`GEP`) de um struct residente em `ptr`.
    fn struct_gep(
        &self,
        ptr: PointerValue<'ctx>,
        sidx: u32,
        fidx: u32,
    ) -> Option<PointerValue<'ctx>> {
        let ty = self.structs.get(sidx as usize)?.llvm;
        self.builder.build_struct_gep(ty, ptr, fidx, "fld").ok()
    }

    /// Regista uma forma de tuplo (kinds dos elementos), deduplicando, e devolve o seu
    /// índice — o que `Slot::Tuple`/`Val::T` carregam.
    fn intern_tuple_shape(&self, kinds: Vec<bool>) -> u32 {
        let mut shapes = self.tuple_shapes.borrow_mut();
        if let Some(i) = shapes.iter().position(|s| *s == kinds) {
            return i as u32;
        }
        shapes.push(kinds);
        (shapes.len() - 1) as u32
    }

    /// O tipo LLVM agregado de uma forma de tuplo (`{ T0, T1, ... }`, elementos escalares).
    fn tuple_llvm_ty(&self, shape: u32) -> Option<StructType<'ctx>> {
        let shapes = self.tuple_shapes.borrow();
        let kinds = shapes.get(shape as usize)?;
        let tys: Vec<BasicTypeEnum> = kinds
            .iter()
            .map(|&isf| {
                if isf {
                    self.ctx.f64_type().into()
                } else {
                    self.ctx.i64_type().into()
                }
            })
            .collect();
        Some(self.ctx.struct_type(&tys, false))
    }

    /// `(número de elementos, kind do elemento `idx`)` de uma forma de tuplo.
    fn tuple_elem(&self, shape: u32, idx: usize) -> Option<(usize, bool)> {
        let shapes = self.tuple_shapes.borrow();
        let kinds = shapes.get(shape as usize)?;
        kinds.get(idx).map(|&isf| (kinds.len(), isf))
    }

    /// Carrega o elemento `idx` de um tuplo residente em `ptr` (com forma `shape`).
    fn tuple_extract(&self, ptr: PointerValue<'ctx>, shape: u32, idx: usize) -> Option<Val<'ctx>> {
        let (_, isf) = self.tuple_elem(shape, idx)?;
        let ty = self.tuple_llvm_ty(shape)?;
        let eptr = self
            .builder
            .build_struct_gep(ty, ptr, idx as u32, "telem")
            .ok()?;
        let elem_ty: BasicTypeEnum = if isf {
            self.ctx.f64_type().into()
        } else {
            self.ctx.i64_type().into()
        };
        let v = self.builder.build_load(elem_ty, eptr, "tload").ok()?;
        Some(if isf {
            Val::F(v.into_float_value())
        } else {
            Val::I(v.into_int_value())
        })
    }

    /// Avalia `e` e converte-o para um argumento do tipo `slot` (coerção escalar, ou
    /// struct do tipo certo). Devolve o valor pronto para uma chamada LLVM.
    fn arg_for(
        &self,
        e: &Expr,
        slot: Slot,
        scope: &Scope<'ctx>,
    ) -> Option<BasicMetadataValueEnum<'ctx>> {
        match slot {
            Slot::Scalar(isf) => match self.coerce(self.gen_expr(e, scope)?, isf)? {
                Val::I(i) => Some(i.into()),
                Val::F(f) => Some(f.into()),
                Val::S(..) | Val::T(..) => None,
            },
            Slot::Struct(idx) => match self.gen_expr(e, scope)? {
                Val::S(p, i) if i == idx => Some(p.into()),
                _ => None,
            },
            // tuplos não são parâmetros anotáveis → nunca chegam aqui.
            Slot::Tuple(_) => None,
        }
    }

    /// Uma condição → `i1`. Int: `!= 0`; float: `!= 0.0` (ordenado).
    fn gen_cond(&self, e: &Expr, scope: &Scope<'ctx>) -> Option<IntValue<'ctx>> {
        match self.gen_expr(e, scope)? {
            Val::I(i) => self
                .builder
                .build_int_compare(
                    IntPredicate::NE,
                    i,
                    self.ctx.i64_type().const_zero(),
                    "tobool",
                )
                .ok(),
            Val::F(f) => self
                .builder
                .build_float_compare(
                    FloatPredicate::ONE,
                    f,
                    self.ctx.f64_type().const_zero(),
                    "tobool",
                )
                .ok(),
            Val::S(..) | Val::T(..) => None, // struct/tuplo não são condições
        }
    }

    /// `and`/`or` com **curto-circuito** (basic blocks + phi), como o interpretador: o lado
    /// direito só corre se o esquerdo não decidir o resultado. Devolve `Val::I` (0/1).
    fn gen_logical(
        &self,
        op: &BinOp,
        left: &Expr,
        right: &Expr,
        scope: &Scope<'ctx>,
    ) -> Option<Val<'ctx>> {
        let func = self.builder.get_insert_block()?.get_parent()?;
        let lhs = self.gen_cond(left, scope)?; // i1
        let entry = self.builder.get_insert_block()?;
        let rhs_bb = self.ctx.append_basic_block(func, "logic_rhs");
        let cont_bb = self.ctx.append_basic_block(func, "logic_cont");
        // and: se lhs for falso → resultado falso (salta o rhs); or: se lhs for verdadeiro
        // → resultado verdadeiro (salta o rhs).
        match op {
            BinOp::And => self.builder.build_conditional_branch(lhs, rhs_bb, cont_bb).ok()?,
            BinOp::Or => self.builder.build_conditional_branch(lhs, cont_bb, rhs_bb).ok()?,
            _ => return None,
        };
        self.builder.position_at_end(rhs_bb);
        let rhs = self.gen_cond(right, scope)?; // i1 (pode gerar os seus próprios blocos)
        let rhs_end = self.builder.get_insert_block()?;
        self.builder.build_unconditional_branch(cont_bb).ok()?;

        self.builder.position_at_end(cont_bb);
        let i1 = self.ctx.bool_type();
        let short = i1.const_int(u64::from(matches!(op, BinOp::Or)), false); // and→0, or→1
        let phi = self.builder.build_phi(i1, "logic").ok()?;
        phi.add_incoming(&[(&short, entry), (&rhs, rhs_end)]);
        let r = phi.as_basic_value().into_int_value();
        Some(Val::I(self.builder.build_int_z_extend(r, self.ctx.i64_type(), "zext").ok()?))
    }

    fn gen_expr(&self, e: &Expr, scope: &Scope<'ctx>) -> Option<Val<'ctx>> {
        match e {
            Expr::Int(n) => Some(Val::I(self.ctx.i64_type().const_int(*n as u64, true))),
            Expr::Float(x) => Some(Val::F(self.ctx.f64_type().const_float(*x))),
            Expr::Ident(name) => match *scope.get(name)? {
                (ptr, Slot::Scalar(true)) => {
                    let v = self
                        .builder
                        .build_load(self.ctx.f64_type(), ptr, name)
                        .ok()?;
                    Some(Val::F(v.into_float_value()))
                }
                (ptr, Slot::Scalar(false)) => {
                    let v = self
                        .builder
                        .build_load(self.ctx.i64_type(), ptr, name)
                        .ok()?;
                    Some(Val::I(v.into_int_value()))
                }
                // struct: o "valor" é o próprio ponteiro (referência).
                (ptr, Slot::Struct(idx)) => Some(Val::S(ptr, idx)),
                // tuplo: o "valor" é o ponteiro para a `alloca` do agregado + a forma.
                (ptr, Slot::Tuple(shape)) => Some(Val::T(ptr, shape)),
            },
            Expr::Unary { op: UnOp::Neg, expr } => match self.gen_expr(expr, scope)? {
                Val::I(i) => Some(Val::I(self.builder.build_int_neg(i, "neg").ok()?)),
                Val::F(f) => Some(Val::F(self.builder.build_float_neg(f, "fneg").ok()?)),
                Val::S(..) | Val::T(..) => None,
            },
            // `not e`: negação booleana → i64 0/1 (a representação de bool no subset).
            Expr::Unary { op: UnOp::Not, expr } => {
                let c = self.gen_cond(expr, scope)?;
                let n = self.builder.build_not(c, "not").ok()?;
                Some(Val::I(self.builder.build_int_z_extend(n, self.ctx.i64_type(), "zext").ok()?))
            }
            // `and`/`or` curto-circuitam (como o interpretador): o lado direito só é avaliado
            // se necessário — preserva a semântica (e o flag de overflow não dispara à toa).
            Expr::Binary { op: op @ (BinOp::And | BinOp::Or), left, right } => {
                self.gen_logical(op, left, right, scope)
            }
            Expr::Binary { op, left, right } => {
                let a = self.gen_expr(left, scope)?;
                let b = self.gen_expr(right, scope)?;
                self.gen_binop(op, a, b)
            }
            // Literal de struct: `Nome { campo: valor, ... }` (campos numéricos).
            Expr::StructLit { name, fields } => {
                let idx = *self.struct_idx.get(name)?;
                let def = &self.structs[idx as usize];
                let sty = def.llvm;
                let sptr = self.builder.build_alloca(sty, "struct").ok()?;
                for (fi, (fname, fisf)) in def.fields.iter().enumerate() {
                    let (_, vexpr) = fields.iter().find(|(n, _)| n == fname)?;
                    let v = self.coerce(self.gen_expr(vexpr, scope)?, *fisf)?;
                    let fptr = self
                        .builder
                        .build_struct_gep(sty, sptr, fi as u32, "fld")
                        .ok()?;
                    self.store(fptr, v)?;
                }
                Some(Val::S(sptr, idx))
            }
            // Acesso a campo: `base.campo` (leitura).
            Expr::Field { base, name } => {
                let (ptr, idx) = match self.gen_expr(base, scope)? {
                    Val::S(p, i) => (p, i),
                    _ => return None,
                };
                let (fidx, isf) = self.field_info(idx, name)?;
                let fptr = self.struct_gep(ptr, idx, fidx)?;
                let ty: inkwell::types::BasicTypeEnum = if isf {
                    self.ctx.f64_type().into()
                } else {
                    self.ctx.i64_type().into()
                };
                let v = self.builder.build_load(ty, fptr, name).ok()?;
                Some(if isf {
                    Val::F(v.into_float_value())
                } else {
                    Val::I(v.into_int_value())
                })
            }
            // Literal de tuplo: `(e0, e1, ...)` com elementos escalares (int/float). Cada
            // elemento é avaliado e o agregado é construído por-valor (numa `alloca`
            // local — imutável, sem semântica de referência). Elementos não-escalares
            // (tuplos aninhados, structs, strings, ...) → fora do subset → fallback.
            Expr::Tuple(items) => {
                if items.is_empty() {
                    return None; // tuplo vazio `()` (unit) — fora do subset
                }
                let mut vals = Vec::with_capacity(items.len());
                let mut kinds = Vec::with_capacity(items.len());
                for it in items {
                    match self.gen_expr(it, scope)? {
                        Val::I(i) => {
                            kinds.push(false);
                            vals.push(Val::I(i));
                        }
                        Val::F(f) => {
                            kinds.push(true);
                            vals.push(Val::F(f));
                        }
                        Val::S(..) | Val::T(..) => return None,
                    }
                }
                let shape = self.intern_tuple_shape(kinds);
                let ty = self.tuple_llvm_ty(shape)?;
                let ptr = self.builder.build_alloca(ty, "tuple").ok()?;
                for (i, v) in vals.into_iter().enumerate() {
                    let eptr = self
                        .builder
                        .build_struct_gep(ty, ptr, i as u32, "tfld")
                        .ok()?;
                    self.store(eptr, v)?;
                }
                Some(Val::T(ptr, shape))
            }
            // Indexação de tuplo por índice CONSTANTE: `t[0]`, `t[1]`. O índice tem de ser
            // um literal inteiro dentro dos limites (extractvalue precisa de índice fixo);
            // índices dinâmicos ou listas/strings → fallback ao interpretador.
            Expr::Index { base, index } => {
                let (ptr, shape) = match self.gen_expr(base, scope)? {
                    Val::T(p, s) => (p, s),
                    _ => return None, // só tuplos são indexáveis no subset
                };
                let Expr::Int(n) = index.as_ref() else {
                    return None; // índice não-constante → fallback
                };
                if *n < 0 {
                    return None;
                }
                let (len, _) = self.tuple_elem(shape, *n as usize)?; // None se fora dos limites
                let _ = len;
                self.tuple_extract(ptr, shape, *n as usize)
            }
            Expr::Call { callee, args } => self.gen_call(callee, args, scope),
            _ => None,
        }
    }

    /// Chamada: função de topo (`f(args)`) ou método (`obj.m(args)`).
    fn gen_call(&self, callee: &Expr, args: &[Expr], scope: &Scope<'ctx>) -> Option<Val<'ctx>> {
        let (fname, self_arg): (String, Option<PointerValue<'ctx>>) = match callee {
            Expr::Ident(n) => (n.clone(), None),
            // método: o `self` é o struct base; a função é "Tipo.metodo".
            Expr::Field { base, name } => {
                let (sptr, sidx) = match self.gen_expr(base, scope)? {
                    Val::S(p, i) => (p, i),
                    _ => return None,
                };
                let tname = &self.structs[sidx as usize].name;
                (format!("{tname}.{name}"), Some(sptr))
            }
            _ => return None,
        };
        let fv = *self.funcs.get(&fname)?;
        let (pslots, rfloat) = self.sigs.get(&fname)?.clone();
        let mut argv: Vec<BasicMetadataValueEnum> = Vec::with_capacity(pslots.len());
        // o 1º slot de um método é o `self` (já avaliado).
        let rest = if let Some(sp) = self_arg {
            argv.push(sp.into());
            &pslots[1..]
        } else {
            &pslots[..]
        };
        if rest.len() != args.len() {
            return None;
        }
        for (a, &slot) in args.iter().zip(rest) {
            argv.push(self.arg_for(a, slot, scope)?);
        }
        let r = self
            .builder
            .build_call(fv, &argv, "call")
            .ok()?
            .try_as_basic_value()
            .left()?;
        Some(if rfloat {
            Val::F(r.into_float_value())
        } else {
            Val::I(r.into_int_value())
        })
    }

    fn gen_binop(&self, op: &BinOp, a: Val<'ctx>, b: Val<'ctx>) -> Option<Val<'ctx>> {
        // Operação em float se algum operando for float (promove o int — coerção do interp).
        if a.is_float() || b.is_float() {
            let (Val::F(x), Val::F(y)) = (self.coerce(a, true)?, self.coerce(b, true)?) else {
                return None;
            };
            let bd = &self.builder;
            let fcmp = |p: FloatPredicate, name: &str| -> Option<Val<'ctx>> {
                let r = bd.build_float_compare(p, x, y, name).ok()?;
                Some(Val::I(
                    bd.build_int_z_extend(r, self.ctx.i64_type(), "zext").ok()?,
                ))
            };
            return match op {
                BinOp::Add => Some(Val::F(bd.build_float_add(x, y, "fadd").ok()?)),
                BinOp::Sub => Some(Val::F(bd.build_float_sub(x, y, "fsub").ok()?)),
                BinOp::Mul => Some(Val::F(bd.build_float_mul(x, y, "fmul").ok()?)),
                BinOp::Div => Some(Val::F(bd.build_float_div(x, y, "fdiv").ok()?)),
                BinOp::Lt => fcmp(FloatPredicate::OLT, "flt"),
                BinOp::Gt => fcmp(FloatPredicate::OGT, "fgt"),
                BinOp::Le => fcmp(FloatPredicate::OLE, "fle"),
                BinOp::Ge => fcmp(FloatPredicate::OGE, "fge"),
                BinOp::Eq => fcmp(FloatPredicate::OEQ, "feq"),
                BinOp::Ne => fcmp(FloatPredicate::ONE, "fne"),
                _ => None,
            };
        }
        // ambos inteiros.
        let (Val::I(x), Val::I(y)) = (a, b) else {
            return None;
        };
        let bd = &self.builder;
        let icmp = |p: IntPredicate, name: &str| -> Option<Val<'ctx>> {
            let r = bd.build_int_compare(p, x, y, name).ok()?;
            Some(Val::I(
                bd.build_int_z_extend(r, self.ctx.i64_type(), "zext").ok()?,
            ))
        };
        match op {
            BinOp::Add => self.checked("llvm.sadd.with.overflow", x, y, "add"),
            BinOp::Sub => self.checked("llvm.ssub.with.overflow", x, y, "sub"),
            BinOp::Mul => self.checked("llvm.smul.with.overflow", x, y, "mul"),
            BinOp::Div => self.checked_div(x, y, false),
            BinOp::Mod => self.checked_div(x, y, true),
            BinOp::Lt => icmp(IntPredicate::SLT, "lt"),
            BinOp::Gt => icmp(IntPredicate::SGT, "gt"),
            BinOp::Le => icmp(IntPredicate::SLE, "le"),
            BinOp::Ge => icmp(IntPredicate::SGE, "ge"),
            BinOp::Eq => icmp(IntPredicate::EQ, "eq"),
            BinOp::Ne => icmp(IntPredicate::NE, "ne"),
            _ => None,
        }
    }

    /// Op inteira VERIFICADA via `llvm.s*.with.overflow`: acumula o bit de overflow no
    /// flag global. Devolve o resultado (`Val::I`).
    fn checked(
        &self,
        intrinsic: &str,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
        name: &str,
    ) -> Option<Val<'ctx>> {
        use inkwell::intrinsics::Intrinsic;
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let f = Intrinsic::find(intrinsic)?.get_declaration(&self.module, &[i64t.into()])?;
        let agg = self
            .builder
            .build_call(f, &[a.into(), b.into()], name)
            .ok()?
            .try_as_basic_value()
            .left()?
            .into_struct_value();
        let res = self
            .builder
            .build_extract_value(agg, 0, "res")
            .ok()?
            .into_int_value();
        let ovf = self
            .builder
            .build_extract_value(agg, 1, "ovf")
            .ok()?
            .into_int_value();
        let cur = self
            .builder
            .build_load(i32t, self.overflow, "ofl")
            .ok()?
            .into_int_value();
        let ovf32 = self.builder.build_int_z_extend(ovf, i32t, "ovf32").ok()?;
        let merged = self.builder.build_or(cur, ovf32, "ofl2").ok()?;
        self.builder.build_store(self.overflow, merged).ok()?;
        Some(Val::I(res))
    }

    /// Divisão (`/`) ou resto (`%`) inteiros, VERIFICADOS: divisor 0 (e o caso
    /// `i64::MIN / -1`) acendem o flag → `run_main` devolve `None` → o interpretador
    /// reporta `E0501`/`E0521`. Sem UB: divide-se sempre por um divisor "seguro" (1
    /// quando o real é inválido); o resultado é descartado nesse caso (fallback).
    fn checked_div(&self, a: IntValue<'ctx>, b: IntValue<'ctx>, is_rem: bool) -> Option<Val<'ctx>> {
        let bd = &self.builder;
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let zero = i64t.const_zero();
        let is_zero = bd
            .build_int_compare(IntPredicate::EQ, b, zero, "divz")
            .ok()?;
        // i64::MIN / -1 transborda (UB no sdiv) → trata como inválido também.
        let min = i64t.const_int(i64::MIN as u64, true);
        let neg1 = i64t.const_int((-1i64) as u64, true);
        let a_min = bd
            .build_int_compare(IntPredicate::EQ, a, min, "amin")
            .ok()?;
        let b_neg1 = bd
            .build_int_compare(IntPredicate::EQ, b, neg1, "bneg1")
            .ok()?;
        let ovf = bd.build_and(a_min, b_neg1, "divovf").ok()?;
        let bad = bd.build_or(is_zero, ovf, "divbad").ok()?; // i1
                                                             // flag |= bad
        let cur = bd
            .build_load(i32t, self.overflow, "ofl")
            .ok()?
            .into_int_value();
        let bad32 = bd.build_int_z_extend(bad, i32t, "bad32").ok()?;
        let merged = bd.build_or(cur, bad32, "ofl2").ok()?;
        bd.build_store(self.overflow, merged).ok()?;
        // divisor seguro = bad ? 1 : b  (evita o UB do sdiv/srem por zero ou overflow)
        let one = i64t.const_int(1, false);
        let safe_b = bd.build_select(bad, one, b, "safeb").ok()?.into_int_value();
        let r = if is_rem {
            bd.build_int_signed_rem(a, safe_b, "srem").ok()?
        } else {
            bd.build_int_signed_div(a, safe_b, "sdiv").ok()?
        };
        Some(Val::I(r))
    }

    fn run_main(&self) -> Option<JitValue> {
        let main = *self.funcs.get("main")?;
        if main.count_params() != 0 {
            return None;
        }
        let (_, ret_float) = *self.sigs.get("main")?;
        Target::initialize_native(&InitializationConfig::default()).ok()?;
        let triple = TargetMachine::get_default_triple();
        let target = Target::from_triple(&triple).ok()?;
        let tm = target.create_target_machine(
            &triple,
            TargetMachine::get_host_cpu_name()
                .to_str()
                .unwrap_or("generic"),
            TargetMachine::get_host_cpu_features()
                .to_str()
                .unwrap_or(""),
            OptimizationLevel::None,
            RelocMode::Default,
            CodeModel::JITDefault,
        )?;
        self.module.set_triple(&triple);
        self.module
            .set_data_layout(&tm.get_target_data().get_data_layout());
        // Otimização: corre o pipeline padrão do LLVM (`mem2reg` promove as allocas das
        // variáveis a registos SSA, + instcombine/gvn/…) antes do JIT — código nativo mais
        // rápido, sem as cópias load/store que o modelo de allocas gera. Se falhar, cai no
        // interpretador (None) em vez de correr um módulo num estado inconsistente.
        self.module
            .run_passes("default<O2>", &tm, PassBuilderOptions::create())
            .ok()?;
        let engine = self
            .module
            .create_jit_execution_engine(OptimizationLevel::None)
            .ok()?;

        // SAFETY: a assinatura bate com a declarada, e o módulo foi verificado.
        let result = unsafe {
            if ret_float {
                let f = engine
                    .get_function::<unsafe extern "C" fn() -> f64>("main")
                    .ok()?;
                JitValue::Float(f.call())
            } else {
                let f = engine
                    .get_function::<unsafe extern "C" fn() -> i64>("main")
                    .ok()?;
                JitValue::Int(f.call())
            }
        };
        // overflow inteiro → None (o interpretador reporta E0521).
        let overflowed = unsafe {
            engine
                .get_function::<unsafe extern "C" fn() -> i32>("ayize_overflow_get")
                .ok()?
                .call()
                != 0
        };
        if overflowed {
            return None;
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(src: &str) -> Option<i64> {
        match jit_main(src) {
            Some(JitValue::Int(n)) => Some(n),
            _ => None,
        }
    }

    #[test]
    fn jit_fib_recursivo() {
        let src = "fn fib(n) { if n < 2 { return n } return fib(n - 1) + fib(n - 2) } \
                   fn main() { return fib(10) }";
        assert_eq!(int(src), Some(55));
    }

    #[test]
    fn jit_factorial_recursivo() {
        let src = "fn fac(n) { if n < 2 { return 1 } return n * fac(n - 1) } \
                   fn main() { return fac(6) }";
        assert_eq!(int(src), Some(720));
    }

    #[test]
    fn jit_if_else_e_let() {
        let src = "fn sinal(n) { if n < 0 { return 0 - 1 } else { return 1 } } \
                   fn main() { let x = sinal(0 - 5) let y = sinal(3) return x + y }";
        assert_eq!(int(src), Some(0));
    }

    #[test]
    fn jit_while_com_mutacao() {
        let src = "fn fac(n) { let mut acc = 1  let mut i = 2 \
                   while i <= n { acc = acc * i  i = i + 1 } return acc } \
                   fn main() { return fac(6) }";
        assert_eq!(int(src), Some(720));
    }

    #[test]
    fn jit_loop_com_break() {
        let src = "fn main() { let mut s = 0  let mut i = 0 \
                   loop { if i >= 5 { break } s = s + i  i = i + 1 } return s }";
        assert_eq!(int(src), Some(10));
    }

    #[test]
    fn jit_while_com_continue() {
        let src = "fn main() { let mut s = 0  let mut i = 0 \
                   while i < 6 { i = i + 1  if i == 3 { continue } s = s + i } return s }";
        assert_eq!(int(src), Some(18));
    }

    #[test]
    fn jit_float_anotado() {
        // função float (param/retorno anotados) + main float. fdiv e fmul.
        let src = "fn area(r: float) -> float { return 3.0 * r * r } \
                   fn main() -> float { return area(2.0) / 2.0 }";
        // area(2)=12; /2 = 6.0
        assert_eq!(jit_main(src), Some(JitValue::Float(6.0)));
    }

    #[test]
    fn jit_struct_campos() {
        // construção, leitura e escrita de campos de um struct numérico.
        let src = "type P { x: int  y: int } \
                   fn main() { let mut p = P { x: 1, y: 2 }  p.x = p.x + 10  return p.x + p.y }";
        assert_eq!(int(src), Some(13)); // (1+10) + 2
    }

    #[test]
    fn jit_struct_metodo_com_self() {
        // método que muta `self` e devolve um campo (estilo Account.deposit).
        let src = "type Conta { saldo: int \
                     fn deposita(self, x) { self.saldo = self.saldo + x  return self.saldo } } \
                   fn main() { let c = Conta { saldo: 100 }  c.deposita(50)  return c.deposita(25) }";
        assert_eq!(int(src), Some(175));
    }

    #[test]
    fn jit_struct_passado_a_funcao() {
        // struct passado por referência a uma função de topo.
        let src = "type V { a: int  b: int } \
                   fn soma(v: V) { return v.a + v.b } \
                   fn main() { let v = V { a: 3, b: 4 }  return soma(v) }";
        assert_eq!(int(src), Some(7));
    }

    #[test]
    fn jit_struct_com_campo_string_cai_no_interpretador() {
        // campo não-numérico → fora do subset → None (fallback).
        let src = "type U { nome: string } fn main() { let u = U { nome: \"a\" } return 1 }";
        assert_eq!(jit_main(src), None);
    }

    #[test]
    fn jit_coercao_int_float() {
        // mistura int×float → promove o int (coerção do interpretador): 1 + 0.5 = 1.5.
        let src = "fn main() -> float { return 1 + 0.5 }";
        assert_eq!(jit_main(src), Some(JitValue::Float(1.5)));
    }

    #[test]
    fn overflow_verificado_cai_no_interpretador() {
        assert_eq!(int("fn main() { return 9223372036854775807 + 1 }"), None);
        let mul = "fn main() { let mut x = 1  let mut i = 0 \
                   while i < 64 { x = x * 2  i = i + 1 } return x }";
        assert_eq!(int(mul), None);
        assert_eq!(int("fn main() { return 1000 * 1000 + 7 }"), Some(1000007));
    }

    #[test]
    fn jit_div_e_mod() {
        assert_eq!(int("fn main() { return 17 / 5 }"), Some(3));
        assert_eq!(int("fn main() { return 17 % 5 }"), Some(2));
        // negativos (sdiv/srem trunca para zero, como o interpretador).
        assert_eq!(int("fn main() { return (0 - 17) / 5 }"), Some(-3));
    }

    #[test]
    fn div_por_zero_verificada_cai_no_interpretador() {
        assert_eq!(int("fn main() { let z = 0 return 10 / z }"), None);
        assert_eq!(int("fn main() { let z = 0 return 10 % z }"), None);
        // divisão normal continua a dar o valor certo.
        assert_eq!(int("fn main() { return 100 / 4 }"), Some(25));
    }

    #[test]
    fn fora_do_subset_devolve_none() {
        assert_eq!(jit_main("fn main() { return \"x\" }"), None);
    }

    #[test]
    fn jit_and_or_not() {
        // `&&`/`||` curto-circuitam; `!` nega. Resultado bool = i64 0/1.
        let src = "fn main() -> int {\n  let a = 3 > 1 && 2 < 5\n  let b = 1 > 9 || 4 == 4\n  let c = !(1 > 9)\n  if a && b && c { return 1 }\n  return 0\n}";
        assert_eq!(jit_main(src), Some(JitValue::Int(1)));
    }

    #[test]
    fn jit_match_int() {
        // match sobre inteiro com catch-all → cadeia de comparações no JIT.
        let src = "fn classifica(n: int) -> int {\n  match n {\n    0 => return 100,\n    1 => return 200,\n    _ => return 999,\n  }\n}\nfn main() -> int { return classifica(1) + classifica(0) + classifica(7) }";
        assert_eq!(jit_main(src), Some(JitValue::Int(200 + 100 + 999)));
    }

    #[test]
    fn jit_match_binding_e_corpo() {
        // padrão de ligação (`x`) + corpo com mutação; soma os casos.
        let src = "fn f(n: int) -> int {\n  let mut r = 0\n  match n {\n    2 => { r = 20 },\n    x => { r = x * 2 },\n  }\n  return r\n}\nfn main() -> int { return f(2) + f(5) }";
        assert_eq!(jit_main(src), Some(JitValue::Int(20 + 10)));
    }

    #[test]
    fn jit_match_sem_catchall_cai_no_interp() {
        // sem `_`/ligação não há garantia de exaustividade no nativo → fallback (None).
        let src = "fn main() -> int { match 5 { 1 => return 1, 2 => return 2 } return 0 }";
        assert_eq!(jit_main(src), None);
    }

    #[test]
    fn jit_compound_assign() {
        // `+=` e `*=` no JIT (açúcar → Assign + binop). (1+2+3+4+5)=15, depois *2 = 30.
        let src = "fn main() -> int {\n  let mut s = 0\n  for i in 1..=5 { s += i }\n  s *= 2\n  return s\n}";
        assert_eq!(jit_main(src), Some(JitValue::Int(30)));
    }

    #[test]
    fn jit_for_range() {
        // `for i in 0..10` soma 45; `for j in 1..=5` soma 15 → 60. Compila para um loop
        // contador (não cai no interpretador).
        let src = "fn main() -> int {\n  let mut s = 0\n  for i in 0..10 { s = s + i }\n  for j in 1..=5 { s = s + j }\n  return s\n}";
        assert_eq!(jit_main(src), Some(JitValue::Int(60)));
    }

    #[test]
    fn jit_for_range_break_continue() {
        // break/continue dentro do for-range: soma os pares de 0..10, pára em i>=6 → 0+2+4 = 6.
        let src = "fn main() -> int {\n  let mut s = 0\n  for i in 0..10 {\n    if i >= 6 { break }\n    if i % 2 != 0 { continue }\n    s = s + i\n  }\n  return s\n}";
        assert_eq!(jit_main(src), Some(JitValue::Int(6)));
    }

    #[test]
    fn jit_tuple_destructure() {
        // constrói um tuplo e desempacota-o com `let (a, b) = t`; combina os elementos.
        let src = "fn main() -> int { let t = (3, 4)  let (a, b) = t  return a + b }";
        assert_eq!(jit_main(src), Some(JitValue::Int(7)));
    }

    #[test]
    fn jit_tuple_index() {
        // indexação por índice constante: `t[0]`, `t[1]`.
        let src = "fn main() -> int { let t = (10, 20, 30)  return t[0] + t[1] + t[2] }";
        assert_eq!(jit_main(src), Some(JitValue::Int(60)));
    }

    #[test]
    fn jit_tuple_mixto_int_float() {
        // tuplo heterogéneo (int, float): o elemento float mantém o seu kind ao extrair.
        let src = "fn main() -> float { let t = (2, 1.5)  let (a, b) = t  return a + b }";
        // a=2 (int) promovido a float ao somar com b=1.5 → 3.5
        assert_eq!(jit_main(src), Some(JitValue::Float(3.5)));
    }

    #[test]
    fn jit_tuple_inline_index() {
        // o tuplo não precisa de estar ligado a uma variável: `(1, 2)[1]`.
        let src = "fn main() -> int { return (1, 2, 3)[1] }";
        assert_eq!(jit_main(src), Some(JitValue::Int(2)));
    }

    #[test]
    fn jit_tuple_em_funcao_local() {
        // tuplo usado dentro de uma função (não cruza a fronteira da chamada).
        let src = "fn dist(a: int, b: int) -> int {\n  let t = (a, b)\n  let (x, y) = t\n  return x * x + y * y\n}\nfn main() -> int { return dist(3, 4) }";
        assert_eq!(jit_main(src), Some(JitValue::Int(25)));
    }

    #[test]
    fn jit_tuple_aninhado_cai_no_interp() {
        // tuplo com um elemento não-escalar (outro tuplo) → fora do subset → None.
        let src = "fn main() -> int { let t = (1, (2, 3))  return 0 }";
        assert_eq!(jit_main(src), None);
    }

    #[test]
    fn jit_tuple_com_string_cai_no_interp() {
        // tuplo com uma string → fora do subset → None (fallback ao interpretador).
        let src = "fn main() -> int { let t = (1, \"x\")  let (a, b) = t  return a }";
        assert_eq!(jit_main(src), None);
    }

    #[test]
    fn jit_tuple_aridade_errada_cai_no_interp() {
        // `let (a, b, c) = (1, 2)` — aridade não bate → None (o interp reporta o erro).
        let src = "fn main() -> int { let (a, b, c) = (1, 2)  return a }";
        assert_eq!(jit_main(src), None);
    }

    #[test]
    fn jit_result_e_try_caem_no_interp() {
        // Result/`?` ainda NÃO estão no subset (payload dinamicamente tipado, sem anotação
        // fiável) → fallback ao interpretador. `Ok`/`Err` são builtins (não declarados) e
        // `?` (Expr::Try) não tem baixagem → None. (AEP-0019 Fase 1: diferido.)
        let src = "fn safe(n: int) { if n < 0 { return Err(\"neg\") } return Ok(n) } \
                   fn main() -> int { let r = safe(5)? return r }";
        assert_eq!(jit_main(src), None);
    }

    #[test]
    fn jit_and_curto_circuito_evita_overflow() {
        // O lado direito (10/0, que dispararia E0501) NÃO é avaliado porque o esquerdo é
        // falso — curto-circuito fiel ao interpretador. main devolve 7.
        let src = "fn main() -> int {\n  let x = 0\n  if x != 0 && (10 / x) > 1 { return 1 }\n  return 7\n}";
        assert_eq!(jit_main(src), Some(JitValue::Int(7)));
    }
}
