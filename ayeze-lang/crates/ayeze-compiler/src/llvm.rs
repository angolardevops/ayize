//! Backend compilado: um **JIT de um subset numérico** via LLVM (inkwell).
//!
//! Compila funções sobre `int` (i64) com aritmética, comparações, `if`/`else`,
//! `let` e chamadas/recursão para **código nativo**, e executa `main` por JIT.
//! Qualquer construção fora do subset (strings, listas, floats, mutação, `?`, …)
//! faz a compilação devolver `None` — o chamador cai no interpretador (modo híbrido,
//! como o JVM/V8). Aritmética inteira aqui NÃO é verificada (o interpretador continua
//! a ser a referência para overflow/divisão por zero).

use ayeze_parser::ast::{BinOp, Block, Expr, Program, Stmt, UnOp};
use ayeze_parser::Parser;
use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::targets::{CodeModel, InitializationConfig, RelocMode, Target, TargetMachine};
use inkwell::values::{FunctionValue, IntValue};
use inkwell::{IntPredicate, OptimizationLevel};
use std::collections::HashMap;

/// Compila o programa e corre `main()` por JIT. Devolve `None` se algo estiver fora
/// do subset compilável (o chamador deve então usar o interpretador).
pub fn jit_main(src: &str) -> Option<i64> {
    let toks = ayeze_lexer::tokenize(src).ok()?;
    let prog = Parser::new(toks).with_src(src).parse_program().ok()?;
    let context = Context::create();
    let cg = Codegen::new(&context, &prog)?;
    cg.run_main()
}

struct Codegen<'ctx> {
    ctx: &'ctx Context,
    module: Module<'ctx>,
    builder: Builder<'ctx>,
    /// Nome da função → o seu `FunctionValue` (para chamadas/recursão).
    funcs: HashMap<String, FunctionValue<'ctx>>,
}

impl<'ctx> Codegen<'ctx> {
    fn new(ctx: &'ctx Context, prog: &Program) -> Option<Self> {
        let module = ctx.create_module("ayeze");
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
        let cg = Codegen {
            ctx,
            module,
            builder,
            funcs,
        };

        // 2) gera o corpo de cada função.
        for f in &prog.functions {
            let fv = *cg.funcs.get(&f.name)?;
            let entry = ctx.append_basic_block(fv, "entry");
            cg.builder.position_at_end(entry);
            // os parâmetros entram no escopo pelo nome.
            let mut scope: HashMap<String, IntValue<'ctx>> = HashMap::new();
            for (i, p) in f.params.iter().enumerate() {
                let v = fv.get_nth_param(i as u32)?.into_int_value();
                scope.insert(p.name.clone(), v);
            }
            let terminated = cg.gen_block(&f.body, fv, &mut scope)?;
            // toda a função do subset tem de terminar num `return` em todos os caminhos.
            if !terminated {
                return None;
            }
        }

        cg.module.verify().ok()?;
        Some(cg)
    }

    /// Gera um bloco. Devolve `true` se o bloco corrente ficou terminado (return).
    fn gen_block(
        &self,
        block: &Block,
        func: FunctionValue<'ctx>,
        scope: &mut HashMap<String, IntValue<'ctx>>,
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
                    scope.insert(name.clone(), v);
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
                        cont_bb // sem `else`, o caminho falso vai direto ao cont
                    };
                    self.builder
                        .build_conditional_branch(c, then_bb, else_bb)
                        .ok()?;

                    self.builder.position_at_end(then_bb);
                    let mut then_scope = scope.clone();
                    let t_term = self.gen_block(then_block, func, &mut then_scope)?;
                    if !t_term {
                        self.builder.build_unconditional_branch(cont_bb).ok()?;
                    }

                    let mut e_term = false;
                    if let Some(eb) = else_block {
                        self.builder.position_at_end(else_bb);
                        let mut else_scope = scope.clone();
                        e_term = self.gen_block(eb, func, &mut else_scope)?;
                        if !e_term {
                            self.builder.build_unconditional_branch(cont_bb).ok()?;
                        }
                    }

                    if has_else && t_term && e_term {
                        // ambos os ramos retornam: o `cont` fica inalcançável → remove-o,
                        // e este `if` termina o bloco (o resto seria código morto).
                        unsafe { cont_bb.delete().ok()? };
                        return Some(true);
                    }
                    self.builder.position_at_end(cont_bb);
                }
                // Fora do subset → falha a compilação (fallback ao interpretador).
                _ => return None,
            }
        }
        Some(false)
    }

    /// Uma condição → `i1`. Comparações já dão `i1`; um inteiro vira `!= 0`.
    fn gen_cond(
        &self,
        e: &Expr,
        scope: &HashMap<String, IntValue<'ctx>>,
    ) -> Option<IntValue<'ctx>> {
        let v = self.gen_expr(e, scope)?;
        // gen_expr devolve sempre i64 (comparações já vêm como 0/1); testa != 0.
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
    fn gen_expr(
        &self,
        e: &Expr,
        scope: &HashMap<String, IntValue<'ctx>>,
    ) -> Option<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        match e {
            Expr::Int(n) => Some(i64t.const_int(*n as u64, true)),
            Expr::Ident(name) => scope.get(name).copied(),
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
            // i1 → i64 (0/1) para uniformizar o tipo dos valores.
            b_.build_int_z_extend(r, self.ctx.i64_type(), "zext").ok()
        };
        match op {
            BinOp::Add => b_.build_int_add(a, b, "add").ok(),
            BinOp::Sub => b_.build_int_sub(a, b, "sub").ok(),
            BinOp::Mul => b_.build_int_mul(a, b, "mul").ok(),
            BinOp::Lt => cmp(IntPredicate::SLT, "lt"),
            BinOp::Gt => cmp(IntPredicate::SGT, "gt"),
            BinOp::Le => cmp(IntPredicate::SLE, "le"),
            BinOp::Ge => cmp(IntPredicate::SGE, "ge"),
            BinOp::Eq => cmp(IntPredicate::EQ, "eq"),
            BinOp::Ne => cmp(IntPredicate::NE, "ne"),
            // Div/Mod/Pow ficam de fora: a sua semântica de erro (div por zero,
            // overflow) é do interpretador. And/Or/Pipe/MatMul também → None.
            _ => None,
        }
    }

    /// JIT e execução de `main()` (tem de ter 0 parâmetros).
    fn run_main(&self) -> Option<i64> {
        let main = *self.funcs.get("main")?;
        if main.count_params() != 0 {
            return None;
        }
        // OBRIGATÓRIO antes do JIT: inicializa o target nativo e fixa o triple + o
        // **data layout** do módulo a partir do target machine do host. Sem o data
        // layout o código gerado tem ABI/layout indefinidos e a chamada rebenta
        // (segfault), sobretudo em builds optimizadas (release).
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
        unsafe {
            let f = engine
                .get_function::<unsafe extern "C" fn() -> i64>("main")
                .ok()?;
            Some(f.call())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jit_fib_bate_o_interpretador() {
        let src = "fn fib(n) { if n < 2 { return n } return fib(n - 1) + fib(n - 2) } \
                   fn main() { return fib(10) }";
        assert_eq!(jit_main(src), Some(55));
    }

    #[test]
    fn jit_factorial_bate_o_interpretador() {
        let src = "fn fac(n) { if n < 2 { return 1 } return n * fac(n - 1) } \
                   fn main() { return fac(6) }";
        assert_eq!(jit_main(src), Some(720));
    }

    #[test]
    fn jit_if_else_e_let() {
        let src = "fn sinal(n) { if n < 0 { return 0 - 1 } else { return 1 } } \
                   fn main() { let x = sinal(0 - 5) let y = sinal(3) return x + y }";
        assert_eq!(jit_main(src), Some(0)); // -1 + 1
    }

    #[test]
    fn fora_do_subset_devolve_none() {
        // strings não estão no subset → None (o chamador usa o interpretador).
        assert_eq!(jit_main("fn main() { return \"x\" }"), None);
        // divisão fica de fora (semântica de erro é do interpretador) → None.
        assert_eq!(jit_main("fn main() { return 10 / 2 }"), None);
    }
}
