//! Backend compilado: um **JIT de um subset numérico** via LLVM (inkwell).
//!
//! Compila funções sobre `int` (i64) e `float` (f64) com aritmética, comparações,
//! `if`/`else`, `let`/mutação, `while`/`loop` (+`break`/`continue`) e chamadas/recursão
//! para **código nativo**, e executa `main` por JIT. Fora do subset (strings, listas,
//! `?`, …) → `None`, e o chamador cai no interpretador (modo híbrido).
//!
//! Tipos: cada valor é `i64` ou `f64` (`Val`). Os parâmetros e o retorno de cada função
//! vêm das **anotações** (`int`/`float`; sem anotação = `int`). Numa operação mista
//! int×float, o int é promovido a float — **a mesma coerção do interpretador**.
//!
//! A aritmética inteira é **verificada**: `+`/`-`/`*` (overflow) e `/`/`%` (divisão por
//! zero e `MIN/-1`) acumulam num flag global; se disparar, `run_main` devolve `None` e o
//! interpretador reporta `E0521`/`E0501`. O `float` usa `fadd`…`fdiv`/`fcmp` (sem guarda).

use ayize_parser::ast::{BinOp, Block, Expr, Program, Stmt, Type, UnOp};
use ayize_parser::Parser;
use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::targets::{CodeModel, InitializationConfig, RelocMode, Target, TargetMachine};
use inkwell::values::{FloatValue, FunctionValue, IntValue, PointerValue};
use inkwell::{FloatPredicate, IntPredicate, OptimizationLevel};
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

/// Um valor gerado: inteiro (`i64`) ou vírgula flutuante (`f64`).
#[derive(Clone, Copy)]
enum Val<'ctx> {
    I(IntValue<'ctx>),
    F(FloatValue<'ctx>),
}
impl Val<'_> {
    fn is_float(&self) -> bool {
        matches!(self, Val::F(_))
    }
}

/// Variáveis em escopo: nome → (ponteiro para a `alloca`, é float?).
type Scope<'ctx> = HashMap<String, (PointerValue<'ctx>, bool)>;
/// Pilha de ciclos: `(bloco de continuação, bloco de saída)` para `continue`/`break`.
type Loops<'ctx> = Vec<(BasicBlock<'ctx>, BasicBlock<'ctx>)>;

/// A anotação `float`/`f64`/`f32` → float; tudo o resto (incl. ausência) → int.
fn ty_is_float(t: Option<&Type>) -> bool {
    matches!(t, Some(Type::Named(n)) if n == "float" || n == "f64" || n == "f32")
}

struct Codegen<'ctx> {
    ctx: &'ctx Context,
    module: Module<'ctx>,
    builder: Builder<'ctx>,
    funcs: HashMap<String, FunctionValue<'ctx>>,
    /// Assinatura de cada função: `(parâmetros são float?, retorno é float?)`.
    sigs: HashMap<String, (Vec<bool>, bool)>,
    /// Flag global `i32` de overflow (ver `checked`).
    overflow: PointerValue<'ctx>,
}

impl<'ctx> Codegen<'ctx> {
    fn new(ctx: &'ctx Context, prog: &Program) -> Option<Self> {
        let module = ctx.create_module("ayize");
        let builder = ctx.create_builder();
        let (i64t, f64t, i32t) = (ctx.i64_type(), ctx.f64_type(), ctx.i32_type());

        // 1) declara cada função com a assinatura tipada (pelas anotações).
        let mut funcs = HashMap::new();
        let mut sigs = HashMap::new();
        for f in &prog.functions {
            let pfloat: Vec<bool> = f
                .params
                .iter()
                .map(|p| ty_is_float(p.ty.as_ref()))
                .collect();
            let rfloat = ty_is_float(f.ret.as_ref());
            let params: Vec<_> = pfloat
                .iter()
                .map(|&isf| if isf { f64t.into() } else { i64t.into() })
                .collect();
            let fty = if rfloat {
                f64t.fn_type(&params, false)
            } else {
                i64t.fn_type(&params, false)
            };
            funcs.insert(f.name.clone(), module.add_function(&f.name, fty, None));
            sigs.insert(f.name.clone(), (pfloat, rfloat));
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
            overflow,
        };

        // 2) gera o corpo de cada função.
        for f in &prog.functions {
            let fv = *cg.funcs.get(&f.name)?;
            let (pfloat, rfloat) = cg.sigs.get(&f.name)?.clone();
            let entry = ctx.append_basic_block(fv, "entry");
            cg.builder.position_at_end(entry);
            let mut scope: Scope = HashMap::new();
            for (i, p) in f.params.iter().enumerate() {
                let isf = pfloat[i];
                let ptr = cg.entry_alloca(fv, &p.name, isf);
                let val = fv.get_nth_param(i as u32)?;
                if isf {
                    cg.builder.build_store(ptr, val.into_float_value()).ok()?;
                } else {
                    cg.builder.build_store(ptr, val.into_int_value()).ok()?;
                }
                scope.insert(p.name.clone(), (ptr, isf));
            }
            let mut loops: Loops = Vec::new();
            if !cg.gen_block(&f.body, fv, &mut scope, &mut loops, rfloat)? {
                return None; // algum caminho não retorna
            }
        }

        cg.module.verify().ok()?;
        Some(cg)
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
                    };
                    return Some(true);
                }
                Stmt::Let { name, value, .. } => {
                    let v = self.gen_expr(value, scope)?;
                    let ptr = self.entry_alloca(func, name, v.is_float());
                    self.store(ptr, v)?;
                    scope.insert(name.clone(), (ptr, v.is_float()));
                }
                Stmt::Assign { name, value } => {
                    let (ptr, isf) = *scope.get(name)?;
                    let v = self.coerce(self.gen_expr(value, scope)?, isf)?;
                    self.store(ptr, v)?;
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
                _ => return None,
            }
        }
        Some(false)
    }

    fn store(&self, ptr: PointerValue<'ctx>, v: Val<'ctx>) -> Option<()> {
        match v {
            Val::I(i) => self.builder.build_store(ptr, i).ok()?,
            Val::F(f) => self.builder.build_store(ptr, f).ok()?,
        };
        Some(())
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
        }
    }

    fn gen_expr(&self, e: &Expr, scope: &Scope<'ctx>) -> Option<Val<'ctx>> {
        match e {
            Expr::Int(n) => Some(Val::I(self.ctx.i64_type().const_int(*n as u64, true))),
            Expr::Float(x) => Some(Val::F(self.ctx.f64_type().const_float(*x))),
            Expr::Ident(name) => {
                let (ptr, isf) = *scope.get(name)?;
                if isf {
                    let v = self
                        .builder
                        .build_load(self.ctx.f64_type(), ptr, name)
                        .ok()?;
                    Some(Val::F(v.into_float_value()))
                } else {
                    let v = self
                        .builder
                        .build_load(self.ctx.i64_type(), ptr, name)
                        .ok()?;
                    Some(Val::I(v.into_int_value()))
                }
            }
            Expr::Unary {
                op: UnOp::Neg,
                expr,
            } => match self.gen_expr(expr, scope)? {
                Val::I(i) => Some(Val::I(self.builder.build_int_neg(i, "neg").ok()?)),
                Val::F(f) => Some(Val::F(self.builder.build_float_neg(f, "fneg").ok()?)),
            },
            Expr::Binary { op, left, right } => {
                let a = self.gen_expr(left, scope)?;
                let b = self.gen_expr(right, scope)?;
                self.gen_binop(op, a, b)
            }
            Expr::Call { callee, args } => {
                let name = match callee.as_ref() {
                    Expr::Ident(n) => n,
                    _ => return None,
                };
                let fv = *self.funcs.get(name)?;
                let (pfloat, rfloat) = self.sigs.get(name)?.clone();
                if pfloat.len() != args.len() {
                    return None;
                }
                let mut argv = Vec::with_capacity(args.len());
                for (a, &want_f) in args.iter().zip(&pfloat) {
                    match self.coerce(self.gen_expr(a, scope)?, want_f)? {
                        Val::I(i) => argv.push(i.into()),
                        Val::F(f) => argv.push(f.into()),
                    }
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
            _ => None,
        }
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
}
