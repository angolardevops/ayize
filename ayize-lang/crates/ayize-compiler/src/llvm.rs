//! Backend compilado: um **JIT de um subset numérico** via LLVM (inkwell).
//!
//! Compila funções sobre `int` (i64) com aritmética, comparações, `if`/`else`,
//! `let`/mutação, `while`/`loop` (+`break`/`continue`) e chamadas/recursão para
//! **código nativo**, e executa `main` por JIT. Qualquer construção fora do subset
//! (strings, listas, floats, `/`, `?`, …) faz a compilação devolver `None` — o
//! chamador cai no interpretador (modo híbrido, como o JVM/V8). A aritmética inteira
//! (`+`/`-`/`*`) é **verificada**: o overflow acumula num flag global e, se acontecer,
//! `run_main` devolve `None` para o interpretador re-correr e reportar o `E0521` limpo
//! — a mesma semântica do interpretador, agora também no caminho compilado.
//!
//! Modelo: cada variável (parâmetro ou `let`) é uma `alloca` no bloco de entrada; ler
//! é um `load`, escrever um `store`. Isto torna a mutação e os ciclos triviais (o
//! `mem2reg` do LLVM promoveria isto a SSA com optimizações ligadas).

use ayize_parser::ast::{BinOp, Block, Expr, Program, Stmt, UnOp};
use ayize_parser::Parser;
use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::targets::{CodeModel, InitializationConfig, RelocMode, Target, TargetMachine};
use inkwell::values::{FunctionValue, IntValue, PointerValue};
use inkwell::{IntPredicate, OptimizationLevel};
use std::collections::HashMap;

/// Compila o programa e corre `main()` por JIT. Devolve `None` se algo estiver fora
/// do subset compilável (o chamador deve então usar o interpretador).
pub fn jit_main(src: &str) -> Option<i64> {
    let toks = ayize_lexer::tokenize(src).ok()?;
    let prog = Parser::new(toks).with_src(src).parse_program().ok()?;
    let context = Context::create();
    let cg = Codegen::new(&context, &prog)?;
    cg.run_main()
}

/// Variáveis em escopo: nome → ponteiro para a sua `alloca`.
type Scope<'ctx> = HashMap<String, PointerValue<'ctx>>;
/// Pilha de ciclos activos: `(bloco de continuação, bloco de saída)` para `continue`/`break`.
type Loops<'ctx> = Vec<(BasicBlock<'ctx>, BasicBlock<'ctx>)>;

struct Codegen<'ctx> {
    ctx: &'ctx Context,
    module: Module<'ctx>,
    builder: Builder<'ctx>,
    /// Nome da função → o seu `FunctionValue` (para chamadas/recursão).
    funcs: HashMap<String, FunctionValue<'ctx>>,
    /// Flag global `i32` de overflow: cada `+`/`-`/`*` verificado faz OR do seu bit
    /// de overflow aqui. O `run_main` lê-o no fim; se != 0, devolve `None` (→ o
    /// interpretador re-corre e reporta o `E0521` limpo). É como a aritmética
    /// verificada da Ayize chega ao caminho compilado, mantendo a mesma semântica.
    overflow: PointerValue<'ctx>,
}

impl<'ctx> Codegen<'ctx> {
    fn new(ctx: &'ctx Context, prog: &Program) -> Option<Self> {
        let module = ctx.create_module("ayize");
        let builder = ctx.create_builder();
        let i64t = ctx.i64_type();

        // 1) declara todas as funções (i64 por parâmetro, retorno i64).
        let mut funcs = HashMap::new();
        for f in &prog.functions {
            let params = vec![i64t.into(); f.params.len()];
            let fty = i64t.fn_type(&params, false);
            let fv = module.add_function(&f.name, fty, None);
            funcs.insert(f.name.clone(), fv);
        }
        // flag global de overflow (i32, inicial 0).
        let i32t = ctx.i32_type();
        let ovf_global = module.add_global(i32t, None, "ayize_overflow");
        ovf_global.set_initializer(&i32t.const_zero());
        let overflow = ovf_global.as_pointer_value();
        // getter para ler o flag após o JIT (chamável como uma função; evita depender
        // de `get_global_address`).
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
            overflow,
        };

        // 2) gera o corpo de cada função.
        for f in &prog.functions {
            let fv = *cg.funcs.get(&f.name)?;
            let entry = ctx.append_basic_block(fv, "entry");
            cg.builder.position_at_end(entry);
            // cada parâmetro vira uma alloca com o valor de entrada guardado.
            let mut scope: Scope = HashMap::new();
            for (i, p) in f.params.iter().enumerate() {
                let ptr = cg.entry_alloca(fv, &p.name);
                let val = fv.get_nth_param(i as u32)?.into_int_value();
                cg.builder.build_store(ptr, val).ok()?;
                scope.insert(p.name.clone(), ptr);
            }
            let mut loops: Loops = Vec::new();
            let terminated = cg.gen_block(&f.body, fv, &mut scope, &mut loops)?;
            // toda a função do subset tem de terminar num `return` em todos os caminhos.
            if !terminated {
                return None;
            }
        }

        cg.module.verify().ok()?;
        Some(cg)
    }

    /// Cria uma `alloca i64` no TOPO do bloco de entrada (nunca dentro de um ciclo,
    /// senão alocaria a cada iteração).
    fn entry_alloca(&self, func: FunctionValue<'ctx>, name: &str) -> PointerValue<'ctx> {
        let entry = func
            .get_first_basic_block()
            .expect("a função tem bloco de entrada");
        let tmp = self.ctx.create_builder();
        match entry.get_first_instruction() {
            Some(first) => tmp.position_before(&first),
            None => tmp.position_at_end(entry),
        }
        tmp.build_alloca(self.ctx.i64_type(), name).expect("alloca")
    }

    /// Gera um bloco. Devolve `true` se o bloco corrente ficou terminado (return/break/continue).
    fn gen_block(
        &self,
        block: &Block,
        func: FunctionValue<'ctx>,
        scope: &mut Scope<'ctx>,
        loops: &mut Loops<'ctx>,
    ) -> Option<bool> {
        for sp in block {
            match &sp.node {
                Stmt::Return(Some(e)) => {
                    let v = self.gen_expr(e, scope)?;
                    self.builder.build_return(Some(&v)).ok()?;
                    return Some(true);
                }
                Stmt::Let { name, value, .. } => {
                    let v = self.gen_expr(value, scope)?;
                    let ptr = self.entry_alloca(func, name);
                    self.builder.build_store(ptr, v).ok()?;
                    scope.insert(name.clone(), ptr);
                }
                Stmt::Assign { name, value } => {
                    let v = self.gen_expr(value, scope)?;
                    let ptr = *scope.get(name)?; // tem de já existir (sema garante)
                    self.builder.build_store(ptr, v).ok()?;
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
                    let t_term = self.gen_block(then_block, func, &mut then_scope, loops)?;
                    if !t_term {
                        self.builder.build_unconditional_branch(cont_bb).ok()?;
                    }

                    let mut e_term = false;
                    if let Some(eb) = else_block {
                        self.builder.position_at_end(else_bb);
                        let mut else_scope = scope.clone();
                        e_term = self.gen_block(eb, func, &mut else_scope, loops)?;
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
                    let term = self.gen_block(body, func, &mut body_scope, loops)?;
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
                    loops.push((body_bb, exit)); // continue → topo do corpo; break → saída
                    let mut body_scope = scope.clone();
                    let term = self.gen_block(body, func, &mut body_scope, loops)?;
                    loops.pop();
                    if !term {
                        self.builder.build_unconditional_branch(body_bb).ok()?;
                    }
                    self.builder.position_at_end(exit);
                }
                Stmt::Break => {
                    let (_, exit) = *loops.last()?; // fora de ciclo → None (a sema apanha E0451)
                    self.builder.build_unconditional_branch(exit).ok()?;
                    return Some(true);
                }
                Stmt::Continue => {
                    let (head, _) = *loops.last()?;
                    self.builder.build_unconditional_branch(head).ok()?;
                    return Some(true);
                }
                // Fora do subset → falha a compilação (fallback ao interpretador).
                _ => return None,
            }
        }
        Some(false)
    }

    /// Uma condição → `i1`. `gen_expr` devolve i64 (comparações já vêm como 0/1);
    /// testa `!= 0`.
    fn gen_cond(&self, e: &Expr, scope: &Scope<'ctx>) -> Option<IntValue<'ctx>> {
        let v = self.gen_expr(e, scope)?;
        self.builder
            .build_int_compare(
                IntPredicate::NE,
                v,
                self.ctx.i64_type().const_zero(),
                "tobool",
            )
            .ok()
    }

    /// Gera uma expressão → um `i64`. Comparações devolvem 0/1 (i64).
    fn gen_expr(&self, e: &Expr, scope: &Scope<'ctx>) -> Option<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        match e {
            Expr::Int(n) => Some(i64t.const_int(*n as u64, true)),
            Expr::Ident(name) => {
                let ptr = *scope.get(name)?;
                self.builder
                    .build_load(i64t, ptr, name)
                    .ok()
                    .map(|v| v.into_int_value())
            }
            Expr::Unary {
                op: UnOp::Neg,
                expr,
            } => {
                let v = self.gen_expr(expr, scope)?;
                self.builder.build_int_neg(v, "neg").ok()
            }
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
                if fv.count_params() as usize != args.len() {
                    return None;
                }
                let mut argv = Vec::with_capacity(args.len());
                for a in args {
                    argv.push(self.gen_expr(a, scope)?.into());
                }
                let call = self.builder.build_call(fv, &argv, "call").ok()?;
                call.try_as_basic_value().left().map(|v| v.into_int_value())
            }
            // Fora do subset numérico (strings, listas, floats, bool, …) → None.
            _ => None,
        }
    }

    fn gen_binop(
        &self,
        op: &BinOp,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
    ) -> Option<IntValue<'ctx>> {
        let b_ = &self.builder;
        let cmp = |p: IntPredicate, name: &str| -> Option<IntValue<'ctx>> {
            let r = b_.build_int_compare(p, a, b, name).ok()?;
            b_.build_int_z_extend(r, self.ctx.i64_type(), "zext").ok()
        };
        match op {
            // aritmética VERIFICADA: o bit de overflow é acumulado no flag global.
            BinOp::Add => self.checked("llvm.sadd.with.overflow", a, b, "add"),
            BinOp::Sub => self.checked("llvm.ssub.with.overflow", a, b, "sub"),
            BinOp::Mul => self.checked("llvm.smul.with.overflow", a, b, "mul"),
            BinOp::Lt => cmp(IntPredicate::SLT, "lt"),
            BinOp::Gt => cmp(IntPredicate::SGT, "gt"),
            BinOp::Le => cmp(IntPredicate::SLE, "le"),
            BinOp::Ge => cmp(IntPredicate::SGE, "ge"),
            BinOp::Eq => cmp(IntPredicate::EQ, "eq"),
            BinOp::Ne => cmp(IntPredicate::NE, "ne"),
            // Div/Mod/Pow ficam de fora (semântica de erro é do interpretador); And/Or/etc. → None.
            _ => None,
        }
    }

    /// Operação aritmética VERIFICADA via intrínseco `llvm.s{add,sub,mul}.with.overflow`:
    /// devolve o resultado e acumula o bit de overflow no flag global (`self.overflow`).
    fn checked(
        &self,
        intrinsic: &str,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
        name: &str,
    ) -> Option<IntValue<'ctx>> {
        use inkwell::intrinsics::Intrinsic;
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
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
            .into_int_value(); // i1
                               // overflow_flag |= (i32) ovf
        let cur = self
            .builder
            .build_load(i32t, self.overflow, "ofl")
            .ok()?
            .into_int_value();
        let ovf32 = self.builder.build_int_z_extend(ovf, i32t, "ovf32").ok()?;
        let merged = self.builder.build_or(cur, ovf32, "ofl2").ok()?;
        self.builder.build_store(self.overflow, merged).ok()?;
        Some(res)
    }

    /// JIT e execução de `main()` (tem de ter 0 parâmetros).
    fn run_main(&self) -> Option<i64> {
        let main = *self.funcs.get("main")?;
        if main.count_params() != 0 {
            return None;
        }
        // OBRIGATÓRIO antes do JIT: inicializa o target nativo e fixa o triple + o
        // **data layout** do módulo a partir do target machine do host. Sem o data
        // layout o código gerado tem ABI/layout indefinidos e a chamada rebenta.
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
        // SAFETY: a assinatura bate com a declarada (i64()), e o módulo foi verificado.
        let result = unsafe {
            let f = engine
                .get_function::<unsafe extern "C" fn() -> i64>("main")
                .ok()?;
            f.call()
        };
        // Verifica o flag de overflow. Se algum `+`/`-`/`*` transbordou, o resultado
        // nativo é lixo (wrap) — devolvemos `None` para o chamador re-correr no
        // interpretador, que reporta o `E0521` limpo (mesma semântica verificada).
        let overflowed = unsafe {
            let getf = engine
                .get_function::<unsafe extern "C" fn() -> i32>("ayize_overflow_get")
                .ok()?;
            getf.call() != 0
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

    #[test]
    fn jit_fib_recursivo() {
        let src = "fn fib(n) { if n < 2 { return n } return fib(n - 1) + fib(n - 2) } \
                   fn main() { return fib(10) }";
        assert_eq!(jit_main(src), Some(55));
    }

    #[test]
    fn jit_factorial_recursivo() {
        let src = "fn fac(n) { if n < 2 { return 1 } return n * fac(n - 1) } \
                   fn main() { return fac(6) }";
        assert_eq!(jit_main(src), Some(720));
    }

    #[test]
    fn jit_if_else_e_let() {
        let src = "fn sinal(n) { if n < 0 { return 0 - 1 } else { return 1 } } \
                   fn main() { let x = sinal(0 - 5) let y = sinal(3) return x + y }";
        assert_eq!(jit_main(src), Some(0));
    }

    #[test]
    fn jit_while_com_mutacao() {
        // factorial ITERATIVO: while + variáveis mutáveis (allocas).
        let src = "fn fac(n) { let mut acc = 1  let mut i = 2 \
                   while i <= n { acc = acc * i  i = i + 1 } return acc } \
                   fn main() { return fac(6) }";
        assert_eq!(jit_main(src), Some(720));
    }

    #[test]
    fn jit_loop_com_break() {
        // soma 0..4 com `loop` + `break`.
        let src = "fn main() { let mut s = 0  let mut i = 0 \
                   loop { if i >= 5 { break } s = s + i  i = i + 1 } return s }";
        assert_eq!(jit_main(src), Some(10));
    }

    #[test]
    fn jit_while_com_continue() {
        // soma 1..6 saltando o 3 (continue).
        let src = "fn main() { let mut s = 0  let mut i = 0 \
                   while i < 6 { i = i + 1  if i == 3 { continue } s = s + i } return s }";
        assert_eq!(jit_main(src), Some(18));
    }

    #[test]
    fn overflow_verificado_cai_no_interpretador() {
        // i64::MAX + 1 transborda → o JIT deteta e devolve None (fallback fiel ao
        // interpretador, que reportaria E0521). Sem verificação, daria o valor errado.
        assert_eq!(
            jit_main("fn main() { return 9223372036854775807 + 1 }"),
            None
        );
        // multiplicação que transborda dentro de um ciclo também é apanhada.
        let mul = "fn main() { let mut x = 1  let mut i = 0 \
                   while i < 64 { x = x * 2  i = i + 1 } return x }";
        assert_eq!(jit_main(mul), None);
        // sem overflow, continua a compilar e a dar o valor certo.
        assert_eq!(
            jit_main("fn main() { return 1000 * 1000 + 7 }"),
            Some(1000007)
        );
    }

    #[test]
    fn fora_do_subset_devolve_none() {
        assert_eq!(jit_main("fn main() { return \"x\" }"), None);
        assert_eq!(jit_main("fn main() { return 10 / 2 }"), None);
    }
}
