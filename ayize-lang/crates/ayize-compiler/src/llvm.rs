//! Backend compilado: um **JIT de um subset numérico** via LLVM (inkwell), que baixa a
//! partir da **MIR tipada** (`mir.rs`) — AEP-0019, Fase 2 (passo final).
//!
//! ## A MIR é a fonte única de verdade
//!
//! Antes, este módulo baixava a AST directamente para LLVM, duplicando a lógica de
//! tipos/coerção/controlo-de-fluxo (e a decisão de *fallback* estava espalhada por
//! dezenas de `None`). Agora:
//!   1. `lower_to_mir` baixa o programa para a MIR (o que está fora do subset vira
//!      `Inst::Dynamic`);
//!   2. se `MirProgram::has_dynamic()` → devolve `None` (cai no interpretador) — esta é a
//!      **única e localizada** decisão de *fallback*;
//!   3. caso contrário, gera LLVM a partir da MIR, mapeando cada `Inst` para instruções
//!      LLVM e cada terminador para um terminador LLVM.
//!
//! A coerção int×float já está resolvida na MIR (`Inst::IntToFloat` → `sitofp`) e cada
//! valor MIR é tipado, pelo que o codegen não decide tipos — só os traduz.
//!
//! ## Correcção preservada (o teste de equivalência é a rede de segurança)
//!   - **Overflow** de inteiros (`+ - *`): `llvm.s{add,sub,mul}.with.overflow` + um flag
//!     global; se disparar, `run_main` devolve `None` e o interpretador reporta `E0521`.
//!   - **Divisão/resto por zero** (e `i64::MIN / -1`): guardados, acendem o mesmo flag
//!     (→ `E0501`).
//!   - **Coerção int→float**: vem como `Inst::IntToFloat` explícito → `sitofp`.
//!   - **`&&`/`||`**: **curto-circuito**, espelhando o interpretador. A MIR baixa-os
//!     para um diamante de CFG (`CondBr` + blocos + `Load` na junção); o codegen aqui
//!     trata cada bloco/terminador como qualquer outro `if`. O `mem2reg` promove o
//!     `alloca` da junção a phi — o `right` só é avaliado quando o `left` não decide.
//!   - **Mutação de campo** (`obj.f = v`): a MIR baixa-a para `StructSet`, mantendo a
//!     cobertura que o JIT baseado na AST tinha. Structs têm semântica de referência.

use std::collections::HashMap;

use ayize_parser::Parser;
use ayize_target::Cpu;
use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::passes::PassBuilderOptions;
use inkwell::targets::{
    CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine, TargetTriple,
};
use inkwell::types::{BasicType, BasicTypeEnum, StructType};
use inkwell::values::{BasicValueEnum, FunctionValue, IntValue, PointerValue};
use inkwell::{AddressSpace, FloatPredicate, IntPredicate, OptimizationLevel};

use crate::liveness::CrossBlock;
use crate::mir::{
    BinOp, CmpOp, Inst, MirFunction, MirProgram, Terminator, Ty, UnOp, ValueId,
};

/// O resultado de correr `main()` por JIT — inteiro/float (retorno escalar) ou unidade
/// (um `main` sem valor de retorno, ex.: `fn main() { print(...) }`, que já produziu a
/// sua saída via `print` ao executar).
#[derive(Debug, Clone, PartialEq)]
pub enum JitValue {
    Int(i64),
    Float(f64),
    /// Um valor dinâmico, já no texto que o `ayize run` mostra.
    Text(String),
    /// `main` devolveu unidade: já correu (e os `print` escreveram no stdout); não há
    /// valor para o chamador imprimir.
    Unit,
}

impl JitValue {
    /// O texto que o `ayize run` mostra para este resultado: a MESMA função do interpretador
    /// (`value::display`), para `--jit` nunca divergir. `None` para `Unit` (nada a imprimir).
    pub fn display(self) -> Option<String> {
        use ayize_interp::value::{display, Value};
        match self {
            JitValue::Int(n) => Some(display(&Value::Int(n))),
            JitValue::Float(x) => Some(display(&Value::Float(x))),
            JitValue::Text(s) => Some(s),
            JitValue::Unit => None,
        }
    }
}

/// O resultado de tentar correr `main()` por JIT.
#[derive(Debug, Clone, PartialEq)]
pub enum JitRun {
    /// Compilou e correu até ao fim; `main` devolveu este valor.
    Ran(JitValue),
    /// Compilou e correu até ao fim, e `main` devolveu um `Err` (E0524), com esta mensagem.
    Failed(String),
    /// NÃO executou nada (fora do subset, parse/verify falhou, setup do JIT falhou): é seguro
    /// correr o programa no interpretador.
    NotCompiled,
    /// `main` JÁ CORREU e um erro de runtime verificado disparou (overflow, divisão por zero,
    /// índice fora de limites, erro dinâmico). `code` é o E05xx dinâmico (0 se veio do flag de
    /// operações verificadas, que não guarda o código). `effects` diz se correram efeitos
    /// observáveis (prints/chamadas à stdlib) antes do erro: se sim, re-executar no interpretador
    /// DUPLICARIA esses efeitos (escritas, `os.exec`, HTTP, SQL) — auditoria H1.
    RuntimeError { code: i64, effects: bool },
}

/// Compila o programa e corre `main()` por JIT, distinguindo "não correu" de "correu e falhou".
pub fn jit_run(src: &str) -> JitRun {
    let Some(cg_src) = jit_prepare_mir(src) else { return JitRun::NotCompiled };
    let context = Context::create();
    let Some(cg) = Codegen::new(&context, &cg_src, false) else { return JitRun::NotCompiled };
    cg.run_main()
}

/// Compila o programa e corre `main()` por JIT. `None` se algo estiver fora do subset
/// (a MIR contém `Dynamic`), ou se o programa não fizer *parse*/verify, ou se um erro de
/// runtime verificado (overflow/divisão-por-zero) disparar. Ver [`jit_run`] para saber
/// QUAL dos casos (o CLI precisa disso para não re-executar efeitos).
pub fn jit_main(src: &str) -> Option<JitValue> {
    match jit_run(src) {
        JitRun::Ran(v) => Some(v),
        JitRun::NotCompiled | JitRun::RuntimeError { .. } | JitRun::Failed(_) => None,
    }
}

/// Parse → MIR → gating → verify. `None` se o programa não for compilável pelo JIT.
fn jit_prepare_mir(src: &str) -> Option<crate::mir::MirProgram> {
    let toks = ayize_lexer::tokenize(src).ok()?;
    let prog = Parser::new(toks).with_src(src).parse_program().ok()?;
    let mir = crate::lower::lower_to_mir(&prog);
    // (1) decisão de fallback ÚNICA e localizada: qualquer `Unsupported` → interpretador.
    // Nós `Dynamic` (AyValue) NÃO caem aqui — são compilados nativamente (esta fatia).
    if mir.has_unsupported() || mir.tail_refused.is_some() {
        return None;
    }
    // (2) a MIR tem de passar o verificador de tipos (defensivo; não devia falhar aqui).
    crate::mir::verify(&mir).ok()?;
    Some(mir)
}

/// A mensagem do `build --native` quando o programa sai do subset compilável: QUE funções e em
/// que linha, com o texto da linha. Antes era uma lista fixa de tudo o que compila, que não
/// dizia o que falhou e chegava a afirmar que um programa recusado compilava (AEP-0044, B5).
fn unsupported_report(mir: &crate::mir::MirProgram, src: &str) -> String {
    let line_of = |at: usize| src[..at.min(src.len())].matches('\n').count() + 1;
    let mut items = Vec::new();
    for f in mir.functions.iter().filter(|f| f.has_unsupported()) {
        // as lambdas içadas são reportadas pela função que as contém
        if f.lifted_captures.is_some() {
            continue;
        }
        let item = match f.unsupported_at {
            Some((start, end)) if end > start => {
                let n = line_of(start);
                let text = src.lines().nth(n - 1).unwrap_or("").trim();
                format!("  `{}`, line {n}: {text}", f.name)
            }
            Some(_) => format!("  `{}`: its parameter or return types", f.name),
            None => format!("  `{}`", f.name),
        };
        items.push(item);
    }
    if items.is_empty() {
        items.push("  (a function created from a closure)".to_string());
    }
    format!(
        "native build: {} outside the compiled subset:\n{}\n\
         The native backend does not compile this yet (docs/CLI.md, `build --native`, lists what \
         it does); `ayize run` runs the program as it is.",
        if items.len() == 1 { "this function is" } else { "these functions are" },
        items.join("\n")
    )
}

/// **AOT** (AEP-0019 Fase 3): compila `src` para um **binário nativo** em `out_path`.
///
/// Ao contrário do `jit_main` (que cai no interpretador quando algo está fora do subset),
/// o AOT é *opt-in* e **honesto**: um programa fora do subset compilável devolve um ERRO
/// claro em vez de cair silenciosamente no interpretador. As limitações actuais:
///   - `main` tem de devolver um ESCALAR (`int`/`float`/`bool`) — não há runtime nativo
///     para strings/`print`/heap (isso é a Fase 4);
///   - o programa inteiro tem de estar no subset compilável (sem `Dynamic`).
///
/// Pipeline: parse → MIR → (gating) → módulo LLVM (reutiliza o `Codegen` do JIT) → entrada
/// C-ABI `int main()` que imprime o resultado de `main` pelas funções de `print` do runtime
/// (o mesmo texto do `ayize run`) → ficheiro-objecto
/// (`TargetMachine::write_to_file`) → linkagem, com o `cc` do sistema ou, para Linux musl, com o `lld` embebido.
///
/// `ffi_allow` são as bibliotecas nativas que o executável poderá carregar (AEP-0037): ficam gravadas
/// nele, e nada em runtime as muda. `build` diz para onde se gera o código.
pub fn compile_to_native(src: &str, out_path: &std::path::Path, ffi_allow: &[String], build: &NativeBuild) -> Result<(), String> {
    let toks = ayize_lexer::tokenize(src).map_err(|e| format!("lex error: {e:?}"))?;
    let prog = Parser::new(toks)
        .with_src(src)
        .parse_program()
        .map_err(|e| format!("parse error: {e:?}"))?;
    let mir = crate::lower::lower_to_mir(&prog);

    // (1) gating ÚNICO e localizado: fora do subset compilável → erro claro, SEM fallback.
    // Nós `Dynamic` (AyValue) são suportados nativamente (esta fatia); só `Unsupported` falha.
    if mir.has_unsupported() {
        return Err(unsupported_report(&mir, src));
    }
    // (1b) uma chamada em cauda que gastasse pilha faria o programa falhar só no nativo (AEP-0059).
    if let Some(r) = &mir.tail_refused {
        let line = 1 + src.as_bytes()[..r.at.min(src.len())].iter().filter(|b| **b == b'\n').count();
        return Err(format!(
            "native build: line {line}: the tail call in `{}` cannot be guaranteed to use constant stack: {}. \
             Run the program with `ayize run`, or keep the call out of the cycle.",
            r.func, r.why
        ));
    }
    crate::mir::verify(&mir).map_err(|e| format!("internal: MIR failed verification: {e:?}"))?;

    // (2) `main` tem de existir, não ter parâmetros e devolver um ESCALAR (sem runtime
    //     nativo para strings/print/heap — Fase 4).
    let main_idx = *mir
        .func_idx
        .get("main")
        .ok_or_else(|| "native build: no `main` function found".to_string())?;
    let main_mir = &mir.functions[main_idx as usize];
    if !main_mir.params.is_empty() {
        return Err("native build: `main` must take no parameters".to_string());
    }
    let main_ret = match main_mir.ret {
        Ty::I64 => MainRet::Int,
        Ty::F64 => MainRet::Float,
        Ty::Bool => MainRet::Bool,
        // `fn main() { print(...) }` — sem valor de retorno. O binário só corre `main`
        // (os `print` produzem a saída); não há nada a formatar/imprimir na entrada C.
        Ty::Unit => MainRet::Unit,
        // um `main` com `?`: imprime o valor, ou falha com E0524 se for um `Err`.
        Ty::Dynamic => MainRet::Dynamic,
        ref other => {
            return Err(format!(
                "native build currently supports programs whose main returns \
                 int/float/bool, a Result (`?`) or nothing; main returns {other:?}"
            ));
        }
    };

    let context = Context::create();
    // AOT: aborta no ponto do erro (ver `Codegen::trap_on_error`).
    let cg = Codegen::new(&context, &mir, true)
        .ok_or_else(|| "native build: code generation failed".to_string())?;
    cg.emit_native(out_path, main_ret, ffi_allow, build)
}

/// Para onde o AOT gera código, e de onde vêm as bibliotecas.
pub enum NativeBuild<'a> {
    /// Esta máquina, com as staticlibs instaladas ao lado do `ayize`.
    Host(Cpu),
    /// Um alvo do `--target`, sempre com a CPU base dele. A função escreve um ficheiro do pacote de
    /// bibliotecas nativas desse alvo no caminho dado: quem chama é que o abre e verifica.
    Target(&'static ayize_target::Target, &'a PackageFile<'a>),
}

/// Escreve o ficheiro do pacote com este nome neste caminho.
pub type PackageFile<'a> = dyn Fn(&str, &std::path::Path) -> Result<(), String> + 'a;

impl NativeBuild<'_> {
    /// `None` se a máquina não estiver na tabela dos alvos.
    fn target(&self) -> Option<&'static ayize_target::Target> {
        match self {
            NativeBuild::Host(_) => ayize_target::find(ayize_target::host_triple()),
            NativeBuild::Target(t, _) => Some(t),
        }
    }

    /// O `TargetMachine` do alvo.
    ///
    /// Por omissão, a CPU é a base do alvo e nada aqui pergunta pela desta máquina: com as instruções dela,
    /// um binário compilado num portátil novo morria com SIGILL num servidor mais antigo. O JIT usa sempre
    /// as da máquina ([`Codegen::jit_engine`]), porque o código não sai dali.
    fn target_machine(&self) -> Result<TargetMachine, String> {
        Target::initialize_x86(&InitializationConfig::default());
        Target::initialize_aarch64(&InitializationConfig::default());
        // Um host fora da tabela fica com o que o LLVM der à arquitectura.
        let (triple, mut cpu, mut features) = match self.target() {
            Some(t) => (TargetTriple::create(&t.llvm_triple()), t.cpu.to_string(), t.cpu_features.to_string()),
            None => (TargetMachine::get_default_triple(), "generic".into(), String::new()),
        };
        if let NativeBuild::Host(Cpu::Native) = self {
            cpu = TargetMachine::get_host_cpu_name().to_string();
            features = TargetMachine::get_host_cpu_features().to_string();
        }
        Target::from_triple(&triple)
            .map_err(|e| format!("native build: no target for {triple:?}: {e}"))?
            .create_target_machine(
                &triple,
                &cpu,
                &features,
                OptimizationLevel::Default,
                RelocMode::PIC,
                CodeModel::Default,
            )
            .ok_or_else(|| "native build: could not create the target machine".to_string())
    }
}

/// A convenção de chamada `tailcc` do LLVM: a única em que `musttail` aceita assinaturas diferentes.
const TAILCC: u32 = 18;

/// O que é preciso para sair de uma função, além do que está nos locais dela.
struct Exits<'ctx> {
    /// O env de que a função é dona (só nas içadas com `tail`).
    env: Option<PointerValue<'ctx>>,
    /// O ponteiro da pilha no início do corpo, se este reserva memória nela.
    sp: Option<BasicValueEnum<'ctx>>,
    /// O local do primeiro parâmetro.
    param_base: usize,
    /// Onde pôr o struct que a função devolve, se for um novo (ver `returned`).
    out: Option<PointerValue<'ctx>>,
    /// Os retornos por conferir que a função recebeu (ver `MirFunction::takes_owed`).
    owed: Option<IntValue<'ctx>>,
}

/// O tipo de uma função içada com `n` parâmetros: `(env: ptr, AyValue...) -> AyValue`. `owed`: com a
/// convenção das chamadas em cauda, recebe também os retornos por conferir.
fn lifted_ty(ctx: &Context, n: usize, owed: bool) -> inkwell::types::FunctionType<'_> {
    let ayv = ayval_ty(ctx);
    let mut params: Vec<inkwell::types::BasicMetadataTypeEnum> = vec![ctx.ptr_type(AddressSpace::default()).into()];
    params.resize(n + 1, ayv.into());
    if owed {
        params.push(ctx.i64_type().into());
    }
    ayv.fn_type(&params, false)
}

/// O tipo de retorno de `main` para a entrada C-ABI: escalar (formatado e impresso, como
/// na Fase 3) ou unidade (`main` só corre — os `print` já produziram a saída).
#[derive(Clone, Copy)]
enum MainRet {
    Int,
    Float,
    Bool,
    Unit,
    Dynamic,
}

struct Codegen<'ctx> {
    ctx: &'ctx Context,
    module: Module<'ctx>,
    builder: Builder<'ctx>,
    mir: &'ctx MirProgram,
    funcs: Vec<FunctionValue<'ctx>>,
    /// Com `tail_closures`: por função içada, a entrada com a convenção de C, para o runtime a chamar.
    thunks: Vec<Option<FunctionValue<'ctx>>>,
    /// O tipo LLVM agregado de cada struct registado na MIR (mesmo índice).
    struct_tys: Vec<StructType<'ctx>>,
    /// Flag global `i32` de overflow/erro de divisão (ver `checked`/`checked_div`).
    overflow: PointerValue<'ctx>,
    /// Depois de cada instrução que pode falhar, o código verifica os flags de erro e PÁRA logo ali,
    /// como o interpretador. Antes continuava até ao fim de `main` com valores-substituto
    /// (`0`/`nil`): um ciclo cuja condição dependesse deles nunca terminava (auditoria C2).
    /// - AOT (`true`): aborta (`ayize_rt_abort_error`, noreturn).
    /// - JIT (`false`): a função REGRESSA já (com `nil`/zero, sem os releases de fim — o programa
    ///   está a falhar); o chamador verifica o flag a seguir ao `Call` e regressa também, até `main`,
    ///   onde o `run_main` decide entre re-executar no interpretador e reportar (H1).
    trap_on_error: bool,
}

/// Que flag de erro uma instrução pode acender — decide a verificação emitida a seguir a ela no
/// AOT (`trap_on_error`). `Checked`: só o flag de aritmética/índice verificado (`ayize_overflow`,
/// um `load` barato). `Dynamic`: o flag de erro dinâmico do runtime (`ayize_rt_dyn_error()`, uma
/// chamada) — e também o verificado, porque a mesma instrução pode acender ambos. `None`:
/// instruções que não falham (constantes, loads/stores, construtores, boxing, prints).
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum ErrorSite {
    None,
    Checked,
    Dynamic,
}

fn error_site(inst: &Inst, aot: bool) -> ErrorSite {
    match inst {
        // `Call` de uma função Ayize: no AOT um erro lá dentro já abortou no próprio callee; no JIT
        // o callee REGRESSOU cedo com o flag aceso — o chamador tem de parar também.
        Inst::Call { .. } if aot => ErrorSite::None,
        Inst::Call { .. } => ErrorSite::Dynamic,
        Inst::Binary { .. } | Inst::Unary { .. } | Inst::ListGet { .. } | Inst::ListSet { .. } => {
            ErrorSite::Checked
        }
        Inst::ConstInt(_)
        | Inst::ConstFloat(_)
        | Inst::ConstBool(_)
        | Inst::Cmp { .. }
        | Inst::IntToFloat(_)
        | Inst::Load(_)
        | Inst::Store { .. }
        | Inst::StructMake { .. }
        | Inst::StructGet { .. }
        | Inst::StructSet { .. }
        | Inst::TupleMake { .. }
        | Inst::TupleExtract { .. }
        | Inst::StrConst(_)
        | Inst::BytesConst(_)
        | Inst::BytesLen { .. }
        | Inst::StrConcat { .. }
        | Inst::StrEq { .. }
        | Inst::ToStr { .. }
        | Inst::Print { .. }
        | Inst::ListNew { .. }
        | Inst::ListLen { .. }
        | Inst::ListPush { .. }
        | Inst::Box { .. }
        | Inst::BoxNil
        | Inst::Capture { .. }
        | Inst::ClosureNew { .. } => ErrorSite::None,
        // tudo o que passa pelo runtime dinâmico ou pela ponte da stdlib pode acender o flag
        // dinâmico (tipo errado, chave inexistente, índice, aridade, Err da stdlib, …).
        _ => ErrorSite::Dynamic,
    }
}

/// O código E05xx a reportar quando o flag de aritmética/índice VERIFICADO (`ayize_overflow`)
/// disparou nesta instrução, se a causa é inequívoca: índice → E0502, `+ - * **`/negação → E0521.
/// `-1` para `/` e `%`, cuja causa só se sabe em runtime (divisão por zero E0501 OU `MIN / -1`
/// E0521): o `checked_div` grava esse código no próprio flag. `0` = sem código (mensagem genérica).
fn checked_error_code(inst: &Inst) -> i64 {
    match inst {
        Inst::Binary { op: BinOp::Div | BinOp::Mod, .. } => -1,
        Inst::ListGet { .. } | Inst::ListSet { .. } | Inst::DynListGet { .. } | Inst::DynListSet { .. } => 502,
        Inst::Binary { op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Pow, .. } => 521,
        Inst::Unary { .. } => 521,
        _ => 0,
    }
}

impl<'ctx> Codegen<'ctx> {
    fn new(ctx: &'ctx Context, mir: &'ctx MirProgram, trap_on_error: bool) -> Option<Self> {
        let module = ctx.create_module("ayize");
        let builder = ctx.create_builder();
        let i32t = ctx.i32_type();

        // 0) tipo LLVM agregado de cada struct (campos escalares — garantido por
        //    has_dynamic()==false: nenhum campo é Dynamic/não-escalar nas funções usadas).
        let mut struct_tys: Vec<StructType> = Vec::with_capacity(mir.structs.len());
        for sd in &mir.structs {
            let field_tys: Vec<BasicTypeEnum> = sd
                .fields
                .iter()
                .map(|(_, t)| scalar_llvm_ty(ctx, t))
                .collect::<Option<Vec<_>>>()
                .unwrap_or_default();
            // Um struct com campo não-escalar nunca é usado (seria Dynamic); criamos um
            // agregado vazio só para manter os índices alinhados.
            struct_tys.push(ctx.struct_type(&field_tys, false));
        }

        // 1) declara TODAS as funções (assinaturas vêm da MIR).
        let mut funcs: Vec<FunctionValue> = Vec::with_capacity(mir.functions.len());
        for f in &mir.functions {
            let mut params: Vec<inkwell::types::BasicMetadataTypeEnum> = Vec::new();
            // Uma função ICADA (lambda) recebe um parâmetro-env (`*AyClosure`) ANTES dos params da
            // lambda — a ABI das closures: `fn(env: ptr, AyValue...) -> AyValue`.
            if f.lifted_captures.is_some() {
                params.push(ctx.ptr_type(AddressSpace::default()).into());
            }
            for t in &f.params {
                params.push(llvm_ty(ctx, &struct_tys, t).map(Into::into)?);
            }
            if f.returned.fresh {
                params.push(ctx.ptr_type(AddressSpace::default()).into());
            }
            if f.takes_owed() {
                params.push(ctx.i64_type().into());
            }
            // `Unit` → função `void` (ex.: `fn main() { print(...) }`); o resto tem um
            // tipo de retorno por valor.
            let fty = if matches!(f.ret, Ty::Unit) {
                ctx.void_type().fn_type(&params, false)
            } else {
                llvm_ty(ctx, &struct_tys, &f.ret)?.fn_type(&params, false)
            };
            let fv = module.add_function(&f.name, fty, None);
            if f.tail {
                fv.set_call_conventions(TAILCC);
            }
            funcs.push(fv);
        }
        let thunks = mir
            .functions
            .iter()
            .map(|f| (f.tail && f.lifted_captures.is_some()).then(|| module.add_function(&format!("{}.c", f.name), lifted_ty(ctx, f.params.len(), false), None)))
            .collect();

        // 1b) declara os símbolos do runtime nativo (`ayize_rt_*`). No JIT são resolvidos
        //     por `add_global_mapping` (ver `bind_runtime`); no AOT ligam contra
        //     `libayize_rt.a`. Declaram-se sempre; o DCE do LLVM remove os não usados, por
        //     isso só os que o programa referencia sobrevivem (e precisam de resolução).
        declare_runtime(ctx, &module);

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
            mir,
            funcs,
            thunks,
            struct_tys,
            overflow,
            trap_on_error,
        };

        // 2) gera os corpos.
        for (i, f) in mir.functions.iter().enumerate() {
            cg.gen_function(cg.funcs[i], f)?;
            cg.gen_thunk(i)?;
        }

        cg.module.verify().ok()?;
        Some(cg)
    }

    /// Emite, na posição actual, `if frameaddress(0) - AYIZE_RT_STACK_FLOOR <u ZONE { overflow() }`
    /// e devolve o bloco de continuação (onde o builder fica posicionado). Uma `load`, uma
    /// subtracção e uma comparação por chamada; o ramo frio é `noreturn`. Com o FLOOR a 0 nunca
    /// dispara, e uma frame noutra thread nunca cai na zona (ver `ayize_rt::AYIZE_RT_STACK_FLOOR`).
    fn emit_stack_check(&self, fv: FunctionValue<'ctx>) -> Option<BasicBlock<'ctx>> {
        use inkwell::intrinsics::Intrinsic;
        let i64t = self.ctx.i64_type();
        let ptr = self.ctx.ptr_type(AddressSpace::default());
        let frameaddr = Intrinsic::find("llvm.frameaddress")?.get_declaration(&self.module, &[ptr.into()])?;
        let fa = self
            .builder
            .build_call(frameaddr, &[self.ctx.i32_type().const_zero().into()], "fa")
            .ok()?
            .try_as_basic_value()
            .left()?
            .into_pointer_value();
        let sp = self.builder.build_ptr_to_int(fa, i64t, "sp").ok()?;
        let floor_g = match self.module.get_global("AYIZE_RT_STACK_FLOOR") {
            Some(g) => g,
            None => {
                let g = self.module.add_global(i64t, None, "AYIZE_RT_STACK_FLOOR");
                g.set_linkage(inkwell::module::Linkage::External);
                g
            }
        };
        let floor = self
            .builder
            .build_load(i64t, floor_g.as_pointer_value(), "stkfloor")
            .ok()?
            .into_int_value();
        let dist = self.builder.build_int_sub(sp, floor, "stkdist").ok()?;
        let zone = i64t.const_int(ayize_rt::STACK_GUARD_ZONE, false);
        let over = self.builder.build_int_compare(IntPredicate::ULT, dist, zone, "stkover").ok()?;
        let over_bb = self.ctx.append_basic_block(fv, "stack_overflow");
        let body_bb = self.ctx.append_basic_block(fv, "bb0.body");
        self.builder.build_conditional_branch(over, over_bb, body_bb).ok()?;
        self.builder.position_at_end(over_bb);
        let ovf = self.module.get_function("ayize_rt_stack_overflow")?;
        self.builder.build_call(ovf, &[], "").ok()?;
        self.builder.build_unreachable().ok()?;
        self.builder.position_at_end(body_bb);
        Some(body_bb)
    }

    /// O tipo LLVM de um struct (por índice).
    fn struct_ty(&self, idx: u32) -> StructType<'ctx> {
        self.struct_tys[idx as usize]
    }

    /// O corpo da entrada com a convenção de C de uma função içada: chama a outra.
    fn gen_thunk(&self, i: usize) -> Option<()> {
        let Some(thunk) = self.thunks[i] else { return Some(()) };
        self.builder.position_at_end(self.ctx.append_basic_block(thunk, "entry"));
        // O corpo fica dono do env, e quem chama a entrada só o empresta.
        self.rt_retain(thunk.get_nth_param(0)?)?;
        let mut args: Vec<_> = thunk.get_param_iter().map(Into::into).collect();
        args.push(self.ctx.i64_type().const_zero().into());
        let call = self.builder.build_call(self.funcs[i], &args, "body").ok()?;
        call.set_call_convention(TAILCC);
        let r = call.try_as_basic_value().left()?;
        self.builder.build_return(Some(&r)).ok()?;
        Some(())
    }

    /// O lugar na pilha de um struct novo: um só, ou `n` usados à vez. `n` é uma potência de 2.
    fn struct_slot(&self, sty: StructType<'ctx>, n: u32) -> Option<PointerValue<'ctx>> {
        let entry = self.builder.get_insert_block()?.get_parent()?.get_first_basic_block()?;
        let b = self.ctx.create_builder();
        match entry.get_first_instruction() {
            Some(first) => b.position_before(&first),
            None => b.position_at_end(entry),
        }
        if n == 1 {
            return b.build_alloca(sty, "struct").ok();
        }
        let i64t = self.ctx.i64_type();
        let all = b.build_alloca(sty.array_type(n), "structs").ok()?;
        let turn = b.build_alloca(i64t, "turn").ok()?;
        b.build_store(turn, i64t.const_zero()).ok()?;
        let bd = &self.builder;
        let i = bd.build_load(i64t, turn, "i").ok()?.into_int_value();
        let next = bd.build_int_add(i, i64t.const_int(1, false), "next").ok()?;
        let next = bd.build_and(next, i64t.const_int(u64::from(n) - 1, false), "next").ok()?;
        bd.build_store(turn, next).ok()?;
        // SAFETY: `i` começa em 0 e a máscara mantém-no abaixo de `n`, o tamanho de `all`.
        unsafe { bd.build_in_bounds_gep(sty, all, &[i], "struct").ok() }
    }

    /// Chama um intrínseco do LLVM que mexe no ponteiro da pilha.
    fn stack_intrinsic(&self, name: &str, args: &[inkwell::values::BasicMetadataValueEnum<'ctx>]) -> Option<inkwell::values::CallSiteValue<'ctx>> {
        let ptr = self.ctx.ptr_type(AddressSpace::default());
        let f = inkwell::intrinsics::Intrinsic::find(name)?.get_declaration(&self.module, &[ptr.into()])?;
        self.builder.build_call(f, args, "sp").ok()
    }

    /// Gera o corpo de uma função MIR: aloca locais, faz store dos parâmetros, baixa os
    /// blocos. Os `ValueId` e os `BasicBlock` são mapeados 1:1 com a MIR.
    fn gen_function(&self, fv: FunctionValue<'ctx>, f: &MirFunction) -> Option<()> {
        // um BasicBlock LLVM por bloco da MIR (mesma ordem/índice).
        let blocks: Vec<BasicBlock> = (0..f.blocks.len())
            .map(|i| self.ctx.append_basic_block(fv, &format!("bb{i}")))
            .collect();

        // bloco de entrada: aloca os locais e guarda os parâmetros nos primeiros locais.
        self.builder.position_at_end(blocks[0]);
        let mut local_ptrs: Vec<PointerValue> = Vec::with_capacity(f.locals.len());
        for l in &f.locals {
            let lty = local_storage_ty(self.ctx, &self.struct_tys, &l.ty)?;
            local_ptrs.push(self.builder.build_alloca(lty, &l.name).ok()?);
        }
        // Inicializa cada slot de local REFCONTADO que NÃO seja um parâmetro (os parâmetros são
        // inicializados a seguir pelo argumento recebido) a um valor "vazio": NULL para Str/List
        // (ponteiro), um AyValue `Nil` para Dynamic. Isto garante que o primeiro `Store` ao slot
        // consegue libertar o "valor antigo" sem ler memória não inicializada — `release(NULL)`/
        // `val_release(Nil)` são no-ops. Os primeiros `f.params.len()` locais são os parâmetros.
        let nullptr = self.ctx.ptr_type(AddressSpace::default()).const_null();
        let nil_val = self.ayval_const_nil();
        // Layout dos locais: numa função NORMAL os `f.params.len()` primeiros locais são os
        // parâmetros. Numa função ICADA (lambda) são as `n` capturas (locais 0..n) e depois os
        // parâmetros da lambda (locais n..n+np); as capturas são inicializadas no prólogo do CORPO
        // (via `Capture`+`Store`), por isso aqui também precisam do nil-init (para o 1º `Store` ao
        // slot poder libertar o "valor antigo" sem ler memória não inicializada).
        let n_captures = f.lifted_captures.unwrap_or(0) as usize;
        // os locais que recebem um valor de PARÂMETRO directamente (não são inicializados a nil):
        // [param_base, param_base + n_params).
        let param_base = n_captures;
        let n_params = f.params.len();
        for (i, l) in f.locals.iter().enumerate() {
            let is_param_local = i >= param_base && i < param_base + n_params;
            if !is_param_local {
                if matches!(l.ty, Ty::Dynamic) {
                    self.builder.build_store(local_ptrs[i], nil_val).ok()?;
                } else if is_ref_ty(self.mir, &l.ty) {
                    self.builder.build_store(local_ptrs[i], nullptr).ok()?;
                }
            }
        }
        // Um valor refcontado usado num bloco DEPOIS daquele onde nasce (há um `?`, `&&`/`||`,
        // `unwrap_or` ou `match` a meio da expressão) não pode ser libertado no fim do seu bloco.
        // Detém a sua +1 num slot próprio, largada onde o valor morre (ver `liveness`). O slot é
        // nulo sempre que não detém nada, para o release ser um no-op nesses caminhos.
        let cross = CrossBlock::analyse(f, |v| is_ref_ty(self.mir, f.type_of(v)));
        let mut cross_slots: HashMap<ValueId, PointerValue> = HashMap::new();
        for &v in &cross.values {
            let ty = f.type_of(v);
            let storage = local_storage_ty(self.ctx, &self.struct_tys, ty)?;
            let slot = self.builder.build_alloca(storage, "xblk").ok()?;
            self.builder.build_store(slot, self.empty_ref(ty)).ok()?;
            cross_slots.insert(v, slot);
        }

        // o parâmetro-env (só nas funções içadas) é o LLVM-param 0; os args da lambda seguem-se.
        // Numa função normal os args começam no LLVM-param 0.
        let llvm_arg_base = u32::from(f.lifted_captures.is_some());
        // os parâmetros inicializam os locais [param_base..]. Um parâmetro string chega já com a sua
        // +1 (o chamador fez `retain` antes da chamada); o slot passa a detê-la — o `release` de fim
        // de função equilibra-a.
        for i in 0..n_params {
            let pv = fv.get_nth_param(llvm_arg_base + i as u32)?;
            self.builder.build_store(local_ptrs[param_base + i], pv).ok()?;
        }
        // o env (para o `Capture` reconstituir um `AyValue` Closure e ler as capturas).
        let env_ptr: Option<PointerValue> = if f.lifted_captures.is_some() {
            Some(fv.get_nth_param(0)?.into_pointer_value())
        } else {
            None
        };

        // Guarda de recursão (AOT, LE-006/B3): no fim do prólogo (os `alloca` ficam no bloco de
        // entrada, para o mem2reg), verifica se a frame está na zona de guarda no fim da pilha principal e
        // salta para `ayize_rt_stack_overflow` (E0522) se a pilha passou o limite. O corpo do
        // bloco 0 da MIR continua num bloco novo, que passa a ser o alvo de `blocks[0]`.
        let mut blocks = blocks;
        if self.trap_on_error {
            blocks[0] = self.emit_stack_check(fv)?;
        }
        // Uma chamada em cauda à própria função volta aqui.
        let again = f.blocks.iter().any(|b| matches!(b.term, Terminator::Again { .. }));
        let mut sp = None;
        if again {
            // Os agregados reservados a meio do corpo só se largam com o frame, que agora não acaba.
            let grows = |i: &Inst| matches!(i, Inst::TupleMake { .. } | Inst::Binary { op: BinOp::Pow, .. });
            if f.blocks.iter().flat_map(|b| &b.insts).any(grows) {
                sp = Some(self.stack_intrinsic("llvm.stacksave", &[])?.try_as_basic_value().left()?);
            }
            // O LLVM não deixa saltar para o bloco de entrada.
            let start = self.ctx.append_basic_block(fv, "bb0.start");
            self.builder.build_unconditional_branch(start).ok()?;
            blocks[0] = start;
        }
        let owed = if f.takes_owed() { Some(fv.get_last_param()?.into_int_value()) } else { None };
        let out = if f.returned.fresh { Some(fv.get_last_param()?.into_pointer_value()) } else { None };
        let exits = Exits { env: env_ptr.filter(|_| f.tail), sp, param_base, out, owed };

        // mapa ValueId → valor LLVM produzido.
        let mut values: Vec<Option<BasicValueEnum>> = vec![None; f.value_types.len()];

        for (bi, block) in f.blocks.iter().enumerate() {
            self.builder.position_at_end(blocks[bi]);
            for v in &cross.at_entry[bi] {
                self.release_cross(f, *v, &cross_slots)?;
            }
            // Temporários DONOS de string criados neste bloco (StrConst/StrConcat/retorno
            // de Call com `ret_ty == Str`), cada um com +1. São libertados no fim do bloco
            // (antes do terminador) — equilibrando o +1 da sua criação. `Load` de um local
            // NÃO entra aqui (é um *borrow*: alias do ponteiro do slot, sem refcount). Os que
            // ainda são usados noutro bloco também não: vivem no seu slot (ver `cross_slots`).
            let mut owned_tmps: Vec<(BasicValueEnum, Ty)> = Vec::new();
            for (inst, &id) in block.insts.iter().zip(&block.inst_ids) {
                let produced = self.gen_inst(f, inst, &mut values, &local_ptrs, env_ptr)?;
                self.trap_if_error(error_site(inst, self.trap_on_error), checked_error_code(inst))?;
                if let Some(v) = produced {
                    values[id.0 as usize] = Some(v);
                    let owns = inst_owns_ref(self.mir, inst);
                    if let Some(slot) = cross_slots.get(&id) {
                        // um *borrow* só é seguro até ao fim do bloco: quem o empresta pode largar
                        // o objecto nos blocos seguintes (`h(s, match e { A => { s = "x" … } })`).
                        if !owns {
                            self.retain_ty(f.type_of(id), v)?;
                        }
                        self.builder.build_store(*slot, v).ok()?;
                    } else if owns {
                        owned_tmps.push((v, f.type_of(id).clone()));
                    }
                }
            }
            let dying = &cross.at_exit[bi];
            self.gen_block_exit(f, &block.term, &values, &blocks, &local_ptrs, &owned_tmps, dying, &cross_slots, &exits)?;
        }
        Some(())
    }

    /// Emite os `release` de fim de bloco e depois o terminador. A ORDEM é importante para
    /// a correcção do refcount:
    ///
    /// 1. num `Ret` de valor string, `retain` do valor devolvido (o chamador passa a
    ///    deter +1) — feito ANTES dos releases seguintes;
    /// 2. num `Ret`, `release` do valor de cada slot de local `Str` (o slot detinha +1);
    /// 3. em QUALQUER saída do bloco, `release` de cada temporário-dono criado no bloco e de
    ///    cada valor de outro bloco cujo último uso foi neste (`dying`);
    /// 4. o terminador (`br`/`cond_br`/`switch`/`ret`).
    ///
    /// `break`/`continue` baixam para `Br` (passos 1–2 não se aplicam: nenhum local sai de
    /// scope no MIR — o alloca persiste e a próxima iteração liberta o valor antigo no
    /// `Store`); só os temporários-donos do bloco são libertados (passo 3).
    #[allow(clippy::too_many_arguments)]
    fn gen_block_exit(
        &self,
        f: &MirFunction,
        term: &Terminator,
        values: &[Option<BasicValueEnum<'ctx>>],
        blocks: &[BasicBlock<'ctx>],
        local_ptrs: &[PointerValue<'ctx>],
        owned_tmps: &[(BasicValueEnum<'ctx>, Ty)],
        dying: &[ValueId],
        cross_slots: &HashMap<ValueId, PointerValue<'ctx>>,
        exits: &Exits<'ctx>,
    ) -> Option<()> {
        if let (Terminator::Ret(Some(v)), Some(owed)) = (term, exits.owed) {
            self.check_owed(self.val(values, *v)?, owed)?;
        }
        // Numa chamada em cauda, os argumentos (e a closure) ganham a sua +1 antes de se largar o resto.
        let handed: &[ValueId] = match term {
            Terminator::Again { args } | Terminator::TailCall { args, .. } | Terminator::TailClosure { args, .. } => args,
            _ => &[],
        };
        for a in handed {
            if is_ref_ty(self.mir, f.type_of(*a)) {
                self.retain_ty(f.type_of(*a), self.val(values, *a)?)?;
            }
        }
        if let Terminator::TailClosure { callee, .. } = term {
            self.retain_ty(&Ty::Dynamic, self.val(values, *callee)?)?;
        }
        // (1) retain do valor devolvido + (2) release dos slots refcontados — só num `Ret`.
        if !matches!(term, Terminator::Br(_) | Terminator::CondBr { .. } | Terminator::Switch { .. } | Terminator::Unset) {
            if let Terminator::Ret(Some(v)) = term {
                let rty = f.type_of(*v).clone();
                if is_ref_ty(self.mir, &rty) {
                    self.retain_ty(&rty, self.val(values, *v)?)?; // o chamador passa a deter +1
                }
            }
            // (2) liberta o valor de cada slot de local refcontado (Str/List/Dynamic). O valor
            // devolvido já foi retido em (1), por isso libertar o slot que o contém deixa-o
            // em +1 (do chamador) — nunca a 0.
            for (i, l) in f.locals.iter().enumerate() {
                if is_ref_ty(self.mir, &l.ty) {
                    let storage = local_storage_ty(self.ctx, &self.struct_tys, &l.ty)?;
                    let slot = self
                        .builder
                        .build_load(storage, local_ptrs[i], "slotld")
                        .ok()?;
                    self.release_ty(&l.ty, slot)?;
                }
            }
        }
        // (3) liberta os temporários-donos criados neste bloco (toda a saída).
        for (t, ty) in owned_tmps {
            self.release_ty(ty, *t)?;
        }
        for v in dying {
            self.release_cross(f, *v, cross_slots)?;
        }
        if let (Some(env), Terminator::Ret(_) | Terminator::TailCall { .. } | Terminator::TailClosure { .. }) = (exits.env, term) {
            self.rt_release(env.into())?;
        }
        // (4) o terminador.
        match term {
            Terminator::Again { args } => {
                for (i, l) in f.locals.iter().enumerate() {
                    match i.checked_sub(exits.param_base).and_then(|p| args.get(p)) {
                        Some(a) => self.builder.build_store(local_ptrs[i], self.val(values, *a)?).ok()?,
                        // como no prólogo: o primeiro `Store` larga o que lá estiver.
                        None if is_ref_ty(self.mir, &l.ty) => self.builder.build_store(local_ptrs[i], self.empty_ref(&l.ty)).ok()?,
                        None => continue,
                    };
                }
                if let Some(sp) = exits.sp {
                    self.stack_intrinsic("llvm.stackrestore", &[sp.into()])?;
                }
                self.builder.build_unconditional_branch(blocks[0]).ok()?;
                Some(())
            }
            Terminator::TailCall { func, args, owes } => {
                let mut argv: Vec<_> = args.iter().map(|a| self.val(values, *a).map(Into::into)).collect::<Option<_>>()?;
                if self.mir.functions[*func as usize].returned.fresh {
                    argv.push(exits.out?.into());
                }
                if let Some(owed) = exits.owed {
                    argv.push(self.owing(owed, owes.as_ref())?.into());
                }
                let call = self.builder.build_call(self.funcs[*func as usize], &argv, "tail").ok()?;
                self.finish_tail(call)
            }
            Terminator::TailClosure { callee, args, owes } => {
                let owed = self.owing(exits.owed?, owes.as_ref())?;
                self.gen_tail_closure(values, *callee, args, owed)
            }
            Terminator::Ret(Some(v)) if exits.out.is_some() => self.return_struct(f, self.val(values, *v)?.into_pointer_value(), exits.out?),
            _ => self.gen_terminator(term, values, blocks),
        }
    }

    /// Devolve o struct `v`: copia-o para `out`, a não ser que seja um dos que a função recebeu.
    fn return_struct(&self, f: &MirFunction, v: PointerValue<'ctx>, out: PointerValue<'ctx>) -> Option<()> {
        let bd = &self.builder;
        let Ty::Struct(si) = f.ret else { return None };
        let func = bd.get_insert_block()?.get_parent()?;
        if f.returned.given {
            // Numa chamada em cauda à própria função, os structs passados são ainda estes (ver `tail::dying_structs`).
            let mut given = self.ctx.bool_type().const_zero();
            for (i, _) in f.params.iter().enumerate().filter(|(_, t)| **t == f.ret) {
                let param = func.get_nth_param(i as u32)?.into_pointer_value();
                let same = bd.build_int_compare(IntPredicate::EQ, v, param, "same").ok()?;
                given = bd.build_or(given, same, "given").ok()?;
            }
            let given_bb = self.ctx.append_basic_block(func, "ret.given");
            let fresh_bb = self.ctx.append_basic_block(func, "ret.fresh");
            bd.build_conditional_branch(given, given_bb, fresh_bb).ok()?;
            bd.position_at_end(given_bb);
            bd.build_return(Some(&v)).ok()?;
            bd.position_at_end(fresh_bb);
        }
        let sty = self.struct_ty(si);
        let copy = bd.build_load(sty, v, "ret").ok()?;
        bd.build_store(out, copy).ok()?;
        bd.build_return(Some(&out)).ok()?;
        Some(())
    }

    /// `owed` mais o retorno `t`, que esta função deixa por conferir. Ver `ayize_rt_check_owed`.
    fn owing(&self, owed: IntValue<'ctx>, t: Option<&Ty>) -> Option<IntValue<'ctx>> {
        let bit = match t {
            None => return Some(owed),
            Some(Ty::I64) => 1,
            Some(Ty::F64) => 2,
            Some(Ty::Bool) => 4,
            Some(Ty::Str) => 8,
            Some(_) => return None,
        };
        self.builder.build_or(owed, self.ctx.i64_type().const_int(bit, false), "owed").ok()
    }

    /// Confere `v` com o que ficou por conferir. Quase nunca há nada: só então se chama o runtime.
    fn check_owed(&self, v: BasicValueEnum<'ctx>, owed: IntValue<'ctx>) -> Option<()> {
        let bd = &self.builder;
        let none = bd.build_int_compare(IntPredicate::EQ, owed, self.ctx.i64_type().const_zero(), "owednone").ok()?;
        let (_, join) = self.skip_access_if(none, "owed")?;
        let f = self.module.get_function("ayize_rt_check_owed")?;
        bd.build_call(f, &[v.into(), owed.into()], "").ok()?;
        self.trap_if_error(ErrorSite::Dynamic, 0)?;
        self.end_access(join).map(drop)
    }

    /// Faz de `call` uma chamada em cauda garantida e devolve o resultado dela.
    fn finish_tail(&self, call: inkwell::values::CallSiteValue<'ctx>) -> Option<()> {
        call.set_call_convention(TAILCC);
        call.set_tail_call_kind(inkwell::values::LLVMTailCallKind::LLVMTailCallKindMustTail);
        match call.try_as_basic_value().left() {
            Some(r) => self.builder.build_return(Some(&r)).ok()?,
            None => self.builder.build_return(None).ok()?,
        };
        Some(())
    }

    /// Uma closure no lugar desta função. O corpo dela fica dono do env e dos argumentos.
    fn gen_tail_closure(&self, values: &[Option<BasicValueEnum<'ctx>>], callee: ValueId, args: &[ValueId], owed: IntValue<'ctx>) -> Option<()> {
        let bd = &self.builder;
        let cv = self.val(values, callee)?;
        let nargs = self.ctx.i64_type().const_int(args.len() as u64, false);
        let bodyf = self.module.get_function("ayize_rt_closure_body")?;
        let body = bd.build_call(bodyf, &[cv.into(), nargs.into()], "closbody").ok()?.try_as_basic_value().left()?.into_pointer_value();
        let func = bd.get_insert_block()?.get_parent()?;
        let direct_bb = self.ctx.append_basic_block(func, "tail.direct");
        let rt_bb = self.ctx.append_basic_block(func, "tail.rt");
        let none = bd.build_is_null(body, "closnone").ok()?;
        bd.build_conditional_branch(none, rt_bb, direct_bb).ok()?;

        // Não é código nosso, ou é um erro: chama-se pelo runtime, que só pede os valores emprestados.
        bd.position_at_end(rt_bb);
        let args_ptr = self.stack_args(values, args)?;
        self.note_checked_flag()?;
        let callf = self.module.get_function("ayize_rt_closure_call")?;
        let r = bd.build_call(callf, &[cv.into(), args_ptr.into(), nargs.into()], "closrt").ok()?.try_as_basic_value().left()?;
        for a in args {
            self.release_ty(&Ty::Dynamic, self.val(values, *a)?)?;
        }
        self.release_ty(&Ty::Dynamic, cv)?;
        self.trap_if_error(ErrorSite::Dynamic, 0)?;
        self.check_owed(r, owed)?;
        bd.build_return(Some(&r)).ok()?;

        bd.position_at_end(direct_bb);
        let ptr_ty = self.ctx.ptr_type(AddressSpace::default());
        let env = bd.build_extract_value(cv.into_struct_value(), 1, "clospay").ok()?.into_int_value();
        let mut argv: Vec<inkwell::values::BasicMetadataValueEnum> = vec![bd.build_int_to_ptr(env, ptr_ty, "closenv").ok()?.into()];
        for a in args {
            argv.push(self.val(values, *a)?.into());
        }
        argv.push(owed.into());
        self.finish_tail(bd.build_indirect_call(lifted_ty(self.ctx, args.len(), true), body, &argv, "tail").ok()?)
    }

    /// O valor "vazio" de um tipo refcontado: libertá-lo é um no-op.
    fn empty_ref(&self, ty: &Ty) -> BasicValueEnum<'ctx> {
        if matches!(ty, Ty::Dynamic) {
            self.ayval_const_nil()
        } else {
            self.ctx.ptr_type(AddressSpace::default()).const_null().into()
        }
    }

    /// Larga a +1 que o slot de um valor entre blocos detém e esvazia-o, para que outro ponto de
    /// release no mesmo caminho não a largue outra vez.
    fn release_cross(
        &self,
        f: &MirFunction,
        v: ValueId,
        cross_slots: &HashMap<ValueId, PointerValue<'ctx>>,
    ) -> Option<()> {
        let ty = f.type_of(v);
        let slot = *cross_slots.get(&v)?;
        let storage = local_storage_ty(self.ctx, &self.struct_tys, ty)?;
        let held = self.builder.build_load(storage, slot, "xblkld").ok()?;
        self.release_ty(ty, held)?;
        self.builder.build_store(slot, self.empty_ref(ty)).ok()?;
        Some(())
    }

    /// Lê o valor LLVM de um `ValueId` (tem de já ter sido produzido).
    fn val(&self, values: &[Option<BasicValueEnum<'ctx>>], v: ValueId) -> Option<BasicValueEnum<'ctx>> {
        values[v.0 as usize]
    }
    fn ival(&self, values: &[Option<BasicValueEnum<'ctx>>], v: ValueId) -> Option<IntValue<'ctx>> {
        Some(self.val(values, v)?.into_int_value())
    }

    /// Baixa uma instrução; devolve `Some(valor)` se produz um valor SSA, `None` se é um
    /// efeito (Store/StructSet). `None` no `Option<...>` externo = falha de codegen.
    fn gen_inst(
        &self,
        f: &MirFunction,
        inst: &Inst,
        values: &mut [Option<BasicValueEnum<'ctx>>],
        local_ptrs: &[PointerValue<'ctx>],
        env_ptr: Option<PointerValue<'ctx>>,
    ) -> Option<Option<BasicValueEnum<'ctx>>> {
        let some = |v: BasicValueEnum<'ctx>| Some(Some(v));
        match inst {
            Inst::ConstInt(n) => some(self.ctx.i64_type().const_int(*n as u64, true).into()),
            Inst::ConstFloat(x) => some(self.ctx.f64_type().const_float(*x).into()),
            Inst::ConstBool(b) => some(self.ctx.bool_type().const_int(u64::from(*b), false).into()),
            Inst::Binary { op, ty, lhs, rhs } => {
                let r = self.gen_binary(*op, ty, *lhs, *rhs, values)?;
                some(r)
            }
            Inst::Cmp {
                op,
                operand_ty,
                lhs,
                rhs,
            } => {
                let r = self.gen_cmp(*op, operand_ty, *lhs, *rhs, values)?;
                some(r.into())
            }
            Inst::Unary { op, ty, val } => match op {
                UnOp::Neg => {
                    let v = self.val(values, *val)?;
                    if matches!(ty, Ty::F64) {
                        let r = self
                            .builder
                            .build_float_neg(v.into_float_value(), "fneg")
                            .ok()?;
                        some(r.into())
                    } else {
                        // negação inteira VERIFICADA: -x = 0 - x (apanha i64::MIN).
                        let zero = self.ctx.i64_type().const_zero();
                        let r =
                            self.checked_i("llvm.ssub.with.overflow", zero, v.into_int_value(), "neg")?;
                        some(r.into())
                    }
                }
                UnOp::Not => {
                    let v = self.ival(values, *val)?;
                    let r = self.builder.build_not(v, "not").ok()?;
                    some(r.into())
                }
            },
            Inst::IntToFloat(v) => {
                let iv = self.ival(values, *v)?;
                let r = self
                    .builder
                    .build_signed_int_to_float(iv, self.ctx.f64_type(), "sitofp")
                    .ok()?;
                some(r.into())
            }
            Inst::Load(l) => {
                let ty = f.locals[l.0 as usize].ty.clone();
                let storage = local_storage_ty(self.ctx, &self.struct_tys, &ty)?;
                let v = self
                    .builder
                    .build_load(storage, local_ptrs[l.0 as usize], "ld")
                    .ok()?;
                some(v)
            }
            Inst::Store { local, val } => {
                let v = self.val(values, *val)?;
                // Refcount balanceado: um slot de local refcontado detém +1. Ao guardar um
                // novo valor, o slot toma a sua própria referência (`retain(novo)`) e larga a
                // do valor anterior (`release(antigo)`). O slot é inicializado a NULL no
                // prólogo, por isso o primeiro `release(antigo)` é um no-op seguro. Isto
                // mantém a memória limitada num laço que reatribui o mesmo local a cada
                // iteração (o valor antigo é libertado logo no `Store` seguinte).
                let vty = f.type_of(*val).clone();
                if is_ref_ty(self.mir, &vty) {
                    self.retain_ty(&vty, v)?; // o slot toma a sua +1
                    let storage = local_storage_ty(self.ctx, &self.struct_tys, &vty)?;
                    let old = self
                        .builder
                        .build_load(storage, local_ptrs[local.0 as usize], "oldslot")
                        .ok()?;
                    self.release_ty(&vty, old)?; // larga a +1 do valor anterior (NULL/Nil → no-op)
                }
                self.builder.build_store(local_ptrs[local.0 as usize], v).ok()?;
                Some(None)
            }
            Inst::Call { func, args, ret_ty } => {
                let fv = self.funcs[*func as usize];
                // `retain` em cada argumento refcontado: o callee recebe a sua PRÓPRIA +1,
                // que o seu prólogo guarda no slot do parâmetro e o seu epílogo (`Ret`)
                // liberta — balanceado. O temporário do argumento aqui é, ele próprio,
                // libertado no fim deste bloco (se for dono) ou é um *borrow* (Load de local).
                for a in args {
                    let aty = f.type_of(*a).clone();
                    if is_ref_ty(self.mir, &aty) {
                        let av = self.val(values, *a)?;
                        self.retain_ty(&aty, av)?;
                    }
                }
                let mut argv: Vec<inkwell::values::BasicMetadataValueEnum> = args
                    .iter()
                    .map(|a| self.val(values, *a).map(Into::into))
                    .collect::<Option<Vec<_>>>()?;
                let callee = &self.mir.functions[*func as usize];
                if let (true, Ty::Struct(si)) = (callee.returned.fresh, ret_ty) {
                    let n = crate::escape::slots(self.mir, f, inst)?;
                    argv.push(self.struct_slot(self.struct_ty(*si), n)?.into());
                }
                if callee.takes_owed() {
                    argv.push(self.ctx.i64_type().const_zero().into());
                }
                let call = self.builder.build_call(fv, &argv, "call").ok()?;
                call.set_call_convention(fv.get_call_conventions());
                // funções `Unit` (ex.: `print`-only) não devolvem valor legível.
                if matches!(ret_ty, Ty::Unit) {
                    return Some(None);
                }
                let r = call.try_as_basic_value().left()?;
                some(r)
            }
            Inst::StructMake { struct_idx, fields } => {
                if self.mir.structs[*struct_idx as usize].is_heap() {
                    // Caminho de HEAP: aloca uma célula `AyStruct` (+1, dono) e acrescenta cada
                    // campo (já um `AyValue`) por ordem — `struct_set_field` RETÉM o payload de
                    // heap de cada um. O ValueId resulta no PONTEIRO da célula (Ty::Struct circula
                    // por ponteiro); o release de fim de bloco (struct dono) liberta-a.
                    let new = self.module.get_function("ayize_rt_struct_new")?;
                    let tid = self.ctx.i64_type().const_int(u64::from(*struct_idx), false);
                    let nf = self.ctx.i64_type().const_int(fields.len() as u64, false);
                    let sval = self
                        .builder
                        .build_call(new, &[tid.into(), nf.into()], "structnew")
                        .ok()?
                        .try_as_basic_value()
                        .left()?;
                    let setf = self.module.get_function("ayize_rt_struct_set_field")?;
                    for fv in fields {
                        let av = self.val(values, *fv)?;
                        self.builder
                            .build_call(setf, &[sval.into(), av.into()], "structfield")
                            .ok()?;
                    }
                    // a célula circula por PONTEIRO (como Str/List): extrai o payload do AyValue.
                    let ptr = self.ayval_payload_ptr(sval)?;
                    some(ptr.into())
                } else {
                    // Caminho RÁPIDO (campos escalares): agregado numa `alloca` por valor. Fica no bloco de
                    // entrada, para um ciclo não gastar pilha em cada volta.
                    let sty = self.struct_ty(*struct_idx);
                    let sptr = self.struct_slot(sty, crate::escape::slots(self.mir, f, inst)?)?;
                    for (fi, fv) in fields.iter().enumerate() {
                        let v = self.val(values, *fv)?;
                        let fptr = self
                            .builder
                            .build_struct_gep(sty, sptr, fi as u32, "fld")
                            .ok()?;
                        self.builder.build_store(fptr, v).ok()?;
                    }
                    some(sptr.into())
                }
            }
            Inst::StructGet {
                base,
                field_idx,
                field_ty,
            } => {
                let Ty::Struct(si) = f.type_of(*base) else {
                    return None;
                };
                if self.mir.structs[*si as usize].is_heap() {
                    // Caminho de HEAP: reconstrói o `AyValue` Struct a partir do ponteiro e lê o
                    // campo (`struct_field` RETÉM-o → é um temporário-dono, libertado no fim do
                    // bloco). O `field_ty` é `Dynamic` (todos os campos de um struct de heap o são).
                    let sptr = self.val(values, *base)?.into_pointer_value();
                    let sval = self.struct_ayval(sptr)?;
                    let getf = self.module.get_function("ayize_rt_struct_field")?;
                    let idx = self.ctx.i64_type().const_int(u64::from(*field_idx), false);
                    let v = self
                        .builder
                        .build_call(getf, &[sval.into(), idx.into()], "structget")
                        .ok()?
                        .try_as_basic_value()
                        .left()?;
                    some(v)
                } else {
                    let sty = self.struct_ty(*si);
                    let sptr = self.val(values, *base)?.into_pointer_value();
                    let fptr = self
                        .builder
                        .build_struct_gep(sty, sptr, *field_idx, "fld")
                        .ok()?;
                    let fty = scalar_llvm_ty(self.ctx, field_ty)?;
                    let v = self.builder.build_load(fty, fptr, "fget").ok()?;
                    some(v)
                }
            }
            Inst::StructSet {
                base,
                field_idx,
                val,
                ..
            } => {
                // muta o struct partilhado in-place (semântica de referência): escreve no
                // campo através do MESMO ponteiro que `base` carrega.
                let Ty::Struct(si) = f.type_of(*base) else {
                    return None;
                };
                if self.mir.structs[*si as usize].is_heap() {
                    // Caminho de HEAP: `struct_set_at` muta o slot in-place (todos os aliases
                    // vêem), libertando o valor ANTIGO + retendo o novo — espelha o interpretador.
                    let sptr = self.val(values, *base)?.into_pointer_value();
                    let sval = self.struct_ayval(sptr)?;
                    let setat = self.module.get_function("ayize_rt_struct_set_at")?;
                    let idx = self.ctx.i64_type().const_int(u64::from(*field_idx), false);
                    let v = self.val(values, *val)?;
                    self.builder
                        .build_call(setat, &[sval.into(), idx.into(), v.into()], "structset")
                        .ok()?;
                    Some(None)
                } else {
                    let sty = self.struct_ty(*si);
                    let sptr = self.val(values, *base)?.into_pointer_value();
                    let fptr = self
                        .builder
                        .build_struct_gep(sty, sptr, *field_idx, "fld")
                        .ok()?;
                    let v = self.val(values, *val)?;
                    self.builder.build_store(fptr, v).ok()?;
                    Some(None)
                }
            }
            Inst::TupleMake { elems } => {
                let Ty::Tuple(elem_tys) = self.tuple_ty_of(f, elems, values) else {
                    return None;
                };
                let tys: Vec<BasicTypeEnum> = elem_tys
                    .iter()
                    .map(|t| scalar_llvm_ty(self.ctx, t))
                    .collect::<Option<Vec<_>>>()?;
                let agg = self.ctx.struct_type(&tys, false);
                let ptr = self.builder.build_alloca(agg, "tuple").ok()?;
                for (i, e) in elems.iter().enumerate() {
                    let v = self.val(values, *e)?;
                    let eptr = self.builder.build_struct_gep(agg, ptr, i as u32, "tfld").ok()?;
                    self.builder.build_store(eptr, v).ok()?;
                }
                some(ptr.into())
            }
            Inst::TupleExtract {
                base,
                index,
                elem_ty,
            } => {
                let Ty::Tuple(elem_tys) = f.type_of(*base) else {
                    return None;
                };
                let tys: Vec<BasicTypeEnum> = elem_tys
                    .iter()
                    .map(|t| scalar_llvm_ty(self.ctx, t))
                    .collect::<Option<Vec<_>>>()?;
                let agg = self.ctx.struct_type(&tys, false);
                let ptr = self.val(values, *base)?.into_pointer_value();
                let eptr = self
                    .builder
                    .build_struct_gep(agg, ptr, *index as u32, "telem")
                    .ok()?;
                let ety = scalar_llvm_ty(self.ctx, elem_ty)?;
                let v = self.builder.build_load(ety, eptr, "tload").ok()?;
                some(v)
            }
            // ── Strings + print (AEP-0019 Fase 4) ───────────────────────────────────
            Inst::StrConst(bytes) => {
                // os bytes como um array global; chama `ayize_rt_str_from(ptr, len)`.
                let data = self.global_bytes(bytes, "strlit")?;
                let len = self.ctx.i64_type().const_int(bytes.len() as u64, false);
                let from = self.module.get_function("ayize_rt_str_from")?;
                let s = self
                    .builder
                    .build_call(from, &[data.into(), len.into()], "strfrom")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(s)
            }
            Inst::BytesConst(data) => {
                let ptr = self.global_bytes(data, "byteslit")?;
                let len = self.ctx.i64_type().const_int(data.len() as u64, false);
                some(self.call_rt("ayize_rt_bytes_from", &[ptr.into(), len.into()])?)
            }
            Inst::BytesLen { bytes } => {
                let b = self.val(values, *bytes)?;
                some(self.call_rt("ayize_rt_bytes_len", &[b.into()])?)
            }
            Inst::BytesGet { bytes, index } => {
                let b = self.val(values, *bytes)?;
                let i = self.val(values, *index)?;
                some(self.call_rt("ayize_rt_bytes_get", &[b.into(), i.into()])?)
            }
            Inst::BytesSlice { bytes, start, end, inclusive } => {
                let b = self.val(values, *bytes)?;
                let from = self.val(values, *start)?;
                let to = self.val(values, *end)?;
                let incl = self.ctx.i8_type().const_int(u64::from(*inclusive), false);
                some(self.call_rt("ayize_rt_bytes_slice", &[b.into(), from.into(), to.into(), incl.into()])?)
            }
            Inst::StrConcat { lhs, rhs } => {
                let a = self.val(values, *lhs)?;
                let b = self.val(values, *rhs)?;
                let cat = self.module.get_function("ayize_rt_str_concat")?;
                let s = self
                    .builder
                    .build_call(cat, &[a.into(), b.into()], "strcat")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(s)
            }
            Inst::StrEq { lhs, rhs, negate } => {
                let a = self.val(values, *lhs)?;
                let b = self.val(values, *rhs)?;
                let eqfn = self.module.get_function("ayize_rt_str_eq")?;
                let r = self
                    .builder
                    .build_call(eqfn, &[a.into(), b.into()], "streq")
                    .ok()?
                    .try_as_basic_value()
                    .left()?
                    .into_int_value(); // i8 (0/1)
                // converte i8 → i1 (`!= 0`), negando se preciso.
                let zero = self.ctx.i8_type().const_zero();
                let pred = if *negate { IntPredicate::EQ } else { IntPredicate::NE };
                let b1 = self.builder.build_int_compare(pred, r, zero, "streqb").ok()?;
                some(b1.into())
            }
            Inst::ToStr { value, from_ty } => {
                let v = self.val(values, *value)?;
                let fname = match from_ty {
                    Ty::I64 => "ayize_rt_int_to_str",
                    Ty::F64 => "ayize_rt_float_to_str",
                    Ty::Bool => "ayize_rt_bool_to_str",
                    _ => return None,
                };
                // bool chega como i1; o runtime espera i8 — estende (como no `Print`).
                let arg: inkwell::values::BasicMetadataValueEnum = if matches!(from_ty, Ty::Bool) {
                    let i8v = self
                        .builder
                        .build_int_z_extend(v.into_int_value(), self.ctx.i8_type(), "b8")
                        .ok()?;
                    i8v.into()
                } else {
                    v.into()
                };
                let f = self.module.get_function(fname)?;
                let s = self
                    .builder
                    .build_call(f, &[arg], "tostr")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(s)
            }
            Inst::Print { value, ty } => {
                let v = self.val(values, *value)?;
                let fname = match ty {
                    Ty::I64 => "ayize_rt_print_int",
                    Ty::F64 => "ayize_rt_print_float",
                    Ty::Bool => "ayize_rt_print_bool",
                    Ty::Str => "ayize_rt_print_str",
                    _ => return None,
                };
                // bool chega como i1; o runtime espera i8 — estende.
                let arg: inkwell::values::BasicMetadataValueEnum = if matches!(ty, Ty::Bool) {
                    let i8v = self
                        .builder
                        .build_int_z_extend(v.into_int_value(), self.ctx.i8_type(), "b8")
                        .ok()?;
                    i8v.into()
                } else {
                    v.into()
                };
                // O `print` também é um efeito: o runtime suprime-o depois de um erro (overflow,
                // divisão por zero, índice inválido), como a ponte da stdlib — antes imprimia o
                // valor-substituto (`0`) de um acesso inválido.
                self.note_checked_flag()?;
                let pf = self.module.get_function(fname)?;
                self.builder.build_call(pf, &[arg], "print").ok()?;
                Some(None) // efeito; o valor SSA (Unit) nunca é lido
            }
            // ── Listas escalares (AEP-0019 Fase 4) ──────────────────────────────────
            Inst::ListNew { elem_ty, elems } => {
                let is_float = matches!(elem_ty, Ty::F64);
                let n = self.ctx.i64_type().const_int(elems.len() as u64, false);
                let is_float_arg = self
                    .ctx
                    .i8_type()
                    .const_int(u64::from(is_float), false);
                let new = self.module.get_function("ayize_rt_list_new")?;
                let list = self
                    .builder
                    .build_call(new, &[n.into(), is_float_arg.into()], "listnew")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                // guarda cada elemento (os BITS crus de 8 bytes) via `ayize_rt_list_set_raw`.
                let set = self.module.get_function("ayize_rt_list_set_raw")?;
                for (i, e) in elems.iter().enumerate() {
                    let v = self.val(values, *e)?;
                    // i64 directo; f64 → bitcast para i64 (os mesmos 8 bytes).
                    let bits: IntValue<'ctx> = if is_float {
                        self.builder
                            .build_bit_cast(v.into_float_value(), self.ctx.i64_type(), "f2i")
                            .ok()?
                            .into_int_value()
                    } else {
                        v.into_int_value()
                    };
                    let idx = self.ctx.i64_type().const_int(i as u64, false);
                    self.builder
                        .build_call(set, &[list.into(), idx.into(), bits.into()], "listset")
                        .ok()?;
                }
                some(list)
            }
            Inst::ListGet {
                list,
                index,
                elem_ty,
            } => {
                let lv = self.val(values, *list)?;
                let iv = self.ival(values, *index)?;
                let raw = self.list_get_checked(lv, iv)?; // i64 bits (limites verificados)
                // reinterpreta os bits: f64 → bitcast; i64 → directo.
                let out: BasicValueEnum<'ctx> = if matches!(elem_ty, Ty::F64) {
                    self.builder
                        .build_bit_cast(raw, self.ctx.f64_type(), "i2f")
                        .ok()?
                } else {
                    raw.into()
                };
                some(out)
            }
            Inst::ListLen { list } => {
                let lv = self.val(values, *list)?;
                let lenfn = self.module.get_function("ayize_rt_list_len")?;
                let n = self
                    .builder
                    .build_call(lenfn, &[lv.into()], "listlen")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(n)
            }
            // `xs.push(v)` — muta o handle in-place (cresce o buffer). É um efeito; muta
            // através do ponteiro do handle, por isso os aliases (outros locais a deter o
            // MESMO ponteiro) vêem o crescimento. Sem mudança de refcount (não cria um
            // temporário da lista).
            Inst::ListPush {
                list,
                value,
                elem_ty,
            } => {
                let lv = self.val(values, *list)?;
                let v = self.val(values, *value)?;
                // i64 directo; f64 → bitcast para os mesmos 8 bytes (como ListNew/set).
                let bits: IntValue<'ctx> = if matches!(elem_ty, Ty::F64) {
                    self.builder
                        .build_bit_cast(v.into_float_value(), self.ctx.i64_type(), "f2i")
                        .ok()?
                        .into_int_value()
                } else {
                    v.into_int_value()
                };
                let pushfn = self.module.get_function("ayize_rt_list_push_raw")?;
                self.builder
                    .build_call(pushfn, &[lv.into(), bits.into()], "listpush")
                    .ok()?;
                Some(None) // efeito; o valor SSA (Unit) nunca é lido
            }
            // `xs[i] = v` — atribuição indexada VERIFICADA por limites (mesmo flag de erro
            // que o ListGet OOB → E0502). Muta o buffer in-place através do handle, por isso
            // os aliases vêem a alteração. Sem mudança de refcount.
            Inst::ListSet {
                list,
                index,
                value,
                elem_ty,
            } => {
                let lv = self.val(values, *list)?;
                let iv = self.ival(values, *index)?;
                let v = self.val(values, *value)?;
                let bits: IntValue<'ctx> = if matches!(elem_ty, Ty::F64) {
                    self.builder
                        .build_bit_cast(v.into_float_value(), self.ctx.i64_type(), "f2i")
                        .ok()?
                        .into_int_value()
                } else {
                    v.into_int_value()
                };
                self.list_set_checked(lv, iv, bits)?;
                Some(None) // efeito; o valor SSA (Unit) nunca é lido
            }
            // ── Valores DINÂMICOS *tagged* `AyValue` (AEP-0019 Fase 4) ──────────────────
            Inst::Box { value, from_ty } => {
                // Struct de heap: reconstrói o `AyValue` Struct a partir do ponteiro e RETÉM-no
                // (+1) — o AyValue passa a deter a sua própria referência (libertada por
                // val_release no fim do bloco), espelhando `box_str`/`box_list`.
                if matches!(from_ty, Ty::Struct(_)) {
                    let ptr = self.val(values, *value)?.into_pointer_value();
                    let av = self.struct_ayval(ptr)?;
                    self.retain_ty(&Ty::Dynamic, av)?;
                    return some(av);
                }
                let v = self.val(values, *value)?;
                let fname = match from_ty {
                    Ty::I64 => "ayize_rt_box_int",
                    Ty::F64 => "ayize_rt_box_float",
                    Ty::Bool => "ayize_rt_box_bool",
                    Ty::Str => "ayize_rt_box_str",
                    Ty::Bytes => "ayize_rt_box_object",
                    Ty::List(_) => "ayize_rt_box_list",
                    _ => return None,
                };
                // bool chega como i1; o runtime espera i8 — estende.
                let arg: inkwell::values::BasicMetadataValueEnum = if matches!(from_ty, Ty::Bool) {
                    self.builder
                        .build_int_z_extend(v.into_int_value(), self.ctx.i8_type(), "b8")
                        .ok()?
                        .into()
                } else {
                    v.into()
                };
                let f = self.module.get_function(fname)?;
                let r = self
                    .builder
                    .build_call(f, &[arg], "box")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::BoxNil => {
                // box_nil() -> AyValue (Nil; sem heap, no-op no release).
                let f = self.module.get_function("ayize_rt_box_nil")?;
                let r = self
                    .builder
                    .build_call(f, &[], "boxnil")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::Unbox { value, to_ty } => {
                let v = self.val(values, *value)?;
                let fname = match to_ty {
                    Ty::I64 => "ayize_rt_unbox_int",
                    Ty::F64 => "ayize_rt_unbox_float",
                    Ty::Bool => "ayize_rt_unbox_bool",
                    Ty::Str => "ayize_rt_unbox_str",
                    Ty::Bytes => "ayize_rt_unbox_bytes",
                    Ty::List(_) => "ayize_rt_unbox_list",
                    _ => return None,
                };
                let f = self.module.get_function(fname)?;
                let r = self
                    .builder
                    .build_call(f, &[v.into()], "unbox")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                // bool: o runtime devolve i8; o resto da MIR usa i1 — trunca (`!= 0`).
                if matches!(to_ty, Ty::Bool) {
                    let zero = self.ctx.i8_type().const_zero();
                    let b1 = self
                        .builder
                        .build_int_compare(IntPredicate::NE, r.into_int_value(), zero, "ub1")
                        .ok()?;
                    some(b1.into())
                } else {
                    some(r)
                }
            }
            Inst::DynBinary { op, lhs, rhs } => {
                let a = self.val(values, *lhs)?;
                let b = self.val(values, *rhs)?;
                let fname = match op {
                    BinOp::Add => "ayize_rt_dyn_add",
                    BinOp::Sub => "ayize_rt_dyn_sub",
                    BinOp::Mul => "ayize_rt_dyn_mul",
                    BinOp::Div => "ayize_rt_dyn_div",
                    BinOp::Mod => "ayize_rt_dyn_mod",
                    BinOp::Pow => "ayize_rt_dyn_pow",
                };
                let f = self.module.get_function(fname)?;
                let r = self
                    .builder
                    .build_call(f, &[a.into(), b.into()], "dynbin")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::DynCmp { op, lhs, rhs } => {
                let a = self.val(values, *lhs)?;
                let b = self.val(values, *rhs)?;
                let fname = match op {
                    CmpOp::Eq => "ayize_rt_dyn_eq",
                    CmpOp::Ne => "ayize_rt_dyn_ne",
                    CmpOp::Lt => "ayize_rt_dyn_lt",
                    CmpOp::Le => "ayize_rt_dyn_le",
                    CmpOp::Gt => "ayize_rt_dyn_gt",
                    CmpOp::Ge => "ayize_rt_dyn_ge",
                };
                let f = self.module.get_function(fname)?;
                let r = self
                    .builder
                    .build_call(f, &[a.into(), b.into()], "dyncmp")
                    .ok()?
                    .try_as_basic_value()
                    .left()?
                    .into_int_value(); // i8 (0/1)
                let zero = self.ctx.i8_type().const_zero();
                let b1 = self
                    .builder
                    .build_int_compare(IntPredicate::NE, r, zero, "dyncmpb")
                    .ok()?;
                some(b1.into())
            }
            Inst::DynUnary { op, val } => {
                let v = self.val(values, *val)?;
                let fname = match op {
                    UnOp::Neg => "ayize_rt_dyn_neg",
                    UnOp::Not => "ayize_rt_dyn_not",
                };
                let f = self.module.get_function(fname)?;
                let r = self
                    .builder
                    .build_call(f, &[v.into()], "dynun")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::DynPrint { value } => {
                let v = self.val(values, *value)?;
                let f = self.module.get_function("ayize_rt_dyn_print")?;
                self.builder.build_call(f, &[v.into()], "dynprint").ok()?;
                Some(None) // efeito
            }
            Inst::DynTruthy { value } => {
                let v = self.val(values, *value)?;
                let f = self.module.get_function("ayize_rt_dyn_truthy")?;
                let r = self
                    .builder
                    .build_call(f, &[v.into()], "dyntruthy")
                    .ok()?
                    .try_as_basic_value()
                    .left()?
                    .into_int_value(); // i8 (0/1)
                let zero = self.ctx.i8_type().const_zero();
                let b1 = self
                    .builder
                    .build_int_compare(IntPredicate::NE, r, zero, "truthyb")
                    .ok()?;
                some(b1.into())
            }
            Inst::DynToStr { value } => {
                let v = self.val(values, *value)?;
                let f = self.module.get_function("ayize_rt_dyn_to_str")?;
                let s = self
                    .builder
                    .build_call(f, &[v.into()], "dyntostr")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(s)
            }
            // ── Listas DINÂMICAS (elementos AyValue) ────────────────────────────────
            Inst::DynListNew { elems } => {
                let n = self.ctx.i64_type().const_int(elems.len() as u64, false);
                let new = self.module.get_function("ayize_rt_dyn_list_new")?;
                let list = self
                    .builder
                    .build_call(new, &[n.into()], "dynlistnew")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                let init = self.module.get_function("ayize_rt_dyn_list_init")?;
                for (i, e) in elems.iter().enumerate() {
                    let v = self.val(values, *e)?;
                    let idx = self.ctx.i64_type().const_int(i as u64, false);
                    self.builder
                        .build_call(init, &[list.into(), idx.into(), v.into()], "dynlistinit")
                        .ok()?;
                }
                some(list)
            }
            Inst::DynListGet { list, index } => {
                let lv = self.val(values, *list)?;
                let iv = self.ival(values, *index)?;
                // verificação de limites (negativos do fim, OOB → flag), como `list_get_checked`,
                // mas com o `len`/`get` dinâmicos.
                let r = self.dyn_list_get_checked(lv, iv)?;
                // toma a sua própria +1: uma função chamada a seguir, na mesma expressão, pode tirar
                // ou substituir este elemento (`mix(xs[2], tira(xs))`), e o da lista morria com ela.
                self.retain_ty(&Ty::Dynamic, r)?;
                some(r)
            }
            Inst::DynListLen { list } => {
                let lv = self.val(values, *list)?;
                let lenfn = self.module.get_function("ayize_rt_dyn_list_len")?;
                let n = self
                    .builder
                    .build_call(lenfn, &[lv.into()], "dynlistlen")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(n)
            }
            Inst::DynListPush { list, value } => {
                let lv = self.val(values, *list)?;
                let v = self.val(values, *value)?;
                let pushfn = self.module.get_function("ayize_rt_dyn_list_push")?;
                self.builder
                    .build_call(pushfn, &[lv.into(), v.into()], "dynlistpush")
                    .ok()?;
                Some(None)
            }
            Inst::DynListPop { list } => {
                let lv = self.val(values, *list)?;
                let popfn = self.module.get_function("ayize_rt_dyn_list_pop")?;
                // devolve um AyValue (Dynamic): o elemento removido (+1, dono) ou Nil.
                let r = self
                    .builder
                    .build_call(popfn, &[lv.into()], "dynlistpop")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                Some(Some(r))
            }
            Inst::DynListSet { list, index, value } => {
                let lv = self.val(values, *list)?;
                let iv = self.ival(values, *index)?;
                let v = self.val(values, *value)?;
                self.dyn_list_set_checked(lv, iv, v)?;
                Some(None)
            }
            // Não deveria chegar aqui (has_unsupported() já filtrou); defensivo.
            // ── Result (Ok/Err) + `?` (AEP-0019 Fase 4) ──────────────────────────────
            Inst::ResultOk { value } | Inst::ResultErr { value } => {
                // ayize_rt_result_ok/_err(AyValue) -> AyValue (Dynamic, tag Result; +1, dono).
                let fname = if matches!(inst, Inst::ResultOk { .. }) {
                    "ayize_rt_result_ok"
                } else {
                    "ayize_rt_result_err"
                };
                let f = self.module.get_function(fname)?;
                let v = self.val(values, *value)?;
                let r = self.builder.build_call(f, &[v.into()], "result").ok()?;
                some(r.try_as_basic_value().left()?)
            }
            Inst::ResultIsOk { value } => {
                // ayize_rt_result_is_ok(AyValue) -> i8; trunca para i1 (Bool).
                let f = self.module.get_function("ayize_rt_result_is_ok")?;
                let v = self.val(values, *value)?;
                let i8v = self
                    .builder
                    .build_call(f, &[v.into()], "is_ok")
                    .ok()?
                    .try_as_basic_value()
                    .left()?
                    .into_int_value();
                let b = self
                    .builder
                    .build_int_truncate(i8v, self.ctx.bool_type(), "tobool")
                    .ok()?;
                some(b.into())
            }
            Inst::ResultPayload { value } => {
                // ayize_rt_result_payload(AyValue) -> AyValue (BORROW: não retém). Para ser um
                // temporário-DONO (sobreviver para lá do Result), RETEMOS aqui (+1) — equilibrado
                // pelo release de fim de bloco (ver `inst_owns_ref`).
                let f = self.module.get_function("ayize_rt_result_payload")?;
                let v = self.val(values, *value)?;
                let p = self
                    .builder
                    .build_call(f, &[v.into()], "payload")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                self.retain_ty(&Ty::Dynamic, p)?; // toma a sua própria +1
                some(p)
            }
            // ── Enums (tipos-soma) + match (AEP-0019 Fase 4) ──────────────────────────
            Inst::EnumNew { type_id, variant_id, args } => {
                // enum_new(type_id, variant_id, nfields) -> AyValue (Enum; +1, dono); depois
                // set_field por campo (que RETÉM o payload de heap de cada um).
                let i64t = self.ctx.i64_type();
                let new = self.module.get_function("ayize_rt_enum_new")?;
                let ev = self
                    .builder
                    .build_call(
                        new,
                        &[
                            i64t.const_int(u64::from(*type_id), false).into(),
                            i64t.const_int(u64::from(*variant_id), false).into(),
                            i64t.const_int(args.len() as u64, false).into(),
                        ],
                        "enumnew",
                    )
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                let setf = self.module.get_function("ayize_rt_enum_set_field")?;
                for a in args {
                    let av = self.val(values, *a)?; // AyValue (Dynamic)
                    self.builder
                        .build_call(setf, &[ev.into(), av.into()], "enumfield")
                        .ok()?;
                }
                some(ev)
            }
            Inst::EnumVariant { value } => {
                // enum_variant(AyValue) -> i64 (o variant_id, para o switch do match).
                let f = self.module.get_function("ayize_rt_enum_variant")?;
                let v = self.val(values, *value)?;
                let r = self
                    .builder
                    .build_call(f, &[v.into()], "enumvar")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::EnumField { value, index } => {
                // enum_field(AyValue, i64) -> AyValue. O runtime RETÉM o campo (+1) → é um
                // temporário-DONO (sobrevive para lá da vida do enum), libertado no fim do bloco.
                let i64t = self.ctx.i64_type();
                let f = self.module.get_function("ayize_rt_enum_field")?;
                let v = self.val(values, *value)?;
                let r = self
                    .builder
                    .build_call(
                        f,
                        &[v.into(), i64t.const_int(u64::from(*index), false).into()],
                        "enumfld",
                    )
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::DynField { base, name } => {
                // dyn_field(AyValue, name_ptr, len) -> AyValue. Procura o campo POR NOME no registo
                // do tipo do struct (RETÉM o campo +1) → temporário-DONO (libertado no fim do bloco).
                // O nome é uma string-constante global (ptr + len).
                let v = self.val(values, *base)?;
                let bytes = name.as_bytes();
                let nptr = self.global_bytes(bytes, "fldname")?;
                let nlen = self.ctx.i64_type().const_int(bytes.len() as u64, false);
                let f = self.module.get_function("ayize_rt_dyn_field")?;
                let r = self
                    .builder
                    .build_call(f, &[v.into(), nptr.into(), nlen.into()], "dynfld")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::DynTupleGet { base, index } => {
                // tuple_get(AyValue, i) -> AyValue. Extrai o elemento `index` de um tuplo dinâmico
                // (RETÉM +1) → temporário-DONO (libertado no fim do bloco). Não-tuplo / OOB →
                // acende o flag de erro (verificado no fim do `main` → fallback/abort), nunca
                // resultado errado. Caminho de `let (a, b) = <stdcall que devolve tuplo>`.
                let v = self.val(values, *base)?;
                let idx = self.ctx.i64_type().const_int(*index as u64, false);
                let f = self.module.get_function("ayize_rt_tuple_get")?;
                let r = self
                    .builder
                    .build_call(f, &[v.into(), idx.into()], "tupget")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::DynSetField { base, name, val } => {
                // dyn_set_field(AyValue, name_ptr, len, AyValue) — efeito; muta in-place por NOME
                // (release do antigo + retain do novo). Não produz valor SSA legível.
                let b = self.val(values, *base)?;
                let v = self.val(values, *val)?;
                let bytes = name.as_bytes();
                let nptr = self.global_bytes(bytes, "fldname")?;
                let nlen = self.ctx.i64_type().const_int(bytes.len() as u64, false);
                let f = self.module.get_function("ayize_rt_dyn_set_field")?;
                self.builder
                    .build_call(f, &[b.into(), nptr.into(), nlen.into(), v.into()], "dynsetfld")
                    .ok()?;
                Some(None)
            }
            Inst::StructBoxDyn { struct_idx, base } => {
                // Materializa um struct de caminho rápido (agregado escalar numa `alloca`) numa
                // célula `AyStruct` (+1, dono): aloca, lê cada campo escalar, boxa-o (int/float/bool)
                // e acrescenta-o por ordem. A célula circula por PONTEIRO; devolvemos o `AyValue`
                // Struct (dono), libertado por `val_release` no fim do bloco.
                let sd = &self.mir.structs[*struct_idx as usize];
                let sty = self.struct_ty(*struct_idx);
                let sptr = self.val(values, *base)?.into_pointer_value();
                let new = self.module.get_function("ayize_rt_struct_new")?;
                let tid = self.ctx.i64_type().const_int(u64::from(*struct_idx), false);
                let nf = self.ctx.i64_type().const_int(sd.fields.len() as u64, false);
                let sval = self
                    .builder
                    .build_call(new, &[tid.into(), nf.into()], "sboxnew")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                let setf = self.module.get_function("ayize_rt_struct_set_field")?;
                for (fi, (_, fty)) in sd.fields.iter().enumerate() {
                    let fptr = self
                        .builder
                        .build_struct_gep(sty, sptr, fi as u32, "sboxfld")
                        .ok()?;
                    let lty = scalar_llvm_ty(self.ctx, fty)?;
                    let fv = self.builder.build_load(lty, fptr, "sboxget").ok()?;
                    let bfname = match fty {
                        Ty::I64 => "ayize_rt_box_int",
                        Ty::F64 => "ayize_rt_box_float",
                        Ty::Bool => "ayize_rt_box_bool",
                        _ => return None, // fast-path struct só tem campos escalares
                    };
                    let arg: inkwell::values::BasicMetadataValueEnum = if matches!(fty, Ty::Bool) {
                        self.builder
                            .build_int_z_extend(fv.into_int_value(), self.ctx.i8_type(), "b8")
                            .ok()?
                            .into()
                    } else {
                        fv.into()
                    };
                    let bf = self.module.get_function(bfname)?;
                    let av = self
                        .builder
                        .build_call(bf, &[arg], "sboxbox")
                        .ok()?
                        .try_as_basic_value()
                        .left()?;
                    self.builder
                        .build_call(setf, &[sval.into(), av.into()], "sboxset")
                        .ok()?;
                }
                some(sval)
            }
            Inst::MatchFail => {
                // acende o flag E0547 (ramo default inalcançável de um match-expr exaustivo).
                let f = self.module.get_function("ayize_rt_match_fail")?;
                self.builder.build_call(f, &[], "matchfail").ok()?;
                Some(None)
            }
            // ── Closures + chamadas de ordem superior (AEP-0019 Fase 4) ──────────────
            Inst::ClosureNew { lifted_fn, captures } => {
                // closure_new(fn_ptr, n)->AyValue (Closure; +1, dono); depois set_capture por
                // captura (que RETÉM o payload de heap de cada uma). O `fn_ptr` é o endereço da
                // função LLVM içada.
                let i64t = self.ctx.i64_type();
                let body = self.funcs[*lifted_fn as usize];
                let thunk = self.thunks[*lifted_fn as usize];
                let fn_ptr = thunk.unwrap_or(body).as_global_value().as_pointer_value();
                let new = self.module.get_function("ayize_rt_closure_new")?;
                let cv = self
                    .builder
                    .build_call(
                        new,
                        &[fn_ptr.into(), i64t.const_int(captures.len() as u64, false).into()],
                        "closnew",
                    )
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                let setc = self.module.get_function("ayize_rt_closure_set_capture")?;
                for c in captures {
                    let av = self.val(values, *c)?; // AyValue (Dynamic)
                    self.builder
                        .build_call(setc, &[cv.into(), av.into()], "closcap")
                        .ok()?;
                }
                // Fixa a aridade declarada da lambda (params da função içada SEM o `env` = param 0),
                // para a ponte rejeitar um callback chamado com nº de argumentos errado (E0581).
                let arity = self.mir.functions[*lifted_fn as usize].params.len();
                let seta = self.module.get_function("ayize_rt_closure_set_arity")?;
                self.builder
                    .build_call(seta, &[cv.into(), i64t.const_int(arity as u64, false).into()], "closarity")
                    .ok()?;
                if thunk.is_some() {
                    let setb = self.module.get_function("ayize_rt_closure_set_body")?;
                    let body = body.as_global_value().as_pointer_value();
                    self.builder.build_call(setb, &[cv.into(), body.into()], "closbody").ok()?;
                }
                some(cv)
            }
            Inst::Capture { index } => {
                // Reconstitui um AyValue Closure `{ TAG_CLOSURE, env_ptr }` a partir do env recebido
                // e lê a captura `index` (borrow; não retém). `env_ptr` só existe numa função içada.
                let i64t = self.ctx.i64_type();
                let env = env_ptr?;
                let env_int = self
                    .builder
                    .build_ptr_to_int(env, i64t, "envint")
                    .ok()?;
                let ayv_ty = ayval_ty(self.ctx);
                let undef = ayv_ty.get_undef();
                let with_tag = self
                    .builder
                    .build_insert_value(undef, i64t.const_int(10 /* TAG_CLOSURE */, false), 0, "clostag")
                    .ok()?;
                let clo = self
                    .builder
                    .build_insert_value(with_tag, env_int, 1, "closval")
                    .ok()?;
                let f = self.module.get_function("ayize_rt_closure_capture")?;
                let r = self
                    .builder
                    .build_call(
                        f,
                        &[
                            clo.into_struct_value().into(),
                            i64t.const_int(u64::from(*index), false).into(),
                        ],
                        "capget",
                    )
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::ClosureCall { callee, args } => {
                // Chamada indirecta: `fn_ptr(env, args...)`, com o `fn_ptr` da célula. O `env` é o
                // ponteiro da própria célula (o payload do AyValue Closure), que a função içada
                // reembrulha num AyValue Closure para ler as capturas. Se o runtime não dá um
                // `fn_ptr` (não é uma função, é uma função C, ou a aridade não bate), a chamada passa
                // por ele.
                let bd = &self.builder;
                let i64t = self.ctx.i64_type();
                let ptr_ty = self.ctx.ptr_type(AddressSpace::default());
                let ayv = ayval_ty(self.ctx);
                let cv = self.val(values, *callee)?; // AyValue Closure
                let nargs = i64t.const_int(args.len() as u64, false);
                let tail = self.mir.tail_closures;
                let targetf = self.module.get_function(if tail { "ayize_rt_closure_body" } else { "ayize_rt_closure_target" })?;
                let fn_ptr = bd
                    .build_call(targetf, &[cv.into(), nargs.into()], "closfn")
                    .ok()?
                    .try_as_basic_value()
                    .left()?
                    .into_pointer_value();
                let func = bd.get_insert_block()?.get_parent()?;
                let direct_bb = self.ctx.append_basic_block(func, "clos.direct");
                let rt_bb = self.ctx.append_basic_block(func, "clos.rt");
                let join_bb = self.ctx.append_basic_block(func, "clos.join");
                let none = bd.build_is_null(fn_ptr, "closnone").ok()?;
                bd.build_conditional_branch(none, rt_bb, direct_bb).ok()?;

                bd.position_at_end(rt_bb);
                let args_ptr = self.stack_args(values, args)?;
                self.note_checked_flag()?;
                let callf = self.module.get_function("ayize_rt_closure_call")?;
                let slow = bd
                    .build_call(callf, &[cv.into(), args_ptr.into(), nargs.into()], "closrt")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                let rt_end = bd.get_insert_block()?;
                bd.build_unconditional_branch(join_bb).ok()?;

                bd.position_at_end(direct_bb);
                let payload = bd
                    .build_extract_value(cv.into_struct_value(), 1, "clospay")
                    .ok()?
                    .into_int_value();
                let env = bd.build_int_to_ptr(payload, ptr_ty, "closenv").ok()?;
                // Cada arg refcontado recebe a sua PRÓPRIA +1 (o callee guarda-a no slot do param e
                // liberta-a no Ret).
                let mut argv: Vec<inkwell::values::BasicMetadataValueEnum> = vec![env.into()];
                for a in args {
                    let av = self.val(values, *a)?;
                    self.retain_ty(&Ty::Dynamic, av)?;
                    argv.push(av.into());
                }
                if tail {
                    self.rt_retain(env.into())?; // o corpo fica dono dele
                    argv.push(i64t.const_zero().into());
                }
                let call = bd.build_indirect_call(lifted_ty(self.ctx, args.len(), tail), fn_ptr, &argv, "closcall").ok()?;
                if tail {
                    call.set_call_convention(TAILCC);
                }
                let fast = call.try_as_basic_value().left()?;
                let direct_end = bd.get_insert_block()?;
                bd.build_unconditional_branch(join_bb).ok()?;

                bd.position_at_end(join_bb);
                let r = bd.build_phi(ayv, "closres").ok()?;
                r.add_incoming(&[(&slow, rt_end), (&fast, direct_end)]);
                some(r.as_basic_value())
            }
            // ── Chamadas à stdlib pela ponte de marshalling (AEP-0022 Fase 1) ────────────
            Inst::StdCall { module, func, args } => {
                // ayize_rt_call(module_ptr, mlen, func_ptr, flen, args_ptr, nargs) -> AyValue.
                // Os args (já AyValue) vão num array na pilha; a ponte LÊ-os (não consome a posse),
                // por isso não retemos aqui — os temporários-dono dos args libertam-se no fim do
                // bloco como sempre. O resultado é um AyValue dono (libertado no fim do bloco).
                let i64t = self.ctx.i64_type();
                let n = args.len() as u64;
                let args_ptr = self.stack_args(values, args)?;
                let mbytes = module.as_bytes();
                let mptr = self.global_bytes(mbytes, "stdmod")?;
                let mlen = i64t.const_int(mbytes.len() as u64, false);
                let fbytes = func.as_bytes();
                let fptr = self.global_bytes(fbytes, "stdfn")?;
                let flen = i64t.const_int(fbytes.len() as u64, false);
                let nargs = i64t.const_int(n, false);
                self.note_checked_flag()?; // auditoria C2: a ponte recusa efeitos após um erro
                let callf = self.module.get_function("ayize_rt_call")?;
                let r = self
                    .builder
                    .build_call(
                        callf,
                        &[
                            mptr.into(),
                            mlen.into(),
                            fptr.into(),
                            flen.into(),
                            args_ptr.into(),
                            nargs.into(),
                        ],
                        "stdcall",
                    )
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::StdMethod { recv, name, args } => {
                // ayize_rt_method(recv: AyValue, name_ptr, nlen, args_ptr, nargs) -> AyValue.
                // Mesmo empacotamento dos args que `StdCall`; o receptor passa-se por valor.
                let i64t = self.ctx.i64_type();
                let rv = self.val(values, *recv)?;
                let n = args.len() as u64;
                let args_ptr = self.stack_args(values, args)?;
                let nbytes = name.as_bytes();
                let nptr = self.global_bytes(nbytes, "stdmname")?;
                let nlen = i64t.const_int(nbytes.len() as u64, false);
                let nargs = i64t.const_int(n, false);
                self.note_checked_flag()?; // auditoria C2: a ponte recusa efeitos após um erro
                let methf = self.module.get_function("ayize_rt_method")?;
                let r = self
                    .builder
                    .build_call(
                        methf,
                        &[rv.into(), nptr.into(), nlen.into(), args_ptr.into(), nargs.into()],
                        "stdmethod",
                    )
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::ScalarListToDyn { list, elem_is_float } => {
                // ayize_rt_scalar_list_to_dyn(list_ptr, elem_is_float) -> *AyList (dinâmica);
                // depois box_list para AyValue (+1). O resultado é dono (libertado no fim do bloco);
                // a lista dinâmica intermédia larga-se a seguir ao box (`box_list` retém).
                let lv = self.val(values, *list)?.into_pointer_value();
                let i8t = self.ctx.i8_type();
                let flag = i8t.const_int(u64::from(*elem_is_float), false);
                let conv = self.module.get_function("ayize_rt_scalar_list_to_dyn")?;
                let dynl = self
                    .builder
                    .build_call(conv, &[lv.into(), flag.into()], "scal2dyn")
                    .ok()?
                    .try_as_basic_value()
                    .left()?
                    .into_pointer_value();
                let boxf = self.module.get_function("ayize_rt_box_list")?;
                let av = self
                    .builder
                    .build_call(boxf, &[dynl.into()], "scal2dynbox")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                // larga a +1 da lista dinâmica intermédia (o box reteve a sua própria).
                let rel = self.module.get_function("ayize_rt_release")?;
                self.builder.build_call(rel, &[dynl.into()], "scal2dynrel").ok()?;
                some(av)
            }
            // ── Mapas e conjuntos (AEP-0019 Fase 4) ──────────────────────────────────
            Inst::MapNew { pairs } => {
                let new = self.module.get_function("ayize_rt_map_new")?;
                let m = self
                    .builder
                    .build_call(new, &[], "mapnew")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                // box_map(handle) -> AyValue (Dynamic, tag Map; retém o handle, +1, dono).
                let boxfn = self.module.get_function("ayize_rt_box_map")?;
                let boxed = self
                    .builder
                    .build_call(boxfn, &[m.into()], "boxmap")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                // insere os pares (a chave é um ptr AyStr; o valor é um AyValue).
                let insert = self.module.get_function("ayize_rt_map_insert")?;
                for (k, v) in pairs {
                    let kv = self.val(values, *k)?; // ptr AyStr
                    let vv = self.val(values, *v)?; // AyValue
                    self.builder
                        .build_call(insert, &[m.into(), kv.into(), vv.into()], "mapins")
                        .ok()?;
                }
                // a chamada larga o handle cru (box reteve-o); o `AyValue` Map fica como o dono.
                self.rt_release(m)?;
                some(boxed)
            }
            Inst::MapGet { map, key } => {
                let mptr = self.unbox_map(values, *map)?;
                let kv = self.val(values, *key)?;
                let f = self.module.get_function("ayize_rt_map_get")?;
                let r = self
                    .builder
                    .build_call(f, &[mptr.into(), kv.into()], "mapget")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::MapGetOrNil { map, key } => {
                let mptr = self.unbox_map(values, *map)?;
                let kv = self.val(values, *key)?;
                let f = self.module.get_function("ayize_rt_map_get_or_nil")?;
                let r = self
                    .builder
                    .build_call(f, &[mptr.into(), kv.into()], "mapgetnil")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::MapInsert { map, key, value } => {
                let mptr = self.unbox_map(values, *map)?;
                let kv = self.val(values, *key)?;
                let vv = self.val(values, *value)?;
                let f = self.module.get_function("ayize_rt_map_insert")?;
                self.builder
                    .build_call(f, &[mptr.into(), kv.into(), vv.into()], "mapins")
                    .ok()?;
                Some(None)
            }
            Inst::MapLen { map } => {
                let mptr = self.unbox_map(values, *map)?;
                let f = self.module.get_function("ayize_rt_map_len")?;
                let n = self
                    .builder
                    .build_call(f, &[mptr.into()], "maplen")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(n)
            }
            Inst::MapContains { map, key } => {
                let mptr = self.unbox_map(values, *map)?;
                let kv = self.val(values, *key)?;
                let f = self.module.get_function("ayize_rt_map_contains")?;
                let i8v = self
                    .builder
                    .build_call(f, &[mptr.into(), kv.into()], "mapcont")
                    .ok()?
                    .try_as_basic_value()
                    .left()?
                    .into_int_value();
                let b = self.builder.build_int_truncate(i8v, self.ctx.bool_type(), "tobool").ok()?;
                some(b.into())
            }
            Inst::MapRemove { map, key } => {
                let mptr = self.unbox_map(values, *map)?;
                let kv = self.val(values, *key)?;
                let f = self.module.get_function("ayize_rt_map_remove")?;
                let r = self
                    .builder
                    .build_call(f, &[mptr.into(), kv.into()], "maprem")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::MapKeysValues { map, keys } => {
                let mptr = self.unbox_map(values, *map)?;
                let fname = if *keys { "ayize_rt_map_keys" } else { "ayize_rt_map_values" };
                let f = self.module.get_function(fname)?;
                let l = self
                    .builder
                    .build_call(f, &[mptr.into()], "mapkv")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(l)
            }
            Inst::MapKeyAt { map, index } => {
                let mptr = self.unbox_map(values, *map)?;
                let iv = self.ival(values, *index)?;
                let f = self.module.get_function("ayize_rt_map_key_at")?;
                let r = self
                    .builder
                    .build_call(f, &[mptr.into(), iv.into()], "mapkeyat")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::SetNew { elems } => {
                let new = self.module.get_function("ayize_rt_set_new")?;
                let s = self
                    .builder
                    .build_call(new, &[], "setnew")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                let boxfn = self.module.get_function("ayize_rt_box_set")?;
                let boxed = self
                    .builder
                    .build_call(boxfn, &[s.into()], "boxset")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                let add = self.module.get_function("ayize_rt_set_add")?;
                for e in elems {
                    let v = self.val(values, *e)?;
                    self.builder.build_call(add, &[s.into(), v.into()], "setadd").ok()?;
                }
                self.rt_release(s)?;
                some(boxed)
            }
            Inst::SetLen { set } => {
                let sptr = self.unbox_set(values, *set)?;
                let f = self.module.get_function("ayize_rt_set_len")?;
                let n = self
                    .builder
                    .build_call(f, &[sptr.into()], "setlen")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(n)
            }
            Inst::SetAdd { set, value }
            | Inst::SetContains { set, value }
            | Inst::SetRemove { set, value } => {
                let sptr = self.unbox_set(values, *set)?;
                let v = self.val(values, *value)?;
                let fname = match inst {
                    Inst::SetAdd { .. } => "ayize_rt_set_add",
                    Inst::SetContains { .. } => "ayize_rt_set_contains",
                    _ => "ayize_rt_set_remove",
                };
                let f = self.module.get_function(fname)?;
                let i8v = self
                    .builder
                    .build_call(f, &[sptr.into(), v.into()], "setop")
                    .ok()?
                    .try_as_basic_value()
                    .left()?
                    .into_int_value();
                let b = self.builder.build_int_truncate(i8v, self.ctx.bool_type(), "tobool").ok()?;
                some(b.into())
            }
            Inst::SetBinOp { set, other, op } => {
                let sptr = self.unbox_set(values, *set)?;
                let optr = self.unbox_set(values, *other)?;
                let fname = match op {
                    0 => "ayize_rt_set_union",
                    1 => "ayize_rt_set_inter",
                    _ => "ayize_rt_set_diff",
                };
                let f = self.module.get_function(fname)?;
                // devolve um handle de conjunto NOVO (+1); boxa-o e larga o handle cru.
                let newset = self
                    .builder
                    .build_call(f, &[sptr.into(), optr.into()], "setbin")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                let boxfn = self.module.get_function("ayize_rt_box_set")?;
                let boxed = self
                    .builder
                    .build_call(boxfn, &[newset.into()], "boxset")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                self.rt_release(newset)?;
                some(boxed)
            }
            Inst::SetToList { set } => {
                let sptr = self.unbox_set(values, *set)?;
                let f = self.module.get_function("ayize_rt_set_to_list")?;
                let l = self
                    .builder
                    .build_call(f, &[sptr.into()], "settolist")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(l)
            }
            Inst::SetElemAt { set, index } => {
                let sptr = self.unbox_set(values, *set)?;
                let iv = self.ival(values, *index)?;
                let f = self.module.get_function("ayize_rt_set_elem_at")?;
                let r = self
                    .builder
                    .build_call(f, &[sptr.into(), iv.into()], "setelemat")
                    .ok()?
                    .try_as_basic_value()
                    .left()?;
                some(r)
            }
            Inst::Unsupported => None,
        }
    }

    /// Desembrulha um `AyValue` Map (Dynamic) para o ponteiro do `AyMap` (`unbox_list` reutiliza
    /// o payload — qualquer tag de objecto guarda o ponteiro nos mesmos 8 bytes). Como o lowering
    /// só produz `MapGet`/etc. sobre valores que SABE serem mapas, o tag está certo.
    fn unbox_map(&self, values: &[Option<BasicValueEnum<'ctx>>], v: ValueId) -> Option<BasicValueEnum<'ctx>> {
        self.unbox_obj_ptr(values, v)
    }
    /// Idem para `AySet`.
    fn unbox_set(&self, values: &[Option<BasicValueEnum<'ctx>>], v: ValueId) -> Option<BasicValueEnum<'ctx>> {
        self.unbox_obj_ptr(values, v)
    }
    /// Extrai o ponteiro de objecto (payload) de um `AyValue` que SABEMOS carregar um objecto de
    /// heap (Map/Set). O payload é o 2.º campo do agregado `{ i64 tag, i64 payload }`; reinterpreta-
    /// se como ponteiro. Não verifica o tag (o lowering garante-o — só emite estas ops sobre mapas/
    /// conjuntos conhecidos).
    fn unbox_obj_ptr(&self, values: &[Option<BasicValueEnum<'ctx>>], v: ValueId) -> Option<BasicValueEnum<'ctx>> {
        let av = self.val(values, v)?.into_struct_value();
        let payload = self.builder.build_extract_value(av, 1, "payload").ok()?.into_int_value();
        let ptr = self
            .builder
            .build_int_to_ptr(payload, self.ctx.ptr_type(AddressSpace::default()), "objptr")
            .ok()?;
        Some(ptr.into())
    }

    /// Um `AyValue` constante `Nil` (`{ tag = TAG_NIL, payload = 0 }`) para inicializar slots
    /// dinâmicos. Tem de bater com `TAG_NIL` do `ayize-rt`.
    fn ayval_const_nil(&self) -> BasicValueEnum<'ctx> {
        let i64t = self.ctx.i64_type();
        let nil_tag = i64t.const_int(3 /* TAG_NIL */, false);
        let zero = i64t.const_zero();
        ayval_ty(self.ctx).const_named_struct(&[nil_tag.into(), zero.into()]).into()
    }

    /// Extrai o ponteiro de objecto (payload, 2.º campo) de um `AyValue` por VALOR (não por
    /// ValueId), reinterpretando-o como ponteiro. Usado para fazer circular um struct de heap
    /// como PONTEIRO da célula `AyStruct` (como Str/List) a partir do `AyValue` que `struct_new`
    /// devolve.
    fn ayval_payload_ptr(&self, av: BasicValueEnum<'ctx>) -> Option<PointerValue<'ctx>> {
        let payload = self
            .builder
            .build_extract_value(av.into_struct_value(), 1, "spayload")
            .ok()?
            .into_int_value();
        self.builder
            .build_int_to_ptr(payload, self.ctx.ptr_type(AddressSpace::default()), "structptr")
            .ok()
    }

    /// Reconstrói o `AyValue` Struct (`{ tag = TAG_STRUCT, payload = ptr }`) a partir do ponteiro
    /// de uma célula `AyStruct` (a forma como um struct de heap circula). É a inversa de
    /// `ayval_payload_ptr` — usada por `StructGet`/`StructSet`/`box_to_dynamic` para chamar as
    /// funções de runtime, que recebem o `AyValue` por valor.
    fn struct_ayval(&self, ptr: PointerValue<'ctx>) -> Option<BasicValueEnum<'ctx>> {
        let i64t = self.ctx.i64_type();
        let tag = i64t.const_int(11 /* TAG_STRUCT */, false);
        let pint = self.builder.build_ptr_to_int(ptr, i64t, "p2i").ok()?;
        let mut agg = ayval_ty(self.ctx).get_undef();
        agg = self
            .builder
            .build_insert_value(agg, tag, 0, "sttag")
            .ok()?
            .into_struct_value();
        agg = self
            .builder
            .build_insert_value(agg, pint, 1, "stpay")
            .ok()?
            .into_struct_value();
        Some(agg.into())
    }

    /// Chama uma função do runtime que devolve um valor.
    fn call_rt(
        &self,
        name: &str,
        args: &[inkwell::values::BasicMetadataValueEnum<'ctx>],
    ) -> Option<BasicValueEnum<'ctx>> {
        let f = self.module.get_function(name)?;
        self.builder.build_call(f, args, "rt").ok()?.try_as_basic_value().left()
    }

    /// Emite uma chamada a `ayize_rt_retain(obj)` (incrementa a contagem de referências).
    fn rt_retain(&self, obj: BasicValueEnum<'ctx>) -> Option<()> {
        let retain = self.module.get_function("ayize_rt_retain")?;
        self.builder.build_call(retain, &[obj.into()], "retain").ok()?;
        Some(())
    }

    /// Emite uma chamada a `ayize_rt_release(obj)` (decrementa; liberta a 0). `obj` pode ser
    /// NULL (slot string ainda não inicializado) — o runtime trata-o como no-op.
    fn rt_release(&self, obj: BasicValueEnum<'ctx>) -> Option<()> {
        let release = self.module.get_function("ayize_rt_release")?;
        self.builder.build_call(release, &[obj.into()], "release").ok()?;
        Some(())
    }

    /// `retain` de um valor refcontado conforme o seu TIPO MIR: `Str`/`List` → `ayize_rt_retain`
    /// (ponteiro); `Dynamic` → `ayize_rt_val_retain` (AyValue por valor, no-op para escalares).
    fn retain_ty(&self, ty: &Ty, v: BasicValueEnum<'ctx>) -> Option<()> {
        if matches!(ty, Ty::Dynamic) {
            let f = self.module.get_function("ayize_rt_val_retain")?;
            self.builder.build_call(f, &[v.into()], "valretain").ok()?;
            Some(())
        } else {
            self.rt_retain(v)
        }
    }

    /// `release` de um valor refcontado conforme o seu TIPO MIR (ver `retain_ty`).
    fn release_ty(&self, ty: &Ty, v: BasicValueEnum<'ctx>) -> Option<()> {
        if matches!(ty, Ty::Dynamic) {
            let f = self.module.get_function("ayize_rt_val_release")?;
            self.builder.build_call(f, &[v.into()], "valrelease").ok()?;
            Some(())
        } else {
            self.rt_release(v)
        }
    }

    /// Cria um array global `i8` com os `bytes` (sem NUL extra) e devolve um ponteiro para
    /// o seu início — usado por `StrConst` (os bytes UTF-8 do literal).
    fn global_bytes(&self, bytes: &[u8], name: &str) -> Option<PointerValue<'ctx>> {
        let i8t = self.ctx.i8_type();
        let vals: Vec<_> = bytes
            .iter()
            .map(|b| i8t.const_int(u64::from(*b), false))
            .collect();
        let arr = i8t.const_array(&vals);
        let gv = self.module.add_global(arr.get_type(), None, name);
        gv.set_initializer(&arr);
        gv.set_constant(true);
        gv.set_linkage(inkwell::module::Linkage::Private);
        Some(gv.as_pointer_value())
    }

    /// O tipo `Tuple(..)` de uma lista de elementos (a partir dos tipos dos `ValueId`).
    fn tuple_ty_of(
        &self,
        f: &MirFunction,
        elems: &[ValueId],
        _values: &[Option<BasicValueEnum<'ctx>>],
    ) -> Ty {
        Ty::Tuple(elems.iter().map(|e| f.type_of(*e).clone()).collect())
    }

    /// Aritmética binária (`Inst::Binary`): i64 verificado / f64 IEEE.
    fn gen_binary(
        &self,
        op: BinOp,
        ty: &Ty,
        lhs: ValueId,
        rhs: ValueId,
        values: &[Option<BasicValueEnum<'ctx>>],
    ) -> Option<BasicValueEnum<'ctx>> {
        if matches!(ty, Ty::F64) {
            let x = self.val(values, lhs)?.into_float_value();
            let y = self.val(values, rhs)?.into_float_value();
            let bd = &self.builder;
            let r = match op {
                BinOp::Add => bd.build_float_add(x, y, "fadd").ok()?,
                BinOp::Sub => bd.build_float_sub(x, y, "fsub").ok()?,
                BinOp::Mul => bd.build_float_mul(x, y, "fmul").ok()?,
                BinOp::Div => bd.build_float_div(x, y, "fdiv").ok()?,
                // `pow` de floats: o interpretador usa `powf`; chamamos `llvm.pow.f64`.
                BinOp::Pow => self.float_pow(x, y)?,
                BinOp::Mod => return None, // `%` de floats não está no subset
            };
            return Some(r.into());
        }
        // i64 (verificado).
        let x = self.val(values, lhs)?.into_int_value();
        let y = self.val(values, rhs)?.into_int_value();
        let r = match op {
            BinOp::Add => self.checked_i("llvm.sadd.with.overflow", x, y, "add")?,
            BinOp::Sub => self.checked_i("llvm.ssub.with.overflow", x, y, "sub")?,
            BinOp::Mul => self.checked_i("llvm.smul.with.overflow", x, y, "mul")?,
            BinOp::Div => self.checked_div(x, y, false)?,
            BinOp::Mod => self.checked_div(x, y, true)?,
            BinOp::Pow => self.checked_ipow(x, y)?,
        };
        Some(r.into())
    }

    /// `pow` de floats via `llvm.pow.f64` (espelha `a.powf(b)` do interpretador).
    fn float_pow(
        &self,
        x: inkwell::values::FloatValue<'ctx>,
        y: inkwell::values::FloatValue<'ctx>,
    ) -> Option<inkwell::values::FloatValue<'ctx>> {
        use inkwell::intrinsics::Intrinsic;
        let f64t = self.ctx.f64_type();
        let f = Intrinsic::find("llvm.pow")?.get_declaration(&self.module, &[f64t.into(), f64t.into()])?;
        let r = self
            .builder
            .build_call(f, &[x.into(), y.into()], "fpow")
            .ok()?
            .try_as_basic_value()
            .left()?
            .into_float_value();
        Some(r)
    }

    /// Comparação (`Inst::Cmp`) → i1.
    fn gen_cmp(
        &self,
        op: CmpOp,
        operand_ty: &Ty,
        lhs: ValueId,
        rhs: ValueId,
        values: &[Option<BasicValueEnum<'ctx>>],
    ) -> Option<IntValue<'ctx>> {
        let bd = &self.builder;
        match operand_ty {
            Ty::F64 => {
                let x = self.val(values, lhs)?.into_float_value();
                let y = self.val(values, rhs)?.into_float_value();
                let p = match op {
                    CmpOp::Eq => FloatPredicate::OEQ,
                    CmpOp::Ne => FloatPredicate::ONE,
                    CmpOp::Lt => FloatPredicate::OLT,
                    CmpOp::Gt => FloatPredicate::OGT,
                    CmpOp::Le => FloatPredicate::OLE,
                    CmpOp::Ge => FloatPredicate::OGE,
                };
                bd.build_float_compare(p, x, y, "fcmp").ok()
            }
            // i64 e bool comparam como inteiros (bool é i1; ==/!= bastam).
            _ => {
                let x = self.val(values, lhs)?.into_int_value();
                let y = self.val(values, rhs)?.into_int_value();
                let p = match op {
                    CmpOp::Eq => IntPredicate::EQ,
                    CmpOp::Ne => IntPredicate::NE,
                    CmpOp::Lt => IntPredicate::SLT,
                    CmpOp::Gt => IntPredicate::SGT,
                    CmpOp::Le => IntPredicate::SLE,
                    CmpOp::Ge => IntPredicate::SGE,
                };
                bd.build_int_compare(p, x, y, "icmp").ok()
            }
        }
    }

    fn gen_terminator(
        &self,
        term: &Terminator,
        values: &[Option<BasicValueEnum<'ctx>>],
        blocks: &[BasicBlock<'ctx>],
    ) -> Option<()> {
        match term {
            Terminator::Br(t) => {
                self.builder.build_unconditional_branch(blocks[t.0 as usize]).ok()?;
            }
            Terminator::CondBr {
                cond,
                then_blk,
                else_blk,
            } => {
                let c = self.ival(values, *cond)?; // i1
                self.builder
                    .build_conditional_branch(c, blocks[then_blk.0 as usize], blocks[else_blk.0 as usize])
                    .ok()?;
            }
            Terminator::Switch {
                scrutinee,
                cases,
                default,
            } => {
                let s = self.ival(values, *scrutinee)?;
                let i64t = self.ctx.i64_type();
                let arms: Vec<(IntValue, BasicBlock)> = cases
                    .iter()
                    .map(|(v, b)| (i64t.const_int(*v as u64, true), blocks[b.0 as usize]))
                    .collect();
                self.builder
                    .build_switch(s, blocks[default.0 as usize], &arms)
                    .ok()?;
            }
            Terminator::Ret(v) => match v {
                Some(v) => {
                    // O `retain` do valor devolvido e os `release` de fim de função já foram
                    // emitidos por `gen_block_exit` (a transferência de posse para o chamador
                    // e a libertação dos slots/temporários). Aqui só falta o `ret` LLVM.
                    let val = self.val(values, *v)?;
                    self.builder.build_return(Some(&val)).ok()?;
                }
                None => {
                    self.builder.build_return(None).ok()?;
                }
            },
            // `gen_block_exit` trata-os.
            Terminator::Again { .. } | Terminator::TailCall { .. } | Terminator::TailClosure { .. } => return None,
            Terminator::Unset => return None,
        }
        Some(())
    }

    /// Op inteira VERIFICADA via `llvm.s*.with.overflow`: acumula o bit de overflow no
    /// flag global. Devolve o resultado (`i64`).
    fn checked_i(
        &self,
        intrinsic: &str,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
        name: &str,
    ) -> Option<IntValue<'ctx>> {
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
        let res = self.builder.build_extract_value(agg, 0, "res").ok()?.into_int_value();
        let ovf = self.builder.build_extract_value(agg, 1, "ovf").ok()?.into_int_value();
        let cur = self.builder.build_load(i32t, self.overflow, "ofl").ok()?.into_int_value();
        let ovf32 = self.builder.build_int_z_extend(ovf, i32t, "ovf32").ok()?;
        let merged = self.builder.build_or(cur, ovf32, "ofl2").ok()?;
        self.builder.build_store(self.overflow, merged).ok()?;
        Some(res)
    }

    /// Divisão (`/`) ou resto (`%`) inteiros, VERIFICADOS: divisor 0 (e `i64::MIN / -1`)
    /// acendem o flag → `run_main` devolve `None` → o interpretador reporta `E0501`. Sem
    /// UB: divide-se sempre por um divisor "seguro" (1 quando o real é inválido).
    fn checked_div(&self, a: IntValue<'ctx>, b: IntValue<'ctx>, is_rem: bool) -> Option<IntValue<'ctx>> {
        let bd = &self.builder;
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let zero = i64t.const_zero();
        let is_zero = bd.build_int_compare(IntPredicate::EQ, b, zero, "divz").ok()?;
        let min = i64t.const_int(i64::MIN as u64, true);
        let neg1 = i64t.const_int((-1i64) as u64, true);
        let a_min = bd.build_int_compare(IntPredicate::EQ, a, min, "amin").ok()?;
        let b_neg1 = bd.build_int_compare(IntPredicate::EQ, b, neg1, "bneg1").ok()?;
        let ovf = bd.build_and(a_min, b_neg1, "divovf").ok()?;
        let bad = bd.build_or(is_zero, ovf, "divbad").ok()?; // i1
        let cur = bd.build_load(i32t, self.overflow, "ofl").ok()?.into_int_value();
        // O flag guarda o CÓDIGO da causa (501 divisão por zero, 521 `MIN / -1`), para o abort
        // do AOT reportar o código exacto (`checked_error_code` = -1 lê-o daqui). Continua a ser
        // "≠ 0 = erro" para todos os outros leitores; a execução pára no primeiro erro, por isso o
        // `or` nunca mistura dois códigos.
        let cause = bd
            .build_select(is_zero, i32t.const_int(501, false), i32t.const_int(521, false), "divcause")
            .ok()?
            .into_int_value();
        let bad32 = bd.build_select(bad, cause, i32t.const_zero(), "bad32").ok()?.into_int_value();
        let merged = bd.build_or(cur, bad32, "ofl2").ok()?;
        bd.build_store(self.overflow, merged).ok()?;
        let one = i64t.const_int(1, false);
        let safe_b = bd.build_select(bad, one, b, "safeb").ok()?.into_int_value();
        let r = if is_rem {
            bd.build_int_signed_rem(a, safe_b, "srem").ok()?
        } else {
            bd.build_int_signed_div(a, safe_b, "sdiv").ok()?
        };
        Some(r)
    }

    /// `list[index]` VERIFICADO por limites — espelha `norm_index` do interpretador
    /// (negativos contam do fim: `-1` = último) e o seu erro de OOB (E0502). Um índice fora
    /// de limites acende o MESMO flag global que a div-por-zero → no JIT, `run_main` devolve
    /// `None` e o interpretador reporta o erro exacto; no AOT, ver a nota de gap em
    /// `build_c_entry`. Sem UB: quando o índice é inválido, o acesso é SALTADO (ramo
    /// condicional) e o resultado é 0 — descartado, porque o flag já disparou. O runtime volta
    /// a verificar os limites (defesa em profundidade; auditoria C1).
    fn list_get_checked(
        &self,
        list: BasicValueEnum<'ctx>,
        index: IntValue<'ctx>,
    ) -> Option<IntValue<'ctx>> {
        let bd = &self.builder;
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let lenfn = self.module.get_function("ayize_rt_list_len")?;
        let len = bd
            .build_call(lenfn, &[list.into()], "len")
            .ok()?
            .try_as_basic_value()
            .left()?
            .into_int_value();
        // norm = index < 0 ? index + len : index
        let zero = i64t.const_zero();
        let is_neg = bd.build_int_compare(IntPredicate::SLT, index, zero, "ineg").ok()?;
        let plus = bd.build_int_add(index, len, "iplus").ok()?;
        let norm = bd.build_select(is_neg, plus, index, "norm").ok()?.into_int_value();
        // bad = norm < 0 || norm >= len
        let lt0 = bd.build_int_compare(IntPredicate::SLT, norm, zero, "lt0").ok()?;
        let gelen = bd.build_int_compare(IntPredicate::SGE, norm, len, "gelen").ok()?;
        let bad = bd.build_or(lt0, gelen, "oob").ok()?; // i1
        // acende o flag global (igual à div-por-zero).
        let cur = bd.build_load(i32t, self.overflow, "ofl").ok()?.into_int_value();
        let bad32 = bd.build_int_z_extend(bad, i32t, "bad32").ok()?;
        let merged = bd.build_or(cur, bad32, "ofl2").ok()?;
        bd.build_store(self.overflow, merged).ok()?;
        // Índice inválido → SALTA o acesso (nunca toca na memória, nem no slot 0; auditoria C1) e
        // o resultado é 0 (descartado: o flag de erro já disparou). Só o ramo válido lê.
        let (from_bb, join_bb) = self.skip_access_if(bad, "lget")?;
        let getfn = self.module.get_function("ayize_rt_list_get_raw")?;
        let got = bd
            .build_call(getfn, &[list.into(), norm.into()], "lget")
            .ok()?
            .try_as_basic_value()
            .left()?
            .into_int_value();
        let ok_end = self.end_access(join_bb)?;
        let phi = bd.build_phi(i64t, "lget.v").ok()?;
        phi.add_incoming(&[(&got, ok_end), (&zero, from_bb)]);
        Some(phi.as_basic_value().into_int_value())
    }

    /// Se a instrução acabada de emitir acendeu um flag de erro, PÁRA já (ver `trap_on_error`):
    /// no AOT um bloco frio chama `ayize_rt_abort_error` (noreturn) com o código E05xx dinâmico se
    /// houver, senão `0` (aritmética/índice verificado); no JIT regressa da função. Deixa o builder
    /// num bloco de continuação. Não emite nada para `ErrorSite::None`. Aceso o flag, a execução
    /// pára — nunca há código depois dele a correr com o flag já aceso, por isso basta `!= 0`.
    fn trap_if_error(&self, site: ErrorSite, checked_code: i64) -> Option<()> {
        if site == ErrorSite::None {
            return Some(());
        }
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        let bd = &self.builder;
        let flag = bd.build_load(i32t, self.overflow, "trap.ofl").ok()?.into_int_value();
        let mut bad = bd.build_int_compare(IntPredicate::NE, flag, i32t.const_zero(), "trap.chk").ok()?;
        // o código do flag VERIFICADO (estático, ver `checked_error_code`); o dinâmico, se aceso,
        // tem prioridade (é o E05xx exacto capturado pelo runtime).
        let mut code = if checked_code < 0 {
            bd.build_int_z_extend(flag, i64t, "trap.flagcode").ok()?
        } else {
            i64t.const_int(checked_code as u64, false)
        };
        if site == ErrorSite::Dynamic {
            let dynf = self.module.get_function("ayize_rt_dyn_error")?;
            let dyn_code = bd
                .build_call(dynf, &[], "trap.dyn")
                .ok()?
                .try_as_basic_value()
                .left()?
                .into_int_value();
            let dyn_bad = bd.build_int_compare(IntPredicate::NE, dyn_code, i64t.const_zero(), "trap.dynchk").ok()?;
            bad = bd.build_or(bad, dyn_bad, "trap.any").ok()?;
            code = bd.build_select(dyn_bad, dyn_code, code, "trap.code").ok()?.into_int_value();
        }
        let func = bd.get_insert_block()?.get_parent()?;
        let trap_bb = self.ctx.append_basic_block(func, "rt_trap");
        let cont_bb = self.ctx.append_basic_block(func, "rt_cont");
        bd.build_conditional_branch(bad, trap_bb, cont_bb).ok()?;
        bd.position_at_end(trap_bb);
        if self.trap_on_error {
            let abort = self.module.get_function("ayize_rt_abort_error")?;
            bd.build_call(abort, &[code.into()], "trap.abort").ok()?;
            bd.build_unreachable().ok()?;
        } else {
            match func.get_type().get_return_type() {
                None => bd.build_return(None).ok()?,
                Some(t) => {
                    let v = self.early_return_value(t);
                    bd.build_return(Some(&v)).ok()?
                }
            };
        }
        bd.position_at_end(cont_bb);
        Some(())
    }

    /// O valor devolvido por uma função que pára num erro (JIT): `nil` para um `AyValue`
    /// (`{tag, payload}`), zero para o resto. Nunca é lido — o chamador também pára —, mas um
    /// `nil` é o valor menos surpreendente se a ponte da stdlib (um callback) o vir.
    fn early_return_value(&self, t: BasicTypeEnum<'ctx>) -> BasicValueEnum<'ctx> {
        let i64t = self.ctx.i64_type();
        if let BasicTypeEnum::StructType(st) = t {
            let is_ayvalue = st.count_fields() == 2
                && st.get_field_types().iter().all(|f| *f == BasicTypeEnum::IntType(i64t));
            if is_ayvalue {
                let nil_tag = i64t.const_int(ayize_rt::TAG_NIL as u64, false);
                return st.const_named_struct(&[nil_tag.into(), i64t.const_zero().into()]).into();
            }
        }
        t.const_zero()
    }

    /// Põe os argumentos num array na pilha e devolve o endereço do primeiro. O runtime lê-os e não
    /// fica dono. O array é reservado no início da função: reservado aqui, uma chamada dentro de um
    /// ciclo gastava mais pilha a cada volta, até rebentar.
    fn stack_args(&self, values: &[Option<BasicValueEnum<'ctx>>], args: &[ValueId]) -> Option<PointerValue<'ctx>> {
        let bd = &self.builder;
        let i64t = self.ctx.i64_type();
        let here = bd.get_insert_block()?;
        let entry = here.get_parent()?.get_first_basic_block()?;
        match entry.get_first_instruction() {
            Some(i) => bd.position_before(&i),
            None => bd.position_at_end(entry),
        }
        let arr_ty = ayval_ty(self.ctx).array_type(args.len() as u32);
        let arr = bd.build_alloca(arr_ty, "args").ok()?;
        bd.position_at_end(here);
        for (i, a) in args.iter().enumerate() {
            let av = self.val(values, *a)?;
            let at = [i64t.const_zero(), i64t.const_int(i as u64, false)];
            // SAFETY: `i < args.len()`, o tamanho do array.
            let slot = unsafe { bd.build_in_bounds_gep(arr_ty, arr, &at, "arg").ok()? };
            bd.build_store(slot, av).ok()?;
        }
        Some(arr)
    }

    /// Copia o flag de operações verificadas deste módulo (`ayize_overflow`: overflow, div-por-zero,
    /// índice OOB) para o runtime (`ayize_rt_note_checked_flag`) ANTES de uma chamada à ponte da
    /// stdlib. A ponte (`ayize_rt_call`/`ayize_rt_method`) consulta `ayize_rt_error_pending` e recusa
    /// correr qualquer função (fs/os/http/sql) depois de um erro — auditoria C2: antes, o AOT só lia o
    /// flag no fim do `main`, e os efeitos corriam com valores errados (overflow com wrap, etc.).
    fn note_checked_flag(&self) -> Option<()> {
        let i32t = self.ctx.i32_type();
        let cur = self.builder.build_load(i32t, self.overflow, "ofl.note").ok()?;
        let notef = self.module.get_function("ayize_rt_note_checked_flag")?;
        self.builder.build_call(notef, &[cur.into()], "notechk").ok()?;
        Some(())
    }

    /// Abre um ramo "acesso válido" à volta de um acesso a lista: se `bad` (i1), salta DIRECTO para
    /// o bloco de junção sem executar o acesso. Deixa o builder posicionado no bloco do acesso e
    /// devolve `(bloco de origem, bloco de junção)` — o de origem é o predecessor do caminho `bad`
    /// (para o `phi` do resultado). Fechar com `end_access(join)`. (Auditoria C1: antes o índice
    /// inválido era trocado por 0 e o acesso corria na mesma — lia/escrevia o slot 0.)
    fn skip_access_if(
        &self,
        bad: IntValue<'ctx>,
        name: &str,
    ) -> Option<(BasicBlock<'ctx>, BasicBlock<'ctx>)> {
        let from_bb = self.builder.get_insert_block()?;
        let func = from_bb.get_parent()?;
        let ok_bb = self.ctx.append_basic_block(func, &format!("{name}.ok"));
        let join_bb = self.ctx.append_basic_block(func, &format!("{name}.join"));
        self.builder.build_conditional_branch(bad, join_bb, ok_bb).ok()?;
        self.builder.position_at_end(ok_bb);
        Some((from_bb, join_bb))
    }

    /// Fecha o ramo aberto por `skip_access_if`: salta para `join` e posiciona o builder lá.
    /// Devolve o bloco onde o acesso válido terminou (o predecessor "ok" do `phi`).
    fn end_access(&self, join: BasicBlock<'ctx>) -> Option<BasicBlock<'ctx>> {
        let ok_end = self.builder.get_insert_block()?;
        self.builder.build_unconditional_branch(join).ok()?;
        self.builder.position_at_end(join);
        Some(ok_end)
    }

    /// `xs[i] = bits` VERIFICADO por limites — espelho de escrita do `list_get_checked`.
    /// Normaliza negativos (do fim), acende o MESMO flag de erro global em OOB (E0502 igual
    /// ao interpretador) e, num índice inválido, SALTA a escrita (auditoria C1 — antes escrevia no
    /// slot 0 e corrompia `xs[0]`, e o AOT continuava a correr com esse valor).
    fn list_set_checked(
        &self,
        list: BasicValueEnum<'ctx>,
        index: IntValue<'ctx>,
        bits: IntValue<'ctx>,
    ) -> Option<()> {
        let bd = &self.builder;
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let lenfn = self.module.get_function("ayize_rt_list_len")?;
        let len = bd
            .build_call(lenfn, &[list.into()], "len")
            .ok()?
            .try_as_basic_value()
            .left()?
            .into_int_value();
        // norm = index < 0 ? index + len : index
        let zero = i64t.const_zero();
        let is_neg = bd.build_int_compare(IntPredicate::SLT, index, zero, "ineg").ok()?;
        let plus = bd.build_int_add(index, len, "iplus").ok()?;
        let norm = bd.build_select(is_neg, plus, index, "norm").ok()?.into_int_value();
        // bad = norm < 0 || norm >= len → acende o flag global (igual ao ListGet OOB).
        let lt0 = bd.build_int_compare(IntPredicate::SLT, norm, zero, "lt0").ok()?;
        let gelen = bd.build_int_compare(IntPredicate::SGE, norm, len, "gelen").ok()?;
        let bad = bd.build_or(lt0, gelen, "oob").ok()?;
        let cur = bd.build_load(i32t, self.overflow, "ofl").ok()?.into_int_value();
        let bad32 = bd.build_int_z_extend(bad, i32t, "bad32").ok()?;
        let merged = bd.build_or(cur, bad32, "ofl2").ok()?;
        bd.build_store(self.overflow, merged).ok()?;
        // Índice inválido → NÃO escreve (antes escrevia no slot 0, corrompendo `xs[0]`; auditoria C1).
        let (_from_bb, join_bb) = self.skip_access_if(bad, "lset")?;
        let setfn = self.module.get_function("ayize_rt_list_set_raw")?;
        bd.build_call(setfn, &[list.into(), norm.into(), bits.into()], "lset")
            .ok()?;
        self.end_access(join_bb)?;
        Some(())
    }

    /// `list[index]` numa lista DINÂMICA, VERIFICADO por limites — espelho do
    /// `list_get_checked` mas com `ayize_rt_dyn_list_len`/`ayize_rt_dyn_list_get` (elementos
    /// `AyValue`). OOB acende o MESMO flag de overflow/erro → fallback (E0502). Devolve um
    /// `AyValue` (borrow — o `dyn_list_get` não retém; o consumidor retém se guardar).
    fn dyn_list_get_checked(
        &self,
        list: BasicValueEnum<'ctx>,
        index: IntValue<'ctx>,
    ) -> Option<BasicValueEnum<'ctx>> {
        let bd = &self.builder;
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let lenfn = self.module.get_function("ayize_rt_dyn_list_len")?;
        let len = bd
            .build_call(lenfn, &[list.into()], "dlen")
            .ok()?
            .try_as_basic_value()
            .left()?
            .into_int_value();
        let zero = i64t.const_zero();
        let is_neg = bd.build_int_compare(IntPredicate::SLT, index, zero, "ineg").ok()?;
        let plus = bd.build_int_add(index, len, "iplus").ok()?;
        let norm = bd.build_select(is_neg, plus, index, "norm").ok()?.into_int_value();
        let lt0 = bd.build_int_compare(IntPredicate::SLT, norm, zero, "lt0").ok()?;
        let gelen = bd.build_int_compare(IntPredicate::SGE, norm, len, "gelen").ok()?;
        let bad = bd.build_or(lt0, gelen, "oob").ok()?;
        let cur = bd.build_load(i32t, self.overflow, "ofl").ok()?.into_int_value();
        let bad32 = bd.build_int_z_extend(bad, i32t, "bad32").ok()?;
        let merged = bd.build_or(cur, bad32, "ofl2").ok()?;
        bd.build_store(self.overflow, merged).ok()?;
        // Índice inválido → SALTA o acesso e o resultado é `Nil` (auditoria C1: antes lia o elemento
        // 0 — numa lista vazia, memória não inicializada/fora do buffer → ponteiro selvagem).
        let (from_bb, join_bb) = self.skip_access_if(bad, "dget")?;
        let getfn = self.module.get_function("ayize_rt_dyn_list_get")?;
        let got = bd
            .build_call(getfn, &[list.into(), norm.into()], "dget")
            .ok()?
            .try_as_basic_value()
            .left()?;
        let ok_end = self.end_access(join_bb)?;
        let nil = self.ayval_const_nil();
        let phi = bd.build_phi(ayval_ty(self.ctx), "dget.v").ok()?;
        phi.add_incoming(&[(&got, ok_end), (&nil, from_bb)]);
        Some(phi.as_basic_value())
    }

    /// `xs[i] = v` numa lista DINÂMICA, VERIFICADO por limites — espelho do `list_set_checked`
    /// com `ayize_rt_dyn_list_set` (liberta o antigo, retém o novo). OOB → mesmo flag (E0502).
    fn dyn_list_set_checked(
        &self,
        list: BasicValueEnum<'ctx>,
        index: IntValue<'ctx>,
        v: BasicValueEnum<'ctx>,
    ) -> Option<()> {
        let bd = &self.builder;
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let lenfn = self.module.get_function("ayize_rt_dyn_list_len")?;
        let len = bd
            .build_call(lenfn, &[list.into()], "dlen")
            .ok()?
            .try_as_basic_value()
            .left()?
            .into_int_value();
        let zero = i64t.const_zero();
        let is_neg = bd.build_int_compare(IntPredicate::SLT, index, zero, "ineg").ok()?;
        let plus = bd.build_int_add(index, len, "iplus").ok()?;
        let norm = bd.build_select(is_neg, plus, index, "norm").ok()?.into_int_value();
        let lt0 = bd.build_int_compare(IntPredicate::SLT, norm, zero, "lt0").ok()?;
        let gelen = bd.build_int_compare(IntPredicate::SGE, norm, len, "gelen").ok()?;
        let bad = bd.build_or(lt0, gelen, "oob").ok()?;
        let cur = bd.build_load(i32t, self.overflow, "ofl").ok()?.into_int_value();
        let bad32 = bd.build_int_z_extend(bad, i32t, "bad32").ok()?;
        let merged = bd.build_or(cur, bad32, "ofl2").ok()?;
        bd.build_store(self.overflow, merged).ok()?;
        // Índice inválido → NÃO escreve nem liberta (auditoria C1: antes escrevia o elemento 0 e
        // libertava o "antigo" — use-after-free depois de `pop`, overflow numa lista vazia).
        let (_from_bb, join_bb) = self.skip_access_if(bad, "dset")?;
        let setfn = self.module.get_function("ayize_rt_dyn_list_set")?;
        bd.build_call(setfn, &[list.into(), norm.into(), v.into()], "dset")
            .ok()?;
        self.end_access(join_bb)?;
        Some(())
    }

    /// Potência inteira VERIFICADA: espelha `a.checked_pow` do interpretador. Expoente
    /// negativo (`E0512`) e overflow acendem o flag → fallback. Faz-se por um laço de
    /// multiplicações verificadas (o expoente é um valor de runtime).
    fn checked_ipow(&self, base: IntValue<'ctx>, exp: IntValue<'ctx>) -> Option<IntValue<'ctx>> {
        let func = self.builder.get_insert_block()?.get_parent()?;
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());

        // expoente negativo → erro (E0512): acende o flag e usa 0 como expoente seguro.
        let zero = i64t.const_zero();
        let neg = self
            .builder
            .build_int_compare(IntPredicate::SLT, exp, zero, "expneg")
            .ok()?;
        let cur = self.builder.build_load(i32t, self.overflow, "ofl").ok()?.into_int_value();
        let neg32 = self.builder.build_int_z_extend(neg, i32t, "neg32").ok()?;
        let merged = self.builder.build_or(cur, neg32, "ofl2").ok()?;
        self.builder.build_store(self.overflow, merged).ok()?;
        let safe_exp = self
            .builder
            .build_select(neg, zero, exp, "safeexp")
            .ok()?
            .into_int_value();

        // acc = 1; i = 0; while i < safe_exp { acc = acc * base (verificado); i += 1 }
        let acc_ptr = self.builder.build_alloca(i64t, "acc").ok()?;
        let i_ptr = self.builder.build_alloca(i64t, "i").ok()?;
        self.builder.build_store(acc_ptr, i64t.const_int(1, false)).ok()?;
        self.builder.build_store(i_ptr, zero).ok()?;
        let head = self.ctx.append_basic_block(func, "pow.head");
        let body = self.ctx.append_basic_block(func, "pow.body");
        let cont = self.ctx.append_basic_block(func, "pow.cont");
        self.builder.build_unconditional_branch(head).ok()?;

        self.builder.position_at_end(head);
        let i_cur = self.builder.build_load(i64t, i_ptr, "i").ok()?.into_int_value();
        let go = self
            .builder
            .build_int_compare(IntPredicate::SLT, i_cur, safe_exp, "powcmp")
            .ok()?;
        self.builder.build_conditional_branch(go, body, cont).ok()?;

        self.builder.position_at_end(body);
        let acc_cur = self.builder.build_load(i64t, acc_ptr, "acc").ok()?.into_int_value();
        let acc_next = self.checked_i("llvm.smul.with.overflow", acc_cur, base, "powmul")?;
        self.builder.build_store(acc_ptr, acc_next).ok()?;
        let i_next = self
            .builder
            .build_int_add(i_cur, i64t.const_int(1, false), "inext")
            .ok()?;
        self.builder.build_store(i_ptr, i_next).ok()?;
        self.builder.build_unconditional_branch(head).ok()?;

        self.builder.position_at_end(cont);
        let r = self.builder.build_load(i64t, acc_ptr, "acc").ok()?.into_int_value();
        Some(r)
    }

    /// Corre `main` por JIT. Tudo o que pode falhar ANTES de executar dá `NotCompiled`; depois de
    /// executar, um erro dá `RuntimeError` (nunca `NotCompiled` — o chamador não pode re-executar).
    fn run_main(&self) -> JitRun {
        let Some((engine, ret_unit, ret_float)) = self.jit_engine() else { return JitRun::NotCompiled };
        let ret_dyn = self.mir.func_idx.get("main").is_some_and(|i| self.mir.functions[*i as usize].ret == Ty::Dynamic);
        let mut dynamic = None;
        // SAFETY: a assinatura bate com a declarada, e o módulo foi verificado.
        let result = unsafe {
            if ret_unit {
                let Ok(f) = engine.get_function::<unsafe extern "C" fn()>("main") else {
                    return JitRun::NotCompiled;
                };
                f.call();
                JitValue::Unit
            } else if ret_dyn {
                let Ok(f) = engine.get_function::<unsafe extern "C" fn() -> ayize_rt::AyValue>("main") else {
                    return JitRun::NotCompiled;
                };
                dynamic = Some(f.call());
                JitValue::Unit
            } else if ret_float {
                let Ok(f) = engine.get_function::<unsafe extern "C" fn() -> f64>("main") else {
                    return JitRun::NotCompiled;
                };
                JitValue::Float(f.call())
            } else {
                let Ok(f) = engine.get_function::<unsafe extern "C" fn() -> i64>("main") else {
                    return JitRun::NotCompiled;
                };
                JitValue::Int(f.call())
            }
        };
        // overflow/divisão-por-zero/índice OOB verificados (flag por-módulo). Se não o
        // conseguirmos ler, assume erro (conservador: `main` já correu, nunca re-executar às cegas).
        let overflowed = unsafe {
            engine
                .get_function::<unsafe extern "C" fn() -> i32>("ayize_overflow_get")
                .map(|f| f.call() != 0)
                .unwrap_or(true)
        };
        // erro DINÂMICO (tipo/div0/overflow numa op `AyValue`). Lê-se DIRECTO da fn Rust do
        // `ayize-rt` (in-process).
        let code = ayize_rt::ayize_rt_dyn_error();
        if overflowed || code != 0 {
            let effects = ayize_rt::ayize_rt_effects() > 0;
            ayize_rt::ayize_rt_dyn_error_clear();
            return JitRun::RuntimeError { code, effects };
        }
        if let Some(v) = dynamic {
            // SAFETY: `main` acabou sem erro, por isso `v` é um valor válido e nosso.
            let out = unsafe {
                let out = ayize_rt::main_outcome(v);
                ayize_rt::ayize_rt_val_release(v);
                out
            };
            return match out {
                Ok(Some(s)) => JitRun::Ran(JitValue::Text(s)),
                Ok(None) => JitRun::Ran(JitValue::Unit),
                Err(m) => JitRun::Failed(m),
            };
        }
        JitRun::Ran(result)
    }

    /// Prepara o motor JIT (passes, símbolos do runtime, registos de enums/structs) SEM executar
    /// nada do programa. Devolve `(engine, ret_unit, ret_float)`.
    fn jit_engine(&self) -> Option<(inkwell::execution_engine::ExecutionEngine<'ctx>, bool, bool)> {
        let main_idx = *self.mir.func_idx.get("main")?;
        let main_mir = &self.mir.functions[main_idx as usize];
        if !main_mir.params.is_empty() {
            return None;
        }
        let ret_float = matches!(main_mir.ret, Ty::F64);
        let ret_unit = matches!(main_mir.ret, Ty::Unit);
        // int/float/dinâmico são extraíveis como resultado; `Unit` (main que só faz `print`) é
        // executado pelos seus efeitos. O resto (struct/tuplo/bool/string) → fallback ao
        // interpretador (que formata esses valores).
        if !matches!(main_mir.ret, Ty::I64 | Ty::F64 | Ty::Unit | Ty::Dynamic) {
            return None;
        }
        Target::initialize_native(&InitializationConfig::default()).ok()?;
        let triple = TargetMachine::get_default_triple();
        let target = Target::from_triple(&triple).ok()?;
        let tm = target.create_target_machine(
            &triple,
            TargetMachine::get_host_cpu_name().to_str().unwrap_or("generic"),
            TargetMachine::get_host_cpu_features().to_str().unwrap_or(""),
            OptimizationLevel::None,
            RelocMode::Default,
            CodeModel::JITDefault,
        )?;
        self.module.set_triple(&triple);
        self.module
            .set_data_layout(&tm.get_target_data().get_data_layout());
        self.module
            .run_passes("default<O2>", &tm, PassBuilderOptions::create())
            .ok()?;
        // Liga o MCJIT EXPLICITAMENTE. O registo do MCJIT no LLVM é um construtor estático
        // que nada referencia: com `lto = "thin"` (perfil release) o linker descartava-o e
        // `LLVMCreateJITCompilerForModule` falhava ("JIT has not been linked in"). Chamar
        // `LLVMLinkInMCJIT` cria a referência que o mantém no binário. É idempotente.
        inkwell::execution_engine::ExecutionEngine::link_in_mc_jit();

        // O engine é criado sobre uma CÓPIA do módulo, não sobre `self.module`. Motivo: o
        // `LLVMCreateJITCompilerForModule` fica dono do módulo MESMO QUANDO FALHA (o
        // `EngineBuilder` destrói-o), mas o inkwell 0.5 não o regista nesse caminho de erro —
        // o `Drop` do `Module` voltava a destruí-lo (double free → SIGSEGV em
        // `LLVMContext::removeModule`). Com a cópia, um erro só exige esquecer a cópia (já
        // libertada pelo LLVM) e cair no interpretador; `self.module` fica intacto.
        // O `Clone` do inkwell faz `assert!` sobre `verify()` — verificar antes para que um
        // módulo inválido caia no interpretador em vez de entrar em pânico.
        self.module.verify().ok()?;
        let jit_module = self.module.clone();
        let engine = match jit_module.create_jit_execution_engine(OptimizationLevel::None) {
            Ok(e) => e,
            Err(_) => {
                // SAFETY-adjacent: o LLVM já libertou este módulo; dropá-lo seria double free.
                std::mem::forget(jit_module);
                return None;
            }
        };

        // Resolve os símbolos do runtime nativo (`ayize_rt_*`) para os endereços das fns
        // Rust do crate `ayize-rt` (strings/print). Sem isto, um `main` que use strings/
        // `print` falharia a resolução no JIT. Usa o módulo de que o engine é dono.
        bind_runtime(&engine, &jit_module)?;

        // Limpa o flag de erro DINÂMICO (estado global do runtime, partilhado in-process com
        // este teste/CLI) antes de correr `main` — para que um erro de uma execução anterior
        // não contamine esta. (O flag de overflow é por-módulo, reiniciado a cada JIT.)
        ayize_rt::ayize_rt_dyn_error_clear();
        // Conta os efeitos desta execução (prints/stdlib) — decide se um erro pode re-executar.
        ayize_rt::ayize_rt_effects_reset();

        // Regista os callbacks da ponte da stdlib (o `Display` de handles `Object`) — AEP-0022
        // Fase 2. In-process, chamamos a fn Rust directamente (idempotente). No AOT é o prólogo
        // do C-entry que o faz. Sem isto, `print(<tensor>)` no JIT daria `<object>` em vez de
        // `<Tensor>`. É barato e seguro chamar sempre (regista um ponteiro de função).
        unsafe {
            ayize_rt_std::ayize_rt_std_init();
        }

        // Regista os nomes das variantes dos enums no runtime (registo global in-process) antes de
        // correr `main` — para o `Display` imprimir `Circle(2.0)`/`Empty` igual ao interpretador.
        // No JIT chamamos a fn Rust directamente (mesmo processo); no AOT é o prólogo do C-entry.
        for (type_id, e) in self.mir.enums.iter().enumerate() {
            for (variant_id, (name, _)) in e.variants.iter().enumerate() {
                // SAFETY: `name` é uma string Rust válida (bytes UTF-8, len correcto).
                unsafe {
                    ayize_rt::ayize_rt_enum_register(
                        type_id as i64,
                        variant_id as i64,
                        name.as_ptr(),
                        name.len() as i64,
                    );
                }
            }
        }

        // Idem para os nomes (tipo + campos) de TODOS os structs — o `Display` rende
        // `User { age: 30, name: "Ana" }` igual ao interpretador (campos por ordem alfabética), e o
        // `DynField` precisa do registo de nomes mesmo para structs de caminho rápido que sejam
        // boxados (`StructBoxDyn`) para fluir como `Dynamic` (ex.: capturados por uma closure).
        for (type_id, sd) in self.mir.structs.iter().enumerate() {
            // os pares (ptr, len) dos nomes dos campos; mantêm-se vivos durante a chamada.
            let field_names: Vec<ayize_rt::FieldName> = sd
                .fields
                .iter()
                .map(|(n, _)| ayize_rt::FieldName { ptr: n.as_ptr(), len: n.len() as i64 })
                .collect();
            // SAFETY: ponteiros/len válidos enquanto durar a chamada (vivem em `self.mir`/`field_names`).
            unsafe {
                ayize_rt::ayize_rt_struct_register(
                    type_id as i64,
                    sd.name.as_ptr(),
                    sd.name.len() as i64,
                    field_names.len() as i64,
                    field_names.as_ptr(),
                );
            }
        }

        Some((engine, ret_unit, ret_float))
    }

    /// **AOT**: emite um ficheiro-objecto a partir do módulo (com uma entrada C-ABI
    /// `int main()`) e liga-o num binário nativo em `out_path` via o linker do sistema.
    fn emit_native(self, out_path: &std::path::Path, main_ret: MainRet, ffi_allow: &[String], build: &NativeBuild) -> Result<(), String> {
        // A função `main` da Ayize colide com a entrada C `main`. Renomeia-a para
        // `ayize_main` (os locais de chamada referenciam o `FunctionValue`, não o nome,
        // por isso a renomeação é segura).
        let ayize_main = self
            .module
            .get_function("main")
            .ok_or_else(|| "native build: missing main".to_string())?;
        ayize_main.as_global_value().set_name("ayize_main");

        // Constrói a entrada C-ABI que chama `ayize_main`, formata e imprime o resultado.
        self.build_c_entry(ayize_main, main_ret, ffi_allow)
            .ok_or_else(|| "native build: failed to emit the C entry point".to_string())?;

        // TargetMachine do alvo (reloc PIC para um executável PIE).
        let tm = build.target_machine()?;
        self.module.set_triple(&tm.get_triple());
        self.module
            .set_data_layout(&tm.get_target_data().get_data_layout());
        // LTO desligado (interacção conhecida LLVM/LTO documentada em build.rs); um O2
        // simples ao módulo basta.
        self.module
            .run_passes("default<O2>", &tm, PassBuilderOptions::create())
            .map_err(|e| format!("native build: optimization passes failed: {e}"))?;
        self.module
            .verify()
            .map_err(|e| format!("native build: module verification failed: {e}"))?;

        if std::env::var("AYIZE_DUMP_IR").is_ok() {
            eprintln!("{}", self.module.print_to_string().to_string());
        }
        // Emite o ficheiro-objecto para um temporário ÚNICO num directório privado (auditoria M3:
        // antes era `<out>.o` ao lado do binário — apagava um ficheiro do utilizador com esse nome).
        // Removido no `Drop` do `ObjTemp` (no fim desta função, com sucesso ou erro).
        let obj = crate::native_link::ObjTemp::create()?;
        tm.write_to_file(&self.module, FileType::Object, obj.path())
            .map_err(|e| format!("native build: object emission failed: {e}"))?;

        // Escolhe a staticlib do runtime a ligar:
        //   - se o programa chama a stdlib (`StdCall`/`StdMethod`, AEP-0022) → `libayize_rt_std.a`,
        //     que embute interp+stdlib + reexporta TODOS os símbolos `ayize_rt_*` (puxa o `ayize-rt`);
        //   - senão → a `libayize_rt.a` "pura" (binário pequeno, core-only).
        let uses_std = mir_uses_stdlib(self.mir);
        // A staticlib é fixada pelo CARIMBO de ABI (auditoria M2): só se liga uma que contenha o
        // carimbo do `ayize-rt` (e, para a ponte, o do `ayize-rt-std`) do MESMO build deste compilador.
        let (stem, stamps): (_, &[&[u8]]) = if uses_std {
            ("libayize_rt_std", &[ayize_rt_std::ABI_STAMP.as_bytes(), ayize_rt::ABI_STAMP.as_bytes()])
        } else {
            ("libayize_rt", &[ayize_rt::ABI_STAMP.as_bytes()])
        };
        let exe = obj.exe_path();
        match build {
            // Liga com `$CC` (ou `cc`), com flags de hardening (auditoria M1).
            NativeBuild::Host(_) => {
                let rt_lib = crate::native_link::locate_staticlib(stem, stamps)?;
                crate::native_link::link_object(obj.path(), &exe, &rt_lib, build.target())?;
            }
            NativeBuild::Target(t, file) => {
                let rt_lib = obj.dir().join(format!("{stem}.a"));
                file(&format!("{stem}.a"), &rt_lib)?;
                // A versão é a mesma (o pacote foi verificado); o carimbo apanha outro commit dela.
                if !crate::native_link::file_contains_stamps(&rt_lib, stamps).map_err(|e| format!("native build: {e}"))? {
                    return Err(format!(
                        "native build: the native libraries installed for {} are from another build of ayize\n  fix: ayize toolchain add {} --native",
                        t.name(), t.name()
                    ));
                }
                if t.is_musl() {
                    for f in crate::native_link::MUSL_FILES {
                        file(f, &obj.dir().join(f))?;
                    }
                    crate::native_link::link_musl(obj.dir(), obj.path(), &rt_lib, &exe)?;
                } else {
                    crate::native_link::link_object(obj.path(), &exe, &rt_lib, Some(t))?;
                }
            }
        }
        crate::native_link::install_exe(&exe, out_path)
    }

    /// Emite uma função C-ABI `int main()` que chama `ayize_main` e:
    ///   - para um retorno ESCALAR (int/float/bool): imprime o resultado pelas funções de
    ///     `print` do runtime — o mesmo texto do `ayize run`;
    ///   - para um retorno UNIDADE (`fn main() { print(...) }`): apenas chama `ayize_main`
    ///     (os `print` já produziram a saída) e devolve 0 — sem formatar nada.
    ///
    /// Gerar a entrada em IR evita um ficheiro `.c` separado — liga-se à libc + runtime.
    /// Emite, na posição corrente do builder, uma chamada a `ayize_rt_enum_register` por cada
    /// variante de cada enum do programa — injetando a tabela de nomes (type_id, variant_id →
    /// nome) que o `Display` do runtime usa. Os nomes são arrays `i8` globais (constantes). É um
    /// no-op se o programa não tem enums.
    fn emit_enum_registration(&self) -> Option<()> {
        let reg = self.module.get_function("ayize_rt_enum_register")?;
        let i64t = self.ctx.i64_type();
        for (type_id, e) in self.mir.enums.iter().enumerate() {
            for (variant_id, (name, _arity)) in e.variants.iter().enumerate() {
                let bytes = name.as_bytes();
                let gname = format!("enumname_{type_id}_{variant_id}");
                let ptr = self.global_bytes(bytes, &gname)?;
                self.builder
                    .build_call(
                        reg,
                        &[
                            i64t.const_int(type_id as u64, false).into(),
                            i64t.const_int(variant_id as u64, false).into(),
                            ptr.into(),
                            i64t.const_int(bytes.len() as u64, false).into(),
                        ],
                        "enumreg",
                    )
                    .ok()?;
            }
        }
        Some(())
    }

    /// AOT: emite uma chamada a `ayize_rt_struct_register` por cada struct — injeta a tabela de
    /// nomes (type_id → nome-do-tipo + nomes-dos-campos) que o `Display` do runtime usa E que o
    /// `DynField` precisa para a procura por nome (mesmo num struct de caminho rápido boxado por
    /// `StructBoxDyn`). Para cada struct constrói um array global de `FieldName`
    /// (`{ i8* ptr, i64 len }`) com os nomes dos campos. No-op se o programa não tem structs.
    fn emit_struct_registration(&self) -> Option<()> {
        let reg = self.module.get_function("ayize_rt_struct_register")?;
        let i64t = self.ctx.i64_type();
        let ptrt = self.ctx.ptr_type(AddressSpace::default());
        // o tipo LLVM de `FieldName` (`#[repr(C)] { *const u8, i64 }`).
        let fname_ty = self.ctx.struct_type(&[ptrt.into(), i64t.into()], false);
        for (type_id, sd) in self.mir.structs.iter().enumerate() {
            // array global dos `FieldName` dos campos (ponteiro para o nome + comprimento).
            let mut entries: Vec<inkwell::values::StructValue> = Vec::with_capacity(sd.fields.len());
            for (fi, (fname, _)) in sd.fields.iter().enumerate() {
                let bytes = fname.as_bytes();
                let gname = format!("structfld_{type_id}_{fi}");
                let p = self.global_bytes(bytes, &gname)?;
                let entry = fname_ty.const_named_struct(&[
                    p.into(),
                    i64t.const_int(bytes.len() as u64, false).into(),
                ]);
                entries.push(entry);
            }
            let arr = fname_ty.const_array(&entries);
            let arr_g = self
                .module
                .add_global(arr.get_type(), None, &format!("structflds_{type_id}"));
            arr_g.set_initializer(&arr);
            arr_g.set_constant(true);
            arr_g.set_linkage(inkwell::module::Linkage::Private);

            let tname_bytes = sd.name.as_bytes();
            let tname_ptr = self.global_bytes(tname_bytes, &format!("structname_{type_id}"))?;
            self.builder
                .build_call(
                    reg,
                    &[
                        i64t.const_int(type_id as u64, false).into(),
                        tname_ptr.into(),
                        i64t.const_int(tname_bytes.len() as u64, false).into(),
                        i64t.const_int(sd.fields.len() as u64, false).into(),
                        arr_g.as_pointer_value().into(),
                    ],
                    "structreg",
                )
                .ok()?;
        }
        Some(())
    }

    fn build_c_entry(&self, ayize_main: FunctionValue<'ctx>, main_ret: MainRet, ffi_allow: &[String]) -> Option<()> {
        let i32t = self.ctx.i32_type();
        // `int main()`.
        let main_fn = self.module.add_function("main", i32t.fn_type(&[], false), None);
        let entry = self.ctx.append_basic_block(main_fn, "entry");
        self.builder.position_at_end(entry);

        // fronteira de pânico (LE-006): um pânico do runtime vira `[E0500]` + exit 1, em vez
        // de SIGABRT. Primeira coisa a correr, antes de qualquer registo ou código `.az`.
        let rt_init = self.module.get_function("ayize_rt_init")?;
        self.builder.build_call(rt_init, &[], "rtinit").ok()?;

        // regista os nomes das variantes dos enums ANTES de correr `main` (o `Display` precisa
        // deles para imprimir `Circle(2.0)`/`Empty` igual ao interpretador).
        self.emit_enum_registration()?;
        // idem para os nomes (tipo + campos) dos structs de heap (`User { age: 30, name: "Ana" }`).
        self.emit_struct_registration()?;
        // regista os callbacks da ponte da stdlib (o `Display` de handles `Object`) — AEP-0022
        // Fase 2. Só se o programa usa a stdlib (`StdCall`/`StdMethod`); no-op caso contrário.
        if mir_uses_stdlib(self.mir) {
            if let Some(init) = self.module.get_function("ayize_rt_std_init") {
                self.builder.build_call(init, &[], "stdinit").ok()?;
            }
            if mir_uses_ffi(self.mir) {
                let list = ffi_allow.join("\0");
                let p = self.global_bytes(list.as_bytes(), "ffi_allow")?;
                let n = self.ctx.i64_type().const_int(list.len() as u64, false);
                let f = self.module.get_function("ayize_rt_std_ffi_allow")?;
                self.builder.build_call(f, &[p.into(), n.into()], "ffiallow").ok()?;
            }
        }

        // chama a `main` da Ayize.
        let call = self.builder.build_call(ayize_main, &[], "r").ok()?;

        // Verifica o flag de erro de runtime (overflow / div-por-zero / índice OOB). No AOT
        // não há interpretador para reportar o código exacto, por isso, se o flag disparou,
        // chamamos `ayize_rt_abort_error` (escreve para stderr e sai != 0) — o programa FALHA
        // de forma observável, como o interpretador. Faz-se DEPOIS de `ayize_main` (o flag já
        // reflecte tudo o que correu) e ANTES de formatar/imprimir o resultado.
        let flag = self.builder.build_load(i32t, self.overflow, "errflag").ok()?.into_int_value();
        let ovf_err = self
            .builder
            .build_int_compare(IntPredicate::NE, flag, i32t.const_zero(), "haserr")
            .ok()?;
        // também o flag de erro DINÂMICO (`ayize_rt_dyn_error()` != 0): erro de tipo/div0/
        // overflow numa op `AyValue`. No AOT não há interpretador para o código exacto → aborta.
        let dyn_err_fn = self.module.get_function("ayize_rt_dyn_error")?;
        let dyn_flag = self
            .builder
            .build_call(dyn_err_fn, &[], "dynerr")
            .ok()?
            .try_as_basic_value()
            .left()?
            .into_int_value();
        let dyn_errored = self
            .builder
            .build_int_compare(IntPredicate::NE, dyn_flag, self.ctx.i64_type().const_zero(), "hasdynerr")
            .ok()?;
        let errored = self.builder.build_or(ovf_err, dyn_errored, "anyerr").ok()?;
        let err_bb = self.ctx.append_basic_block(main_fn, "rt_error");
        let ok_bb = self.ctx.append_basic_block(main_fn, "rt_ok");
        self.builder.build_conditional_branch(errored, err_bb, ok_bb).ok()?;
        // bloco de erro: aborta (noreturn). Reporta o código EXACTO — o dinâmico (`dyn_flag`, um
        // E05xx capturado) se presente, senão `0` (= o flag de aritmética/índice verificado, cuja
        // causa é overflow/div0/índice). Antes passava-se nada e imprimia-se sempre a enumeração de
        // 3 causas, mesmo para erros de aridade/tipo/rede (painel Guido).
        self.builder.position_at_end(err_bb);
        let abort = self.module.get_function("ayize_rt_abort_error")?;
        let i64z = self.ctx.i64_type().const_zero();
        let abort_code = self
            .builder
            .build_select(dyn_errored, dyn_flag, i64z, "abortcode")
            .ok()?
            .into_int_value();
        self.builder.build_call(abort, &[abort_code.into()], "abort").ok()?;
        self.builder.build_unreachable().ok()?;
        // bloco normal: continua com a formatação/impressão do resultado.
        self.builder.position_at_end(ok_bb);

        // Imprime o resultado pelas MESMAS funções do `print` (runtime) — logo igual ao `ayize
        // run`. (O `printf` com `%g` perdia precisão e mostrava o enum interno, `Int(42)`.)
        let printer = match main_ret {
            MainRet::Int => Some("ayize_rt_print_int"),
            MainRet::Float => Some("ayize_rt_print_float"),
            MainRet::Bool => Some("ayize_rt_print_bool"),
            MainRet::Unit | MainRet::Dynamic => None,
        };
        if matches!(main_ret, MainRet::Dynamic) {
            let ret = call.try_as_basic_value().left()?;
            let f = self.module.get_function("ayize_rt_main_result")?;
            let status = self.builder.build_call(f, &[ret.into()], "status").ok()?.try_as_basic_value().left()?;
            self.builder.build_return(Some(&status)).ok()?;
            return Some(());
        }
        if let Some(fname) = printer {
            let ret = call.try_as_basic_value().left()?;
            // bool chega como i1; o runtime espera i8 — estende.
            let arg: inkwell::values::BasicMetadataValueEnum = if matches!(main_ret, MainRet::Bool) {
                self.builder
                    .build_int_z_extend(ret.into_int_value(), self.ctx.i8_type(), "b8")
                    .ok()?
                    .into()
            } else {
                ret.into()
            };
            let pf = self.module.get_function(fname)?;
            self.builder.build_call(pf, &[arg], "print").ok()?;
        }

        self.builder.build_return(Some(&i32t.const_zero())).ok()?;
        Some(())
    }
}

/// `true` se o programa chama o módulo `ffi`.
fn mir_uses_ffi(mir: &MirProgram) -> bool {
    mir.functions.iter().flat_map(|f| &f.blocks).flat_map(|b| &b.insts).any(|i| {
        matches!(i, Inst::StdCall { module, .. } if module == "ffi")
    })
}

/// `true` se a MIR contém alguma chamada à stdlib pela ponte (`StdCall`/`StdMethod`, AEP-0022) ou cria,
/// lê ou desembrulha um `bytes`, que vive na ponte —
/// o que decide se o AOT liga `libayize_rt_std.a` (grande) em vez de `libayize_rt.a` (pequena).
fn mir_uses_stdlib(mir: &MirProgram) -> bool {
    mir.functions.iter().any(|f| {
        f.blocks.iter().any(|b| {
            b.insts
                .iter()
                .any(|i| {
                    matches!(
                        i,
                        Inst::StdCall { .. }
                            | Inst::StdMethod { .. }
                            | Inst::BytesConst(_)
                            | Inst::BytesLen { .. }
                            | Inst::BytesGet { .. }
                            | Inst::BytesSlice { .. }
                            | Inst::Unbox { to_ty: Ty::Bytes, .. }
                    )
                })
        })
    })
}

/// Liga, no JIT, cada símbolo `ayize_rt_*` declarado no módulo ao endereço da função Rust
/// correspondente do crate `ayize-rt`, via `add_global_mapping`. Só mapeia os símbolos
/// que o módulo realmente declara (os outros foram removidos pelo DCE). Devolve `None` se
/// um símbolo declarado não tiver mapeamento conhecido (não devia acontecer).
///
/// As funções são referenciadas pelo seu endereço (`as usize`), o que impede o linker de
/// as remover por dead-stripping (estão referenciadas a partir deste código).
fn bind_runtime<'ctx>(
    engine: &inkwell::execution_engine::ExecutionEngine<'ctx>,
    module: &Module<'ctx>,
) -> Option<()> {
    // (nome do símbolo, endereço da fn Rust). A ordem não importa.
    let table: &[(&str, usize)] = &[
        ("ayize_rt_str_from", ayize_rt::ayize_rt_str_from as *const () as usize),
        ("ayize_rt_str_concat", ayize_rt::ayize_rt_str_concat as *const () as usize),
        ("ayize_rt_str_eq", ayize_rt::ayize_rt_str_eq as *const () as usize),
        ("ayize_rt_str_len", ayize_rt::ayize_rt_str_len as *const () as usize),
        ("ayize_rt_int_to_str", ayize_rt::ayize_rt_int_to_str as *const () as usize),
        ("ayize_rt_float_to_str", ayize_rt::ayize_rt_float_to_str as *const () as usize),
        ("ayize_rt_bool_to_str", ayize_rt::ayize_rt_bool_to_str as *const () as usize),
        ("ayize_rt_retain", ayize_rt::ayize_rt_retain as *const () as usize),
        ("ayize_rt_release", ayize_rt::ayize_rt_release as *const () as usize),
        ("ayize_rt_print_str", ayize_rt::ayize_rt_print_str as *const () as usize),
        ("ayize_rt_print_int", ayize_rt::ayize_rt_print_int as *const () as usize),
        ("ayize_rt_print_float", ayize_rt::ayize_rt_print_float as *const () as usize),
        ("ayize_rt_print_bool", ayize_rt::ayize_rt_print_bool as *const () as usize),
        ("ayize_rt_live_count", ayize_rt::ayize_rt_live_count as *const () as usize),
        ("ayize_rt_list_new", ayize_rt::ayize_rt_list_new as *const () as usize),
        ("ayize_rt_list_len", ayize_rt::ayize_rt_list_len as *const () as usize),
        ("ayize_rt_list_set_raw", ayize_rt::ayize_rt_list_set_raw as *const () as usize),
        ("ayize_rt_list_get_raw", ayize_rt::ayize_rt_list_get_raw as *const () as usize),
        ("ayize_rt_list_push_raw", ayize_rt::ayize_rt_list_push_raw as *const () as usize),
        // ── AyValue dinâmico (AEP-0019 Fase 4) ──
        ("ayize_rt_box_int", ayize_rt::ayize_rt_box_int as *const () as usize),
        ("ayize_rt_box_float", ayize_rt::ayize_rt_box_float as *const () as usize),
        ("ayize_rt_box_bool", ayize_rt::ayize_rt_box_bool as *const () as usize),
        ("ayize_rt_box_nil", ayize_rt::ayize_rt_box_nil as *const () as usize),
        ("ayize_rt_box_str", ayize_rt::ayize_rt_box_str as *const () as usize),
        ("ayize_rt_box_list", ayize_rt::ayize_rt_box_list as *const () as usize),
        ("ayize_rt_val_tag", ayize_rt::ayize_rt_val_tag as *const () as usize),
        ("ayize_rt_unbox_int", ayize_rt::ayize_rt_unbox_int as *const () as usize),
        ("ayize_rt_unbox_float", ayize_rt::ayize_rt_unbox_float as *const () as usize),
        ("ayize_rt_unbox_bool", ayize_rt::ayize_rt_unbox_bool as *const () as usize),
        ("ayize_rt_unbox_str", ayize_rt::ayize_rt_unbox_str as *const () as usize),
        ("ayize_rt_unbox_list", ayize_rt::ayize_rt_unbox_list as *const () as usize),
        ("ayize_rt_val_retain", ayize_rt::ayize_rt_val_retain as *const () as usize),
        ("ayize_rt_val_release", ayize_rt::ayize_rt_val_release as *const () as usize),
        ("ayize_rt_dyn_add", ayize_rt::ayize_rt_dyn_add as *const () as usize),
        ("ayize_rt_dyn_sub", ayize_rt::ayize_rt_dyn_sub as *const () as usize),
        ("ayize_rt_dyn_mul", ayize_rt::ayize_rt_dyn_mul as *const () as usize),
        ("ayize_rt_dyn_div", ayize_rt::ayize_rt_dyn_div as *const () as usize),
        ("ayize_rt_dyn_mod", ayize_rt::ayize_rt_dyn_mod as *const () as usize),
        ("ayize_rt_dyn_pow", ayize_rt::ayize_rt_dyn_pow as *const () as usize),
        ("ayize_rt_dyn_and", ayize_rt::ayize_rt_dyn_and as *const () as usize),
        ("ayize_rt_dyn_or", ayize_rt::ayize_rt_dyn_or as *const () as usize),
        ("ayize_rt_dyn_eq", ayize_rt::ayize_rt_dyn_eq as *const () as usize),
        ("ayize_rt_dyn_ne", ayize_rt::ayize_rt_dyn_ne as *const () as usize),
        ("ayize_rt_dyn_lt", ayize_rt::ayize_rt_dyn_lt as *const () as usize),
        ("ayize_rt_dyn_le", ayize_rt::ayize_rt_dyn_le as *const () as usize),
        ("ayize_rt_dyn_gt", ayize_rt::ayize_rt_dyn_gt as *const () as usize),
        ("ayize_rt_dyn_ge", ayize_rt::ayize_rt_dyn_ge as *const () as usize),
        ("ayize_rt_dyn_neg", ayize_rt::ayize_rt_dyn_neg as *const () as usize),
        ("ayize_rt_dyn_not", ayize_rt::ayize_rt_dyn_not as *const () as usize),
        ("ayize_rt_dyn_truthy", ayize_rt::ayize_rt_dyn_truthy as *const () as usize),
        ("ayize_rt_dyn_print", ayize_rt::ayize_rt_dyn_print as *const () as usize),
        ("ayize_rt_dyn_to_str", ayize_rt::ayize_rt_dyn_to_str as *const () as usize),
        ("ayize_rt_dyn_list_new", ayize_rt::ayize_rt_dyn_list_new as *const () as usize),
        ("ayize_rt_dyn_list_len", ayize_rt::ayize_rt_dyn_list_len as *const () as usize),
        ("ayize_rt_dyn_list_get", ayize_rt::ayize_rt_dyn_list_get as *const () as usize),
        ("ayize_rt_dyn_list_init", ayize_rt::ayize_rt_dyn_list_init as *const () as usize),
        ("ayize_rt_dyn_list_set", ayize_rt::ayize_rt_dyn_list_set as *const () as usize),
        ("ayize_rt_dyn_list_push", ayize_rt::ayize_rt_dyn_list_push as *const () as usize),
        ("ayize_rt_dyn_list_pop", ayize_rt::ayize_rt_dyn_list_pop as *const () as usize),
        ("ayize_rt_dyn_error", ayize_rt::ayize_rt_dyn_error as *const () as usize),
        ("ayize_rt_dyn_error_clear", ayize_rt::ayize_rt_dyn_error_clear as *const () as usize),
        ("ayize_rt_note_checked_flag", ayize_rt::ayize_rt_note_checked_flag as *const () as usize),
        ("ayize_rt_result_ok", ayize_rt::ayize_rt_result_ok as *const () as usize),
        ("ayize_rt_result_err", ayize_rt::ayize_rt_result_err as *const () as usize),
        ("ayize_rt_result_is_ok", ayize_rt::ayize_rt_result_is_ok as *const () as usize),
        ("ayize_rt_result_payload", ayize_rt::ayize_rt_result_payload as *const () as usize),
        ("ayize_rt_box_map", ayize_rt::ayize_rt_box_map as *const () as usize),
        ("ayize_rt_box_set", ayize_rt::ayize_rt_box_set as *const () as usize),
        ("ayize_rt_map_new", ayize_rt::ayize_rt_map_new as *const () as usize),
        ("ayize_rt_map_len", ayize_rt::ayize_rt_map_len as *const () as usize),
        ("ayize_rt_map_insert", ayize_rt::ayize_rt_map_insert as *const () as usize),
        ("ayize_rt_map_get", ayize_rt::ayize_rt_map_get as *const () as usize),
        ("ayize_rt_map_get_or_nil", ayize_rt::ayize_rt_map_get_or_nil as *const () as usize),
        ("ayize_rt_map_contains", ayize_rt::ayize_rt_map_contains as *const () as usize),
        ("ayize_rt_map_remove", ayize_rt::ayize_rt_map_remove as *const () as usize),
        ("ayize_rt_map_keys", ayize_rt::ayize_rt_map_keys as *const () as usize),
        ("ayize_rt_map_values", ayize_rt::ayize_rt_map_values as *const () as usize),
        ("ayize_rt_map_key_at", ayize_rt::ayize_rt_map_key_at as *const () as usize),
        ("ayize_rt_set_new", ayize_rt::ayize_rt_set_new as *const () as usize),
        ("ayize_rt_set_len", ayize_rt::ayize_rt_set_len as *const () as usize),
        ("ayize_rt_set_add", ayize_rt::ayize_rt_set_add as *const () as usize),
        ("ayize_rt_set_contains", ayize_rt::ayize_rt_set_contains as *const () as usize),
        ("ayize_rt_set_remove", ayize_rt::ayize_rt_set_remove as *const () as usize),
        ("ayize_rt_set_union", ayize_rt::ayize_rt_set_union as *const () as usize),
        ("ayize_rt_set_inter", ayize_rt::ayize_rt_set_inter as *const () as usize),
        ("ayize_rt_set_diff", ayize_rt::ayize_rt_set_diff as *const () as usize),
        ("ayize_rt_set_to_list", ayize_rt::ayize_rt_set_to_list as *const () as usize),
        ("ayize_rt_set_elem_at", ayize_rt::ayize_rt_set_elem_at as *const () as usize),
        ("ayize_rt_enum_new", ayize_rt::ayize_rt_enum_new as *const () as usize),
        ("ayize_rt_enum_set_field", ayize_rt::ayize_rt_enum_set_field as *const () as usize),
        ("ayize_rt_enum_variant", ayize_rt::ayize_rt_enum_variant as *const () as usize),
        ("ayize_rt_enum_field", ayize_rt::ayize_rt_enum_field as *const () as usize),
        ("ayize_rt_tuple_get", ayize_rt::ayize_rt_tuple_get as *const () as usize),
        ("ayize_rt_enum_register", ayize_rt::ayize_rt_enum_register as *const () as usize),
        ("ayize_rt_match_fail", ayize_rt::ayize_rt_match_fail as *const () as usize),
        ("ayize_rt_closure_new", ayize_rt::ayize_rt_closure_new as *const () as usize),
        ("ayize_rt_closure_set_capture", ayize_rt::ayize_rt_closure_set_capture as *const () as usize),
        ("ayize_rt_closure_set_arity", ayize_rt::ayize_rt_closure_set_arity as *const () as usize),
        ("ayize_rt_closure_target", ayize_rt::ayize_rt_closure_target as *const () as usize),
        ("ayize_rt_check_owed", ayize_rt::ayize_rt_check_owed as *const () as usize),
        ("ayize_rt_closure_set_body", ayize_rt::ayize_rt_closure_set_body as *const () as usize),
        ("ayize_rt_closure_body", ayize_rt::ayize_rt_closure_body as *const () as usize),
        ("ayize_rt_closure_call", ayize_rt::ayize_rt_closure_call as *const () as usize),
        ("ayize_rt_closure_capture", ayize_rt::ayize_rt_closure_capture as *const () as usize),
        ("ayize_rt_struct_new", ayize_rt::ayize_rt_struct_new as *const () as usize),
        ("ayize_rt_struct_set_field", ayize_rt::ayize_rt_struct_set_field as *const () as usize),
        ("ayize_rt_struct_set_at", ayize_rt::ayize_rt_struct_set_at as *const () as usize),
        ("ayize_rt_struct_field", ayize_rt::ayize_rt_struct_field as *const () as usize),
        ("ayize_rt_struct_register", ayize_rt::ayize_rt_struct_register as *const () as usize),
        ("ayize_rt_dyn_field", ayize_rt::ayize_rt_dyn_field as *const () as usize),
        ("ayize_rt_dyn_set_field", ayize_rt::ayize_rt_dyn_set_field as *const () as usize),
        // ── Ponte da stdlib (AEP-0022): `ayize_rt_call`/`ayize_rt_method` vivem no crate
        // `ayize-rt-std` (que puxa interp+stdlib); `ayize_rt_scalar_list_to_dyn` no `ayize-rt`. ──
        ("ayize_rt_call", ayize_rt_std::ayize_rt_call as *const () as usize),
        ("ayize_rt_method", ayize_rt_std::ayize_rt_method as *const () as usize),
        ("ayize_rt_std_init", ayize_rt_std::ayize_rt_std_init as *const () as usize),
        ("ayize_rt_box_object", ayize_rt::ayize_rt_box_object as *const () as usize),
        ("ayize_rt_bytes_from", ayize_rt_std::ayize_rt_bytes_from as *const () as usize),
        ("ayize_rt_unbox_bytes", ayize_rt_std::ayize_rt_unbox_bytes as *const () as usize),
        ("ayize_rt_bytes_len", ayize_rt_std::ayize_rt_bytes_len as *const () as usize),
        ("ayize_rt_bytes_get", ayize_rt_std::ayize_rt_bytes_get as *const () as usize),
        ("ayize_rt_bytes_slice", ayize_rt_std::ayize_rt_bytes_slice as *const () as usize),
        ("ayize_rt_scalar_list_to_dyn", ayize_rt::ayize_rt_scalar_list_to_dyn as *const () as usize),
    ];
    for (name, addr) in table {
        if let Some(fv) = module.get_function(name) {
            engine.add_global_mapping(&fv, *addr);
        }
    }
    Some(())
}

/// Declara os protótipos das funções do runtime nativo (`ayize_rt_*`) no módulo, com as
/// assinaturas que batem com o `extern "C"` do crate `ayize-rt`. Idempotente-ish: só
/// adiciona as que ainda não existem. As strings (`AyStr*`) e objectos refcontados são
/// ponteiros opacos (`ptr`) nesta ABI.
fn declare_runtime<'ctx>(ctx: &'ctx Context, module: &Module<'ctx>) {
    let ptr = ctx.ptr_type(AddressSpace::default());
    let i64t = ctx.i64_type();
    let i8t = ctx.i8_type();
    let f64t = ctx.f64_type();
    let void = ctx.void_type();
    let decl = |name: &str, fty: inkwell::types::FunctionType<'ctx>| {
        if module.get_function(name).is_none() {
            module.add_function(name, fty, None);
        }
    };
    // ayize_rt_str_from(bytes: ptr, len: i64) -> ptr
    decl("ayize_rt_str_from", ptr.fn_type(&[ptr.into(), i64t.into()], false));
    // ayize_rt_str_concat(a: ptr, b: ptr) -> ptr
    decl("ayize_rt_str_concat", ptr.fn_type(&[ptr.into(), ptr.into()], false));
    // ayize_rt_str_eq(a: ptr, b: ptr) -> i8
    decl("ayize_rt_str_eq", i8t.fn_type(&[ptr.into(), ptr.into()], false));
    // ayize_rt_str_len(s: ptr) -> i64
    decl("ayize_rt_str_len", i64t.fn_type(&[ptr.into()], false));
    // ayize_rt_retain(obj: ptr); ayize_rt_release(obj: ptr)
    decl("ayize_rt_retain", void.fn_type(&[ptr.into()], false));
    decl("ayize_rt_release", void.fn_type(&[ptr.into()], false));
    // ayize_rt_int_to_str(i64) -> ptr; _float(f64) -> ptr; _bool(i8) -> ptr  (interpolação)
    decl("ayize_rt_int_to_str", ptr.fn_type(&[i64t.into()], false));
    decl("ayize_rt_float_to_str", ptr.fn_type(&[f64t.into()], false));
    decl("ayize_rt_bool_to_str", ptr.fn_type(&[i8t.into()], false));
    // ayize_rt_print_str(ptr); _int(i64); _float(f64); _bool(i8)
    decl("ayize_rt_print_str", void.fn_type(&[ptr.into()], false));
    decl("ayize_rt_print_int", void.fn_type(&[i64t.into()], false));
    decl("ayize_rt_print_float", void.fn_type(&[f64t.into()], false));
    decl("ayize_rt_print_bool", void.fn_type(&[i8t.into()], false));
    // ayize_rt_live_count() -> i64  (instrumentação de leak para os testes)
    decl("ayize_rt_live_count", i64t.fn_type(&[], false));
    // ── Listas escalares (AEP-0019 Fase 4) ──
    // ayize_rt_list_new(len: i64, elem_is_float: i8) -> ptr
    decl("ayize_rt_list_new", ptr.fn_type(&[i64t.into(), i8t.into()], false));
    // ayize_rt_list_len(l: ptr) -> i64
    decl("ayize_rt_list_len", i64t.fn_type(&[ptr.into()], false));
    // ayize_rt_list_set_raw(l: ptr, i: i64, bits: i64)
    decl("ayize_rt_list_set_raw", void.fn_type(&[ptr.into(), i64t.into(), i64t.into()], false));
    // ayize_rt_list_get_raw(l: ptr, i: i64) -> i64
    decl("ayize_rt_list_get_raw", i64t.fn_type(&[ptr.into(), i64t.into()], false));
    // ayize_rt_list_push_raw(l: ptr, bits: i64)
    decl("ayize_rt_list_push_raw", void.fn_type(&[ptr.into(), i64t.into()], false));
    // ayize_rt_abort_error(code: i64) -> ! (noreturn) — usado SÓ pelo AOT no caminho de erro.
    // `code` é o código E05xx dinâmico capturado (ou 0 = aritmética/índice verificado).
    decl("ayize_rt_abort_error", void.fn_type(&[i64t.into()], false));
    // ayize_rt_init() — fronteira de pânico do AOT (LE-006): instala o hook E0500. Só o AOT.
    decl("ayize_rt_init", void.fn_type(&[], false));
    // ayize_rt_stack_overflow() -> ! — guarda de recursão do AOT (LE-006, B3): E0522 + exit 1.
    decl("ayize_rt_stack_overflow", void.fn_type(&[], false));

    // ── Valores DINÂMICOS *tagged* `AyValue` (AEP-0019 Fase 4) ──
    // O `AyValue` é o agregado `{ i64, i64 }` passado/devolvido por valor.
    let ayv = ayval_ty(ctx);
    let ayvt: inkwell::types::BasicTypeEnum = ayv.into();
    // boxing: box_int(i64)->AyValue, _float(f64), _bool(i8), _nil(), _str(ptr), _list(ptr)
    decl("ayize_rt_box_int", ayv.fn_type(&[i64t.into()], false));
    decl("ayize_rt_box_float", ayv.fn_type(&[f64t.into()], false));
    decl("ayize_rt_box_bool", ayv.fn_type(&[i8t.into()], false));
    decl("ayize_rt_box_nil", ayv.fn_type(&[], false));
    decl("ayize_rt_box_str", ayv.fn_type(&[ptr.into()], false));
    decl("ayize_rt_box_list", ayv.fn_type(&[ptr.into()], false));
    // unbox/typecheck: tag(AyValue)->i64; unbox_int(AyValue)->i64; _float->f64; _bool->i8;
    //                  _str->ptr; _list->ptr
    decl("ayize_rt_val_tag", i64t.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_unbox_int", i64t.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_unbox_float", f64t.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_unbox_bool", i8t.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_unbox_str", ptr.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_unbox_list", ptr.fn_type(&[ayvt.into()], false));
    // refcount: val_retain(AyValue); val_release(AyValue)
    decl("ayize_rt_val_retain", void.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_val_release", void.fn_type(&[ayvt.into()], false));
    // dyn arith: dyn_add/sub/mul/div/mod/pow(AyValue, AyValue) -> AyValue
    for name in [
        "ayize_rt_dyn_add", "ayize_rt_dyn_sub", "ayize_rt_dyn_mul", "ayize_rt_dyn_div",
        "ayize_rt_dyn_mod", "ayize_rt_dyn_pow", "ayize_rt_dyn_and", "ayize_rt_dyn_or",
    ] {
        decl(name, ayv.fn_type(&[ayvt.into(), ayvt.into()], false));
    }
    // dyn cmp: dyn_eq/ne/lt/le/gt/ge(AyValue, AyValue) -> i8
    for name in [
        "ayize_rt_dyn_eq", "ayize_rt_dyn_ne", "ayize_rt_dyn_lt", "ayize_rt_dyn_le",
        "ayize_rt_dyn_gt", "ayize_rt_dyn_ge",
    ] {
        decl(name, i8t.fn_type(&[ayvt.into(), ayvt.into()], false));
    }
    // dyn unary: dyn_neg(AyValue)->AyValue; dyn_not(AyValue)->AyValue
    decl("ayize_rt_dyn_neg", ayv.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_dyn_not", ayv.fn_type(&[ayvt.into()], false));
    // dyn_truthy(AyValue)->i8; dyn_print(AyValue); dyn_to_str(AyValue)->ptr
    decl("ayize_rt_dyn_truthy", i8t.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_dyn_print", void.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_dyn_to_str", ptr.fn_type(&[ayvt.into()], false));
    // listas dinâmicas: new(i64)->ptr; len(ptr)->i64; get(ptr,i64)->AyValue;
    //                   init(ptr,i64,AyValue); set(ptr,i64,AyValue); push(ptr,AyValue)
    decl("ayize_rt_dyn_list_new", ptr.fn_type(&[i64t.into()], false));
    decl("ayize_rt_dyn_list_len", i64t.fn_type(&[ptr.into()], false));
    decl("ayize_rt_dyn_list_get", ayv.fn_type(&[ptr.into(), i64t.into()], false));
    decl("ayize_rt_dyn_list_init", void.fn_type(&[ptr.into(), i64t.into(), ayvt.into()], false));
    decl("ayize_rt_dyn_list_set", void.fn_type(&[ptr.into(), i64t.into(), ayvt.into()], false));
    decl("ayize_rt_dyn_list_push", void.fn_type(&[ptr.into(), ayvt.into()], false));
    // ayize_rt_dyn_list_pop(l: ptr) -> AyValue (Dynamic: elemento removido ou Nil)
    decl("ayize_rt_dyn_list_pop", ayvt.fn_type(&[ptr.into()], false));
    // flag de erro dinâmico: dyn_error()->i64; dyn_error_clear()
    decl("ayize_rt_dyn_error", i64t.fn_type(&[], false));
    // ayize_rt_note_checked_flag(flag: i32) — copia o flag `ayize_overflow` para o runtime antes de
    // cada chamada à ponte da stdlib (que recusa efeitos depois de um erro; auditoria C2).
    decl("ayize_rt_note_checked_flag", void.fn_type(&[ctx.i32_type().into()], false));
    decl("ayize_rt_dyn_error_clear", void.fn_type(&[], false));
    // ── Result (Ok/Err) + `?` (AEP-0019 Fase 4) ──
    // result_ok/_err(AyValue)->AyValue; result_is_ok(AyValue)->i8; result_payload(AyValue)->AyValue
    decl("ayize_rt_result_ok", ayv.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_result_err", ayv.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_result_is_ok", i8t.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_result_payload", ayv.fn_type(&[ayvt.into()], false));
    // ── Mapas e conjuntos (AEP-0019 Fase 4) ──
    // box_map/box_set(ptr)->AyValue
    decl("ayize_rt_box_map", ayv.fn_type(&[ptr.into()], false));
    decl("ayize_rt_box_set", ayv.fn_type(&[ptr.into()], false));
    // map: new()->ptr; len(ptr)->i64; insert(ptr, ptr_key, AyValue); get/get_or_nil(ptr, ptr)->AyValue;
    //      contains(ptr, ptr)->i8; remove(ptr, ptr)->AyValue; keys/values(ptr)->ptr; key_at(ptr,i64)->AyValue
    decl("ayize_rt_map_new", ptr.fn_type(&[], false));
    decl("ayize_rt_map_len", i64t.fn_type(&[ptr.into()], false));
    decl("ayize_rt_map_insert", void.fn_type(&[ptr.into(), ptr.into(), ayvt.into()], false));
    decl("ayize_rt_map_get", ayv.fn_type(&[ptr.into(), ptr.into()], false));
    decl("ayize_rt_map_get_or_nil", ayv.fn_type(&[ptr.into(), ptr.into()], false));
    decl("ayize_rt_map_contains", i8t.fn_type(&[ptr.into(), ptr.into()], false));
    decl("ayize_rt_map_remove", ayv.fn_type(&[ptr.into(), ptr.into()], false));
    decl("ayize_rt_map_keys", ptr.fn_type(&[ptr.into()], false));
    decl("ayize_rt_map_values", ptr.fn_type(&[ptr.into()], false));
    decl("ayize_rt_map_key_at", ayv.fn_type(&[ptr.into(), i64t.into()], false));
    // set: new()->ptr; len(ptr)->i64; add/contains/remove(ptr, AyValue)->i8;
    //      union/inter/diff(ptr, ptr)->ptr; to_list(ptr)->ptr; elem_at(ptr,i64)->AyValue
    decl("ayize_rt_set_new", ptr.fn_type(&[], false));
    decl("ayize_rt_set_len", i64t.fn_type(&[ptr.into()], false));
    decl("ayize_rt_set_add", i8t.fn_type(&[ptr.into(), ayvt.into()], false));
    decl("ayize_rt_set_contains", i8t.fn_type(&[ptr.into(), ayvt.into()], false));
    decl("ayize_rt_set_remove", i8t.fn_type(&[ptr.into(), ayvt.into()], false));
    decl("ayize_rt_set_union", ptr.fn_type(&[ptr.into(), ptr.into()], false));
    decl("ayize_rt_set_inter", ptr.fn_type(&[ptr.into(), ptr.into()], false));
    decl("ayize_rt_set_diff", ptr.fn_type(&[ptr.into(), ptr.into()], false));
    decl("ayize_rt_set_to_list", ptr.fn_type(&[ptr.into()], false));
    decl("ayize_rt_set_elem_at", ayv.fn_type(&[ptr.into(), i64t.into()], false));
    // ── Enums (tipos-soma) + match (AEP-0019 Fase 4) ──
    // enum_new(type_id, variant_id, nfields)->AyValue; enum_set_field(AyValue, AyValue);
    // enum_variant(AyValue)->i64; enum_field(AyValue, i64)->AyValue;
    // enum_register(type_id, variant_id, name_ptr, len); match_fail()
    decl("ayize_rt_enum_new", ayv.fn_type(&[i64t.into(), i64t.into(), i64t.into()], false));
    decl("ayize_rt_enum_set_field", void.fn_type(&[ayvt.into(), ayvt.into()], false));
    decl("ayize_rt_enum_variant", i64t.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_enum_field", ayv.fn_type(&[ayvt.into(), i64t.into()], false));
    decl("ayize_rt_tuple_get", ayv.fn_type(&[ayvt.into(), i64t.into()], false));
    decl(
        "ayize_rt_enum_register",
        void.fn_type(&[i64t.into(), i64t.into(), ptr.into(), i64t.into()], false),
    );
    decl("ayize_rt_match_fail", void.fn_type(&[], false));
    // ── Closures (AEP-0019 Fase 4) ──
    // closure_new(fn_ptr, n_captures)->AyValue; closure_set_capture(AyValue, AyValue);
    // closure_target(AyValue, nargs)->ptr (fn_ptr ou NULL); closure_capture(AyValue, i64)->AyValue.
    decl("ayize_rt_closure_new", ayv.fn_type(&[ptr.into(), i64t.into()], false));
    decl("ayize_rt_closure_set_capture", void.fn_type(&[ayvt.into(), ayvt.into()], false));
    decl("ayize_rt_closure_set_arity", void.fn_type(&[ayvt.into(), i64t.into()], false));
    decl("ayize_rt_closure_target", ptr.fn_type(&[ayvt.into(), i64t.into()], false));
    decl("ayize_rt_check_owed", void.fn_type(&[ayvt.into(), i64t.into()], false));
    decl("ayize_rt_closure_set_body", void.fn_type(&[ayvt.into(), ptr.into()], false));
    decl("ayize_rt_closure_body", ptr.fn_type(&[ayvt.into(), i64t.into()], false));
    decl("ayize_rt_closure_call", ayv.fn_type(&[ayvt.into(), ptr.into(), i64t.into()], false));
    decl("ayize_rt_closure_capture", ayv.fn_type(&[ayvt.into(), i64t.into()], false));
    // ── Structs com campos de heap/dinâmicos (AEP-0019 Fase 4) ──
    // struct_new(type_id, nfields)->AyValue; struct_set_field(AyValue, AyValue) [construção];
    // struct_set_at(AyValue, i64, AyValue) [mutação in-place]; struct_field(AyValue, i64)->AyValue;
    // struct_register(type_id, type_name_ptr, type_len, nfields, FieldName*).
    decl("ayize_rt_struct_new", ayv.fn_type(&[i64t.into(), i64t.into()], false));
    decl("ayize_rt_struct_set_field", void.fn_type(&[ayvt.into(), ayvt.into()], false));
    decl("ayize_rt_struct_set_at", void.fn_type(&[ayvt.into(), i64t.into(), ayvt.into()], false));
    decl("ayize_rt_struct_field", ayv.fn_type(&[ayvt.into(), i64t.into()], false));
    decl(
        "ayize_rt_struct_register",
        void.fn_type(&[i64t.into(), ptr.into(), i64t.into(), i64t.into(), ptr.into()], false),
    );
    // dyn_field(AyValue, name_ptr, len)->AyValue [acesso por NOME num valor dinâmico];
    // dyn_set_field(AyValue, name_ptr, len, AyValue) [mutação por NOME num valor dinâmico].
    decl("ayize_rt_dyn_field", ayv.fn_type(&[ayvt.into(), ptr.into(), i64t.into()], false));
    decl(
        "ayize_rt_dyn_set_field",
        void.fn_type(&[ayvt.into(), ptr.into(), i64t.into(), ayvt.into()], false),
    );

    // ── Ponte da stdlib (AEP-0022 Fase 1) ──
    // ayize_rt_call(module_ptr, mlen, func_ptr, flen, args_ptr, nargs) -> AyValue;
    // ayize_rt_method(recv: AyValue, name_ptr, nlen, args_ptr, nargs) -> AyValue;
    // ayize_rt_scalar_list_to_dyn(list_ptr, elem_is_float: i8) -> ptr (lista dinâmica).
    decl(
        "ayize_rt_call",
        ayv.fn_type(
            &[ptr.into(), i64t.into(), ptr.into(), i64t.into(), ptr.into(), i64t.into()],
            false,
        ),
    );
    decl(
        "ayize_rt_method",
        ayv.fn_type(&[ayvt.into(), ptr.into(), i64t.into(), ptr.into(), i64t.into()], false),
    );
    decl("ayize_rt_scalar_list_to_dyn", ptr.fn_type(&[ptr.into(), i8t.into()], false));
    // ── Ponte da stdlib (AEP-0022 Fase 2) ──
    // ayize_rt_std_init() — regista os callbacks da ponte (Display de Objects) no arranque.
    decl("ayize_rt_std_init", void.fn_type(&[], false));
    decl("ayize_rt_std_ffi_allow", void.fn_type(&[ptr.into(), i64t.into()], false));
    decl("ayize_rt_main_result", ctx.i32_type().fn_type(&[ayvt.into()], false));
    // ── `bytes` (AEP-0041 F4): um `bytes` é o ponteiro da sua `AyObject` ──
    decl("ayize_rt_box_object", ayv.fn_type(&[ptr.into()], false));
    decl("ayize_rt_bytes_from", ptr.fn_type(&[ptr.into(), i64t.into()], false));
    decl("ayize_rt_unbox_bytes", ptr.fn_type(&[ayvt.into()], false));
    decl("ayize_rt_bytes_len", i64t.fn_type(&[ptr.into()], false));
    decl("ayize_rt_bytes_get", i64t.fn_type(&[ptr.into(), i64t.into()], false));
    decl("ayize_rt_bytes_slice", ptr.fn_type(&[ptr.into(), i64t.into(), i64t.into(), i8t.into()], false));
}

/// `true` se a instrução PRODUZ um temporário refcontado DONO (refcount +1) que precisa de
/// um `release` a casar no fim do bloco (ou onde morre, se for usado noutro: ver `liveness`).
/// São as que ALOCAM um objecto novo (StrConst, StrConcat, ToStr, ListNew) ou recebem a posse de um (Call cujo `ret_ty` é refcontado — o
/// callee fez `retain` no seu `Ret`). `Load` de um local NÃO é dono (é um *borrow*: alias do
/// ponteiro do slot, sem refcount próprio), por isso não conta — libertá-lo seria
/// double-free. `ListGet`/`ListLen` produzem ESCALARES (sem refcount).
fn inst_owns_ref(mir: &MirProgram, inst: &Inst) -> bool {
    match inst {
        Inst::StrConst(_)
        | Inst::BytesConst(_)
        | Inst::BytesSlice { .. }
        | Inst::StrConcat { .. }
        | Inst::ToStr { .. }
        | Inst::ListNew { .. }
        // valores dinâmicos NOVOS com +1: `Box` (retém o payload), `DynToStr`/`DynListNew`
        // (alocam), `DynBinary` (ex.: concat de strings devolve um AyValue Str com +1; para
        // resultados escalares o `val_release` é no-op). `Unbox` é um *borrow* (não retém) — NÃO é
        // dono. `DynUnary` produz só escalares (val_release no-op),
        // mas marcamo-lo também por uniformidade (no-op seguro).
        | Inst::Box { .. }
        | Inst::DynToStr { .. }
        | Inst::DynListNew { .. }
        | Inst::DynBinary { .. }
        | Inst::DynUnary { .. }
        // `DynListPop` tira o elemento da lista e entrega a +1 que ela detinha; `DynListGet` retém o
        // elemento, que fica na lista (+1, ver gen_inst).
        | Inst::DynListPop { .. }
        | Inst::DynListGet { .. }
        // Result (AEP-0019 Fase 4): `ResultOk`/`ResultErr` alocam uma célula Result (+1);
        // `ResultPayload` RETÉM o interior (+1, ver gen_inst). Todos são `Dynamic` → o release
        // de fim de bloco usa `val_release` (que liberta a célula/o payload de heap). `ResultIsOk`
        // produz um Bool (não é dono).
        | Inst::ResultOk { .. }
        | Inst::ResultErr { .. }
        | Inst::ResultPayload { .. }
        // Enums (AEP-0019 Fase 4): `EnumNew` aloca a célula (+1); `EnumField` devolve um campo que
        // o runtime JÁ reteve (+1) → ambos `Dynamic`, libertados por `val_release` no fim do bloco.
        // `EnumVariant` produz um I64 (não é dono).
        | Inst::EnumNew { .. }
        | Inst::EnumField { .. }
        // `DynField` devolve um campo que o runtime JÁ reteve (+1) → `Dynamic`, dono; libertado por
        // `val_release` no fim do bloco (como `StructGet` de campo de heap / `EnumField`).
        | Inst::DynField { .. }
        // `DynTupleGet` devolve um elemento que `ayize_rt_tuple_get` JÁ reteve (+1) → `Dynamic`,
        // dono; libertado por `val_release` no fim do bloco (como `EnumField`).
        | Inst::DynTupleGet { .. }
        // `StructBoxDyn` aloca uma célula `AyStruct` nova (+1) → `Dynamic`, dono; libertada por
        // `val_release` no fim do bloco.
        | Inst::StructBoxDyn { .. }
        // Mapas/conjuntos (AEP-0019 Fase 4): `MapNew`/`SetNew`/`SetBinOp` alocam um objecto novo
        // boxado num `AyValue` (+1); `MapGet`/`MapGetOrNil`/`MapRemove`/`MapKeyAt`/`SetElemAt`
        // devolvem um `AyValue` cujo payload de heap o runtime JÁ reteve (+1) → todos `Dynamic`,
        // libertados por `val_release` no fim do bloco. `MapKeysValues`/`SetToList` devolvem uma
        // `List(Dynamic)` nova (+1). Os predicados (`MapLen`/`MapContains`/`Set{Len,Add,…}`)
        // produzem escalares/Bool (não-donos).
        | Inst::MapNew { .. }
        | Inst::MapGet { .. }
        | Inst::MapGetOrNil { .. }
        | Inst::MapRemove { .. }
        | Inst::MapKeyAt { .. }
        | Inst::MapKeysValues { .. }
        | Inst::SetNew { .. }
        | Inst::SetBinOp { .. }
        | Inst::SetToList { .. }
        | Inst::SetElemAt { .. }
        // Closures (AEP-0019 Fase 4): `ClosureNew` aloca a célula (+1); `ClosureCall` devolve um
        // `AyValue` que a função içada JÁ reteve no seu `Ret` (+1). Ambos `Dynamic` → libertados
        // por `val_release` no fim do bloco. `Capture` é um *borrow* (não retém) — NÃO é dono.
        | Inst::ClosureNew { .. }
        | Inst::ClosureCall { .. }
        // Stdlib (AEP-0022): `StdCall`/`StdMethod` devolvem um AyValue que a ponte marshalou com
        // +1 (dono); `ScalarListToDyn` aloca uma lista dinâmica boxada (+1). Todos `Dynamic` →
        // libertados por `val_release` no fim do bloco.
        | Inst::StdCall { .. }
        | Inst::StdMethod { .. }
        | Inst::ScalarListToDyn { .. } => true,
        // `StructMake` de um struct de HEAP aloca uma célula `AyStruct` nova (+1, dono); a do
        // caminho rápido só faz uma `alloca` (não-dono). `StructGet` de um campo de heap devolve
        // um `AyValue` que o runtime JÁ reteve (+1) → dono (libertado por release de fim de bloco).
        Inst::StructMake { struct_idx, .. } => mir.structs[*struct_idx as usize].is_heap(),
        Inst::StructGet { field_ty, .. } => is_ref_ty(mir, field_ty),
        Inst::Call { ret_ty, .. } => is_ref_ty(mir, ret_ty),
        _ => false,
    }
}

/// O tipo LLVM de um tipo MIR ESCALAR (i64/f64/bool). `None` se não for escalar.
fn scalar_llvm_ty<'ctx>(ctx: &'ctx Context, t: &Ty) -> Option<BasicTypeEnum<'ctx>> {
    match t {
        Ty::I64 => Some(ctx.i64_type().into()),
        Ty::F64 => Some(ctx.f64_type().into()),
        Ty::Bool => Some(ctx.bool_type().into()),
        _ => None,
    }
}

/// O tipo LLVM do `AyValue` dinâmico: um agregado `{ i64 tag, i64 payload }` (dois eightbytes),
/// passado por valor (a ABI System V coloca-o em dois registos i64) — tem de bater com o
/// `#[repr(C)] struct AyValue { tag: i64, payload: i64 }` do `ayize-rt`.
fn ayval_ty(ctx: &Context) -> StructType<'_> {
    let i64t = ctx.i64_type();
    ctx.struct_type(&[i64t.into(), i64t.into()], false)
}

/// O tipo LLVM de QUALQUER tipo MIR do subset: escalares directos; struct/tuplo/string/lista
/// por ponteiro; `Dynamic` como o agregado `AyValue` por valor. `None` para tipos
/// não-compiláveis (incl. `Unit`, que não tem representação de VALOR — só de retorno).
fn llvm_ty<'ctx>(
    ctx: &'ctx Context,
    _struct_tys: &[StructType<'ctx>],
    t: &Ty,
) -> Option<BasicTypeEnum<'ctx>> {
    match t {
        Ty::I64 | Ty::F64 | Ty::Bool => scalar_llvm_ty(ctx, t),
        // A `AyStr`/`AyList` é opaca para o codegen — só um ponteiro que se passa aos
        // `ayize_rt_*`. Structs/tuplos também circulam por ponteiro.
        Ty::Str | Ty::Bytes | Ty::List(_) | Ty::Struct(_) | Ty::Tuple(_) => {
            Some(ctx.ptr_type(AddressSpace::default()).into())
        }
        // valor dinâmico → o agregado `AyValue` (passado/guardado por valor).
        Ty::Dynamic => Some(ayval_ty(ctx).into()),
        _ => None,
    }
}

/// `true` se `ty` carrega uma referência refcontada que tem de ser retida/libertada pela
/// disciplina de refcount (slot detém +1; temporário-dono libertado no fim do bloco; arg/
/// retorno transferem posse). São: `Str`/`List` (`AyStr`/`AyList`), `Dynamic` (um `AyValue`
/// pode carregar um payload de heap — `val_retain`/`val_release` tratam-no, no-op para
/// escalares) e os structs de HEAP (`AyStruct` refcontado — circulam por ponteiro, como uma
/// `AyStr`/`AyList`). Os structs do CAMINHO RÁPIDO (campos escalares) e os tuplos NÃO são
/// refcontados (vivem numa `alloca` por valor).
fn is_ref_ty(mir: &MirProgram, ty: &Ty) -> bool {
    match ty {
        Ty::Str | Ty::Bytes | Ty::List(_) | Ty::Dynamic => true,
        Ty::Struct(idx) => mir.structs[*idx as usize].is_heap(),
        _ => false,
    }
}

/// O tipo de ARMAZENAMENTO de um local (a `alloca`): escalares directos; struct/tuplo
/// guardam-se como o ponteiro que os referencia.
fn local_storage_ty<'ctx>(
    ctx: &'ctx Context,
    struct_tys: &[StructType<'ctx>],
    t: &Ty,
) -> Option<BasicTypeEnum<'ctx>> {
    llvm_ty(ctx, struct_tys, t)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AEP-0034, Fase 0: por omissão, a CPU do código gerado é a da tabela, seja qual for a máquina.
    #[test]
    fn a_cpu_do_aot_e_a_base_do_alvo_e_nao_a_da_maquina() {
        let check = |build: NativeBuild, base: &ayize_target::Target| {
            let tm = build.target_machine().unwrap();
            assert_eq!(tm.get_cpu().to_str().unwrap(), base.cpu);
            assert_eq!(tm.get_feature_string().to_str().unwrap(), base.cpu_features);
            assert_eq!(tm.get_triple().as_str().to_str().unwrap(), base.llvm_triple());
        };
        check(NativeBuild::Host(Cpu::Base), ayize_target::find(ayize_target::host_triple()).expect("a known host"));
        // O WebAssembly só tem o interpretador: não há código nativo para ele.
        for t in ayize_target::build_targets().filter(|t| !t.is_wasm()) {
            check(NativeBuild::Target(t, &|_, _| unreachable!()), t);
        }
        let tm = NativeBuild::Host(Cpu::Native).target_machine().unwrap();
        assert_eq!(tm.get_cpu().to_str().unwrap(), TargetMachine::get_host_cpu_name().to_str().unwrap());
    }

    fn int(src: &str) -> Option<i64> {
        match jit_main_locked(src) {
            Some(JitValue::Int(n)) => Some(n),
            _ => None,
        }
    }

    #[test]
    fn jit_fib_recursivo() {
        let src = "fn fib(n: int) -> int { if n < 2 { return n } return fib(n - 1) + fib(n - 2) } \
                   fn main() -> int { return fib(10) }";
        assert_eq!(int(src), Some(55));
    }

    #[test]
    fn jit_factorial_recursivo() {
        let src = "fn fac(n: int) -> int { if n < 2 { return 1 } return n * fac(n - 1) } \
                   fn main() -> int { return fac(6) }";
        assert_eq!(int(src), Some(720));
    }

    #[test]
    fn jit_str_method_len() {
        // AEP-0019 Fase 1: métodos de string no backend compilado (pela ponte StdMethod →
        // dispatch_builtin_method). `.len()` devolve int; o JIT == interpretador.
        let src = "fn main() -> int { let s = \"abcde\" return s.len() }";
        assert_eq!(int(src), Some(5));
    }

    #[test]
    fn jit_str_method_predicate_em_if() {
        // método de string que devolve bool (`ends_with`) usado em control-flow compilado.
        let src = "fn main() -> int { if (\"foo.az\").ends_with(\".az\") { return 1 } return 0 }";
        assert_eq!(int(src), Some(1));
    }

    #[test]
    fn jit_str_method_upper_concat_len() {
        // string-returning method (`upper`) encadeado num `+` e medido — exercita o resultado
        // Dynamic a fluir de volta para uma string nativa concatenável.
        let src = "fn main() -> int { let n = \"ana\" let g = \"oi \" + n.upper() return g.len() }";
        assert_eq!(int(src), Some(6)); // "oi ANA" = 6 chars
    }

    #[test]
    fn jit_str_method_em_loopvar_dinamica() {
        // método de string sobre a variável de laço (Dynamic) de um `for` sobre a lista dinâmica
        // devolvida por `split` — o padrão real de processamento de texto. JIT == interpretador.
        let src = "fn main() -> int { let mut n = 0 \
                   for w in (\"the quick fox\").split(\" \") { n = n + w.len() } return n }";
        assert_eq!(int(src), Some(11)); // 3 + 5 + 3
    }

    #[test]
    fn jit_hof_de_lista_encadeado() {
        // AEP-0019: HOFs de lista que devolvem lista (map/filter) são desboxados a `Ty::List(Dynamic)`
        // → encadeáveis (`map(..).len()`, `filter(..).len()`). JIT == interpretador.
        let src = "fn main() -> int { return [\"a\", \"bb\", \"ccc\"].map(fn(s) => s.upper()).len() }";
        assert_eq!(int(src), Some(3));
    }

    #[test]
    fn jit_for_sobre_map_de_split() {
        // `for x in <lista devolvida por um HOF>` — o resultado de map desboxa a List(Dynamic), por
        // isso o `for` itera-o nativamente; o método de string sobre a var de laço (Dynamic) também
        // compila. JIT == interpretador.
        let src = "fn main() -> int { let mut n = 0 \
                   for w in (\"a bb ccc\").split(\" \").map(fn(x) => x.upper()) { n = n + w.len() } return n }";
        assert_eq!(int(src), Some(6)); // 1 + 2 + 3
    }

    #[test]
    fn jit_if_else_e_let() {
        let src = "fn sinal(n: int) -> int { if n < 0 { return 0 - 1 } else { return 1 } } \
                   fn main() -> int { let x = sinal(0 - 5) let y = sinal(3) return x + y }";
        assert_eq!(int(src), Some(0));
    }

    #[test]
    fn jit_while_com_mutacao() {
        let src = "fn fac(n: int) -> int { let mut acc = 1  let mut i = 2 \
                   while i <= n { acc = acc * i  i = i + 1 } return acc } \
                   fn main() -> int { return fac(6) }";
        assert_eq!(int(src), Some(720));
    }

    #[test]
    fn jit_loop_com_break() {
        let src = "fn main() -> int { let mut s = 0  let mut i = 0 \
                   loop { if i >= 5 { break } s = s + i  i = i + 1 } return s }";
        assert_eq!(int(src), Some(10));
    }

    #[test]
    fn jit_while_com_continue() {
        let src = "fn main() -> int { let mut s = 0  let mut i = 0 \
                   while i < 6 { i = i + 1  if i == 3 { continue } s = s + i } return s }";
        assert_eq!(int(src), Some(18));
    }

    #[test]
    fn jit_float_anotado() {
        let src = "fn area(r: float) -> float { return 3.0 * r * r } \
                   fn main() -> float { return area(2.0) / 2.0 }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Float(6.0)));
    }

    #[test]
    fn jit_struct_campos() {
        let src = "type P { x: int  y: int } \
                   fn main() -> int { let mut p = P { x: 1, y: 2 }  p.x = p.x + 10  return p.x + p.y }";
        assert_eq!(int(src), Some(13)); // (1+10) + 2
    }

    #[test]
    fn jit_struct_metodo_com_self() {
        let src = "type Conta { saldo: int \
                     fn deposita(self, x: int) -> int { self.saldo = self.saldo + x  return self.saldo } } \
                   fn main() -> int { let c = Conta { saldo: 100 }  c.deposita(50)  return c.deposita(25) }";
        assert_eq!(int(src), Some(175));
    }

    #[test]
    fn jit_struct_passado_a_funcao() {
        let src = "type V { a: int  b: int } \
                   fn soma(v: V) -> int { return v.a + v.b } \
                   fn main() -> int { let v = V { a: 3, b: 4 }  return soma(v) }";
        assert_eq!(int(src), Some(7));
    }

    #[test]
    fn struct_numerico_usa_caminho_rapido_nao_heap() {
        // CONFIRMA que o caminho rápido (agregado escalar numa `alloca`) NÃO regrediu: um struct
        // com TODOS os campos escalares é `is_heap() == false` (não passa a célula `AyStruct`); um
        // struct com um campo de heap é `is_heap() == true`.
        let src = "type V { a: int  b: float  c: bool } type W { a: int  s: string } \
                   fn main() -> int { let v = V { a: 1, b: 2.0, c: true }  return v.a }";
        let toks = ayize_lexer::tokenize(src).unwrap();
        let prog = Parser::new(toks).with_src(src).parse_program().unwrap();
        let mir = crate::lower::lower_to_mir(&prog);
        assert!(!mir.structs[0].is_heap(), "all-scalar struct V must stay on the fast path");
        assert!(mir.structs[1].is_heap(), "struct W with a string field must be heap");
        assert_eq!(int(src), Some(1));
    }

    #[test]
    fn jit_struct_campo_heap_compila_nativamente() {
        // um struct com um campo string COMPILA nativamente (caminho de heap, `AyStruct`):
        // lê-se um campo escalar (age) e devolve-se.
        let src = "type User { name: string  age: int } \
                   fn main() -> int { let u = User { name: \"Ana\", age: 30 }  return u.age }";
        assert_eq!(int(src), Some(30));
    }

    #[test]
    fn jit_struct_heap_mutacao_e_aliasing() {
        // semântica de referência: `let v = u` partilha a célula; `v.age = 31` é visto por `u`.
        let src = "type User { name: string  age: int } \
                   fn main() -> int { let u = User { name: \"Ana\", age: 30 } \
                     let v = u  v.age = 31  return u.age }";
        assert_eq!(int(src), Some(31));
    }

    #[test]
    fn jit_struct_heap_print_e_metodo() {
        // `print(u)` (Display do struct) + um método (`bday`, dentro do `type`) sobre um struct
        // com campo string: muta `self.age` (campo escalar) e devolve-o.
        let src = "type User { name: string  age: int \
                     fn bday(self) -> int { self.age = self.age + 1  return self.age } } \
                   fn main() { let u = User { name: \"Ana\", age: 30 }  print(u)  print(u.bday()) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Unit));
    }

    #[test]
    fn jit_struct_heap_com_lista_e_igualdade() {
        // struct com campo lista + igualdade estrutural entre dois structs de heap.
        let src = "type Bag { items: [int]  n: int } \
                   fn main() -> int { let a = Bag { items: [1, 2], n: 2 } \
                     let b = Bag { items: [1, 2], n: 2 } \
                     let c = Bag { items: [1, 3], n: 2 } \
                     if a == b { if a == c { return 0 } return 1 } return 9 }";
        assert_eq!(int(src), Some(1));
    }

    #[test]
    fn jit_coercao_int_float() {
        let src = "fn main() -> float { return 1 + 0.5 }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Float(1.5)));
    }

    #[test]
    fn overflow_verificado_cai_no_interpretador() {
        assert_eq!(int("fn main() -> int { return 9223372036854775807 + 1 }"), None);
        let mul = "fn main() -> int { let mut x = 1  let mut i = 0 \
                   while i < 64 { x = x * 2  i = i + 1 } return x }";
        assert_eq!(int(mul), None);
        assert_eq!(int("fn main() -> int { return 1000 * 1000 + 7 }"), Some(1000007));
    }

    #[test]
    fn jit_div_e_mod() {
        assert_eq!(int("fn main() -> int { return 17 / 5 }"), Some(3));
        assert_eq!(int("fn main() -> int { return 17 % 5 }"), Some(2));
        assert_eq!(int("fn main() -> int { return (0 - 17) / 5 }"), Some(-3));
    }

    #[test]
    fn div_por_zero_verificada_cai_no_interpretador() {
        assert_eq!(int("fn main() -> int { let z = 0 return 10 / z }"), None);
        assert_eq!(int("fn main() -> int { let z = 0 return 10 % z }"), None);
        assert_eq!(int("fn main() -> int { return 100 / 4 }"), Some(25));
    }

    #[test]
    fn fora_do_subset_devolve_none() {
        assert_eq!(jit_main_locked("fn main() -> int { return \"x\" }"), None);
    }

    #[test]
    fn jit_and_or_not() {
        let src = "fn main() -> int {\n  let a = 3 > 1 && 2 < 5\n  let b = 1 > 9 || 4 == 4\n  let c = !(1 > 9)\n  if a && b && c { return 1 }\n  return 0\n}";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(1)));
    }

    #[test]
    fn jit_match_int() {
        let src = "fn classifica(n: int) -> int {\n  match n {\n    0 => return 100,\n    1 => return 200,\n    _ => return 999,\n  }\n}\nfn main() -> int { return classifica(1) + classifica(0) + classifica(7) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(200 + 100 + 999)));
    }

    #[test]
    fn jit_match_binding_e_corpo() {
        let src = "fn f(n: int) -> int {\n  let mut r = 0\n  match n {\n    2 => { r = 20 },\n    x => { r = x * 2 },\n  }\n  return r\n}\nfn main() -> int { return f(2) + f(5) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(20 + 10)));
    }

    #[test]
    fn jit_match_sem_catchall_cai_no_interp() {
        let src = "fn main() -> int { match 5 { 1 => return 1, 2 => return 2 } return 0 }";
        assert_eq!(jit_main_locked(src), None);
    }

    #[test]
    fn jit_compound_assign() {
        let src = "fn main() -> int {\n  let mut s = 0\n  for i in 1..=5 { s += i }\n  s *= 2\n  return s\n}";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(30)));
    }

    #[test]
    fn jit_for_range() {
        let src = "fn main() -> int {\n  let mut s = 0\n  for i in 0..10 { s = s + i }\n  for j in 1..=5 { s = s + j }\n  return s\n}";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(60)));
    }

    #[test]
    fn jit_for_range_break_continue() {
        let src = "fn main() -> int {\n  let mut s = 0\n  for i in 0..10 {\n    if i >= 6 { break }\n    if i % 2 != 0 { continue }\n    s = s + i\n  }\n  return s\n}";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(6)));
    }

    #[test]
    fn jit_tuple_destructure() {
        let src = "fn main() -> int { let t = (3, 4)  let (a, b) = t  return a + b }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(7)));
    }

    #[test]
    fn jit_tuple_index() {
        let src = "fn main() -> int { let t = (10, 20, 30)  return t[0] + t[1] + t[2] }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(60)));
    }

    #[test]
    fn jit_tuple_mixto_int_float() {
        let src = "fn main() -> float { let t = (2, 1.5)  let (a, b) = t  return a + b }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Float(3.5)));
    }

    #[test]
    fn jit_tuple_em_funcao_local() {
        let src = "fn dist(a: int, b: int) -> int {\n  let t = (a, b)\n  let (x, y) = t\n  return x * x + y * y\n}\nfn main() -> int { return dist(3, 4) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(25)));
    }

    #[test]
    fn jit_tuple_aninhado_cai_no_interp() {
        let src = "fn main() -> int { let t = (1, (2, 3))  return 0 }";
        assert_eq!(jit_main_locked(src), None);
    }

    #[test]
    fn jit_pow_int() {
        assert_eq!(int("fn main() -> int { return 2 ** 10 }"), Some(1024));
        assert_eq!(int("fn main() -> int { return 2 ** 10 + 17 % 5 }"), Some(1026));
    }

    #[test]
    fn jit_pow_negativo_cai_no_interp() {
        // expoente negativo (E0512) → fallback ao interpretador.
        assert_eq!(int("fn main() -> int { let e = 0 - 1  return 2 ** e }"), None);
    }

    #[test]
    fn jit_result_e_try_caem_no_interp() {
        let src = "fn safe(n: int) { if n < 0 { return Err(\"neg\") } return Ok(n) } \
                   fn main() -> int { let r = safe(5)? return r }";
        assert_eq!(jit_main_locked(src), None);
    }

    #[test]
    fn jit_and_short_circuits_rhs() {
        // `&&` curto-circuita: com x=0, `x != 0` é falso e `(10 / x)` JAMAIS é avaliado.
        // A `div` por zero está num bloco inalcançável em runtime, por isso o JIT compila
        // o diamante de CFG (NÃO cai no interpretador) e devolve o valor seguro (7).
        let src = "fn main() -> int {\n  let x = 0\n  if x != 0 && (10 / x) > 1 { return 1 }\n  return 7\n}";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(7)));
    }

    #[test]
    fn jit_print_string_main_corre_e_devolve_unit() {
        // `fn main() { print("hello") }` — retorno unidade; o JIT executa-o (o `print`
        // escreve no stdout) e devolve `Unit` (não há valor para o chamador imprimir).
        let src = "fn main() { print(\"hello\") }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Unit));
    }

    #[test]
    fn jit_print_concat_corre() {
        let src = "fn main() { let s = \"a\" + \"b\"  print(s) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Unit));
    }

    #[test]
    fn jit_print_scalars_corre() {
        assert_eq!(jit_main_locked("fn main() { print(42) }"), Some(JitValue::Unit));
        assert_eq!(jit_main_locked("fn main() { print(3.5) }"), Some(JitValue::Unit));
        assert_eq!(jit_main_locked("fn main() { print(true) }"), Some(JitValue::Unit));
    }

    #[test]
    fn jit_string_eq_em_funcao() {
        // string `==` num corpo, com retorno escalar extraível.
        let src = "fn main() -> int { let s = \"abc\"  if s == \"abc\" { return 1 } return 0 }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(1)));
    }

    #[test]
    fn jit_string_concat_em_funcao() {
        let src = "fn eq() -> bool { let s = \"foo\" + \"bar\"  return s == \"foobar\" } \
                   fn main() -> int { if eq() { return 1 } return 0 }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(1)));
    }

    #[test]
    fn jit_or_short_circuits_rhs() {
        // `||` curto-circuita: `x == 5` é verdadeiro, logo `(10 / 0)` nunca executa → 1.
        let src = "fn main() -> int {\n  let x = 5\n  if x == 5 || (10 / 0) > 1 { return 1 }\n  return 7\n}";
        assert_eq!(jit_main_locked(src), Some(JitValue::Int(1)));
    }

    // ── Leak-free: o contador de objectos vivos do runtime regressa à linha de base ──
    //
    // `jit_main` corre IN-PROCESS, por isso as strings são alocadas/libertadas pelo mesmo
    // `ayize-rt` cujo contador `LIVE` lemos aqui. Depois de o programa correr, o contador
    // tem de regressar ao valor de antes — prova directa de leak-free (sem valgrind). Um
    // double-free/UAF, por outro lado, faria CRASH ao processo do teste (SIGABRT/SIGSEGV).

    /// Mutex que SERIALIZA os testes de leak: o contador `LIVE` do runtime é um estado
    /// global do processo, por isso ler `before`/`after` à volta de um `jit_main` só é
    /// fiável se nenhum outro teste estiver a alocar/libertar strings em paralelo. (O
    /// `cargo test` corre testes em threads concorrentes por omissão.)
    static LEAK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// `jit_main` serializado para os testes. `jit_main` corre código JIT que lê/escreve os
    /// estados GLOBAIS do processo `LIVE` e `DYN_ERROR` (no `ayize-rt` ligado): limpa o flag de
    /// erro antes de correr e lê-o depois para decidir o *fallback*. Dois `jit_main` em threads
    /// de teste concorrentes corromperiam essa decisão. Tranca o MESMO mutex dos testes de leak
    /// (`LEAK_LOCK`) e limpa o flag à entrada, dando a cada teste um ponto de partida
    /// determinista. NÃO usar dentro de `live_delta` (já tranca o `LEAK_LOCK` → deadlock). Só
    /// isolamento de testes (#[cfg(test)]) — não altera o runtime.
    fn jit_main_locked(src: &str) -> Option<JitValue> {
        let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ayize_rt::ayize_rt_dyn_error_clear();
        jit_main(src)
    }

    #[test]
    fn jit_run_distingue_erro_com_e_sem_efeitos() {
        // auditoria H1: depois de um erro de runtime, o CLI só pode re-executar no
        // interpretador se o JIT ainda não tiver produzido efeitos (senão duplica-os).
        let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ayize_rt::ayize_rt_dyn_error_clear();
        let puro = "fn main() -> int { return 9223372036854775807 + 1 }";
        assert!(matches!(jit_run(puro), JitRun::RuntimeError { effects: false, .. }));
        let com_print = "fn main() { print(\"antes\")  let z = 0  print(10 / z) }";
        assert!(matches!(jit_run(com_print), JitRun::RuntimeError { effects: true, .. }));
        assert_eq!(jit_run("fn main() -> int { return 2 }"), JitRun::Ran(JitValue::Int(2)));
        // fora do subset: nada correu.
        assert_eq!(jit_run("fn main() -> int { return \"x\" }"), JitRun::NotCompiled);
    }

    #[test]
    fn jit_para_no_ponto_do_erro() {
        // auditoria C2: depois de um erro, o código compilado REGRESSA já (também através de
        // chamadas) em vez de continuar com o valor-substituto. Cada programa tem um ciclo
        // infinito a seguir ao erro: o teste só termina se o JIT parar no erro.
        let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for src in [
            "fn main() -> int { let xs = [1, 2]  let k = xs[5]  let mut i = 0  while k == 0 { i = i + 1 }  return i }",
            "fn f(a: int, b: int) -> int { return a / b }\nfn main() -> int { let r = f(1, 0)  let mut n = 0  while r == 0 { n = n + 1 }  return n }",
            "fn g(x: int) -> int { return x + 1 }\nfn main() -> int { let r = g(9223372036854775807)  let mut n = 0  while r < 0 { n = n + 1 }  return n }",
        ] {
            ayize_rt::ayize_rt_dyn_error_clear();
            assert!(
                matches!(jit_run(src), JitRun::RuntimeError { effects: false, .. }),
                "deve falhar sem efeitos: {src}"
            );
        }
        ayize_rt::ayize_rt_dyn_error_clear();
    }

    /// Corre `src` por JIT e devolve a variação do contador de objectos vivos do runtime
    /// (alocados − libertados). 0 = leak-free. Serializado via `LEAK_LOCK`.
    ///
    /// Outros testes JIT (não-leak) podem alocar/libertar strings em paralelo; cada um é,
    /// ele próprio, leak-free (net 0), por isso só consegue INFLAR transitoriamente o `after`
    /// entre as nossas leituras — nunca ESCONDER uma fuga real (uma fuga real é determinística
    /// e o seu mínimo observado é > 0). Por isso medimos algumas vezes e ficamos com o
    /// MÍNIMO: converge para o valor verdadeiro (0 se não houver fuga).
    fn live_delta(src: &str) -> i64 {
        let _guard = LEAK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut best = i64::MAX;
        for _ in 0..5 {
            let before = ayize_rt::ayize_rt_live_count();
            let r = jit_main(src);
            assert!(r.is_some(), "program should JIT-compile and run: {src}");
            best = best.min(ayize_rt::ayize_rt_live_count() - before);
            if best <= 0 {
                break;
            }
        }
        best
    }

    #[test]
    fn leakfree_temporarios_entre_blocos() {
        // cada construção que abre blocos a meio de uma expressão, nos ramos de sucesso e de erro:
        // nem fuga (delta > 0) nem double-free (delta < 0).
        let src = include_str!("../../../conformance/68-temporarios-entre-blocos.az");
        assert_eq!(live_delta(src), 0);
        // num laço, uma fuga por volta seria visível mesmo que a de uma só chamada não o fosse.
        let src = "fn g(n: int) { if n > 1 { return Err(\"e\") } return Ok(n) } \
                   fn h(a: string, n: int) -> string { return \"${a} ${n}\" } \
                   fn t(n: int) { let q = \"z\" return Ok(h(\"ab\" + q, g(n)?)) } \
                   fn main() -> int { let mut i = 0 let mut k = 0 \
                   while i < 500 { if is_ok(t(i % 3)) { k = k + 1 } i = i + 1 } return k }";
        assert_eq!(live_delta(src), 0);
        assert_eq!(int(src), Some(334));
    }

    #[test]
    fn leakfree_chamadas_em_cauda() {
        // A chamada larga os locais antes de saltar: nem fuga por passo, nem um argumento morto.
        let own = "fn f(n: int, a: string, b: string) -> string { let c = a + \"${n}\" if n == 0 { return c } return f(n - 1, b, \"x\" + \"y\") } \
                   fn main() -> int { return f(300, \"a\" + \"b\", \"c\" + \"d\").len() }";
        let mutual = "fn f(n: int, xs: [int], s: string) -> [int] { if n == 0 { return xs } return g(s + \"!\", n - 1, [n, xs[0]]) } \
                      fn g(s: string, n: int, xs: [int]) -> [int] { if n == 0 { return xs } return f(n - 1, xs, s) } \
                      fn main() -> int { return f(300, [1, 2], \"a\" + \"b\").len() }";
        let closures = "fn soma(n, k) { let s = \"n\" + \"${n}\" if n == 0 { return k(s) } return soma(n - 1, fn(r) => k(\"${r}${s}\")) } \
                        fn aplica(f, x) { return f(x) } \
                        fn main() -> int { let s = soma(200, fn(r) => r) print(s) let b = \"b\" + \"c\" \
                        fn ping(n) { if n == 0 { return b } return aplica(ping, n - 1) } print(ping(300)) print([1, 2].map(ping)) return 1 }";
        let structs = "struct E { i: int, s: int } fn f(e: E) -> int { if e.i == 0 { return e.s } return f(E { i: e.i - 1, s: e.s + 1 }) } \
                       fn main() -> int { return f(E { i: 300, s: 0 }) }";
        for src in [own, mutual, closures, structs] {
            assert_eq!(live_delta(src), 0, "{src}");
        }
        assert_eq!(int(own), Some(3));
        assert_eq!(int(structs), Some(300));
    }

    #[test]
    fn leakfree_pop_de_lista_dinamica() {
        // o `pop` transfere a +1 da lista para o resultado: guardado, descartado, passado a uma
        // função (com o mesmo elemento ainda emprestado por `xs[2]`), vivo através de um `?`, e
        // sobre uma lista vazia (`nil`).
        let src = "fn g(n: int) { if n > 1 { return Err(\"e\") } return Ok(n) } \
                   fn mix(a, b) { return \"${a} ${b}\" } \
                   fn t(n: int) { let xs = [\"z\", 1] xs.push(\"p\" + \"q\") return Ok(mix(xs.pop(), g(n)?)) } \
                   fn main() -> int { let xs = [\"s\", 1] let mut i = 0 let mut k = 0 \
                   while i < 300 { \
                   xs.push(\"a\" + \"b\") let p = xs.pop() if p == \"ab\" { k = k + 1 } \
                   xs.push(\"c\" + \"d\") xs.pop() \
                   xs.push([\"e\" + \"f\", 1]) if mix(xs[2], xs.pop()) == \"[ef, 1] [ef, 1]\" { k = k + 1 } \
                   if is_ok(t(i % 3)) { k = k + 1 } \
                   i = i + 1 } \
                   xs.pop() xs.pop() if \"${xs.pop()}\" == \"nil\" { k = k + 1 } return k }";
        assert_eq!(live_delta(src), 0);
        assert_eq!(int(src), Some(801));
    }

    #[test]
    fn pop_nao_liberta_o_elemento_emprestado_noutro_bloco() {
        // `xs[2]` empresta o elemento que o `pop` tira e liberta antes do `?`; o `mix` só o usa
        // no bloco seguinte.
        let src = "fn g(x, n: int) { if n > 1 { return Err(\"e\") } return Ok(\"<${x}>\") } \
                   fn mix(a, b) { return \"${a} ${b}\" } \
                   fn t(n: int) { let xs = [\"s\", 1] xs.push(\"p\" + \"q\") \
                   return Ok(mix(xs[2], g(xs.pop(), n)?)) } \
                   fn main() -> int { let mut i = 0 let mut k = 0 while i < 300 { \
                   if \"${t(i % 3)}\" == \"Ok(pq <pq>)\" { k = k + 1 } i = i + 1 } return k }";
        assert_eq!(live_delta(src), 0);
        assert_eq!(int(src), Some(200));
    }

    #[test]
    fn elemento_lido_sobrevive_a_uma_funcao_que_o_tira_ou_substitui() {
        // `xs[2]` é avaliado antes de a função chamada tirar (ou trocar) esse elemento da lista.
        let src = "fn tira(xs: [string]) -> int { xs.pop() return 1 } \
                   fn troca(xs: [string]) -> int { xs[2] = \"novo\" return 1 } \
                   fn poe(xs: [string], n: int) { xs.push(\"popped-${n}\") } \
                   fn mix(a, b) { return \"${a} ${b}\" } \
                   fn main() -> int { let xs = [\"s\", \"t\"] let mut i = 0 let mut k = 0 while i < 300 { \
                   poe(xs, 7) if mix(xs[2], tira(xs)) == \"popped-7 1\" { k = k + 1 } \
                   poe(xs, 7) if xs[2] == \"popped-${tira(xs) + 6}\" { k = k + 1 } \
                   poe(xs, 7) if mix(xs[2], troca(xs)) == \"popped-7 1\" { k = k + 1 } \
                   xs.pop() i = i + 1 } return k }";
        assert_eq!(live_delta(src), 0);
        assert_eq!(int(src), Some(900));
    }

    #[test]
    fn leakfree_hello() {
        assert_eq!(live_delta("fn main() { print(\"hello\") }"), 0);
    }

    #[test]
    fn leakfree_concat_e_print() {
        assert_eq!(live_delta("fn main() { let s = \"a\" + \"b\"  print(s) }"), 0);
    }

    #[test]
    fn leakfree_string_returning_fn() {
        let src = "fn greet(n: string) -> string { return \"hi \" + n } \
                   fn main() { let s = greet(\"world\")  print(s) }";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_string_em_funcao_com_eq() {
        let src = "fn main() -> int { let s = \"abc\"  if s == \"abc\" { return 1 } return 0 }";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_reatribuicao_string() {
        // reatribuir o mesmo local liberta o valor antigo (release(antigo) no Store).
        let src = "fn main() { let mut s = \"a\"  s = \"b\"  s = \"c\" + \"d\"  print(s) }";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_loop_de_concats() {
        // STRESS: ~100k concatenações num laço. Memória limitada (cada iteração liberta o
        // valor anterior no `Store`) e leak-free no fim. Um double-free faria crash.
        let src = "fn main() {\n  let mut s = \"x\"\n  let mut i = 0\n  while i < 100000 {\n    s = s + \"y\"\n    i = i + 1\n  }\n  print(s)\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_struct_heap_simples() {
        // um struct de heap (campo string) construído + lido + impresso → leak-free no fim
        // (a célula `AyStruct` é um temporário-dono libertada no fim do bloco, e liberta o
        // campo string recursivamente).
        let src = "type User { name: string  age: int } \
                   fn main() { let u = User { name: \"Ana\", age: 30 }  print(u.name)  print(u.age) }";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_struct_heap_loop_com_mutacao() {
        // STRESS: ~50k structs com campos string/lista construídos + MUTADOS num laço. Cada
        // iteração: aloca uma célula `AyStruct`, muta um campo string (release do antigo +
        // retain do novo) e um campo lista. Memória limitada e leak-free no fim — um
        // double-free/UAF faria crash do teste (JIT in-process).
        let src = "type Rec { tag: string  xs: [int] } \
                   fn main() {\n  let mut i = 0\n  while i < 50000 {\n    \
                     let r = Rec { tag: \"a\", xs: [1, 2, 3] }\n    \
                     r.tag = \"b\" + \"c\"\n    \
                     r.xs = [4, 5]\n    \
                     i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_closure_captura_struct_loop() {
        // STRESS: ~50k structs construídos + capturados por closures + chamados, num laço. Cada
        // iteração aloca uma célula `AyStruct` (StructBoxDyn), o env da closure e o campo lido
        // (DynField retém-no); todos libertados no fim do bloco. Leak-free e memória limitada —
        // um double-free/UAF faria crash do teste (JIT in-process).
        let src = "type U { name: string  age: int } \
                   fn main() {\n  let mut i = 0\n  while i < 50000 {\n    \
                     let u = U { name: \"Ana\", age: 30 }\n    \
                     let g = fn() => u.name\n    \
                     print(g())\n    \
                     i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_interp_simples() {
        // interpolação de um int: ToStr + StrConcat são temporários-donos libertados no fim
        // do bloco — net 0 vivos depois de correr.
        let src = "fn main() { let n = 3  print(\"n = ${n}, sq = ${n * n}\") }";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_interp_dentro_do_loop() {
        // STRESS: interpolação (ToStr int + concats) construída a CADA iteração de um laço de
        // 100k — memória limitada (os temporários-donos são libertados no fim do bloco a cada
        // iteração) e leak-free no fim. Prova que a interpolação não vaza num laço.
        let src = "fn main() {\n  let mut i = 0\n  while i < 100000 {\n    let s = \"i = ${i}, double = ${i * 2}\"\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_string_local_dentro_do_loop() {
        // local string DECLARADO no corpo do laço: criado/libertado a cada iteração.
        let src = "fn main() {\n  let mut i = 0\n  while i < 50000 {\n    let t = \"a\" + \"b\"\n    print(t)\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_string_arg_passada_a_funcao() {
        let src = "fn len_ok(s: string) -> bool { return s == \"foobar\" } \
                   fn main() -> int { let s = \"foo\" + \"bar\"  if len_ok(s) { return 1 } return 0 }";
        assert_eq!(live_delta(src), 0);
    }

    // ── Mapas e conjuntos (AEP-0019 Fase 4): equivalência + leak-free via JIT ─────────

    #[test]
    fn jit_map_basico() {
        // `for k in m` itera as CHAVES por ordem de inserção (igual ao interpretador).
        let src = "fn main() { let m = {\"a\": 1, \"b\": 2}  print(m[\"a\"])  print(m.len()) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Unit));
    }

    #[test]
    fn jit_set_basico() {
        let src = "fn main() { let s = set{3, 1, 3, 2}  print(s.len())  print(s.contains(1)) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Unit));
    }

    #[test]
    fn jit_map_missing_key_cai_no_interp() {
        // chave em falta acende E0553 → fallback ao interpretador.
        assert_eq!(jit_main_locked("fn main() { let m = {\"a\": 1}  print(m[\"z\"]) }"), None);
        ayize_rt::ayize_rt_dyn_error_clear();
    }

    #[test]
    fn leakfree_map_loop() {
        // STRESS: constrói um mapa (chaves+valores string) a cada iteração de um laço — os
        // temporários-donos (o `AyValue` Map, as chaves Str) são libertados no fim do bloco;
        // memória limitada e leak-free no fim. Um double-free faria crash.
        let src = "fn main() {\n  let mut i = 0\n  while i < 20000 {\n    let m = {\"a\": \"x\", \"b\": \"y\"}\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_set_loop() {
        let src = "fn main() {\n  let mut i = 0\n  while i < 20000 {\n    let s = set{\"a\", \"b\", \"a\", \"c\"}\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_map_of_list_e_iteracao() {
        // mapa com valor de lista heterogénea (release recursivo) + iteração das chaves.
        let src = "fn main() {\n  let mut i = 0\n  while i < 10000 {\n    let m = {\"xs\": [1, \"a\", 2]}\n    for k in m { print(k) }\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_set_union() {
        // union devolve um conjunto NOVO (temporário-dono) libertado no fim do bloco.
        let src = "fn main() {\n  let mut i = 0\n  while i < 10000 {\n    let a = set{1, 2, 3}\n    let b = set{2, 3, 4}\n    let c = a.union(b)\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    // ── Listas escalares (AEP-0019 Fase 4) ──────────────────────────────────────────

    #[test]
    fn jit_list_sum_for() {
        let src = "fn main() -> int { let xs = [10, 20, 30, 40]  let mut s = 0  for x in xs { s = s + x }  return s }";
        assert_eq!(int(src), Some(100));
    }

    #[test]
    fn jit_list_index_e_len() {
        assert_eq!(int("fn main() -> int { let xs = [5, 6, 7]  return xs[1] }"), Some(6));
        assert_eq!(int("fn main() -> int { let xs = [5, 6, 7]  return xs.len() }"), Some(3));
    }

    #[test]
    fn jit_list_index_negativo() {
        // negativos contam do fim, como o interpretador (`-1` = último).
        assert_eq!(int("fn main() -> int { let xs = [5, 6, 7]  return xs[-1] }"), Some(7));
    }

    #[test]
    fn jit_list_float() {
        let src = "fn main() -> float { let ys = [1.5, 2.5]  return ys[0] + ys[1] }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Float(4.0)));
    }

    #[test]
    fn jit_list_passada_e_retornada() {
        // lista passada a função (soma por iteração) e uma função que devolve uma lista.
        let src = "fn soma(xs: [int]) -> int { let mut s = 0  for x in xs { s = s + x }  return s } \
                   fn faz() -> [int] { return [1, 2, 3, 4] } \
                   fn main() -> int { return soma(faz()) }";
        assert_eq!(int(src), Some(10));
    }

    #[test]
    fn jit_list_literal_no_for() {
        let src = "fn main() -> int { let mut s = 0  for x in [2, 4, 6] { s = s + x }  return s }";
        assert_eq!(int(src), Some(12));
    }

    #[test]
    fn jit_list_oob_cai_no_interp() {
        // índice fora de limites acende o flag → `jit_main` devolve None (fallback ao interp,
        // que reporta E0502). Não compila/corre como sucesso.
        assert_eq!(jit_main_locked("fn main() -> int { let xs = [1, 2]  return xs[5] }"), None);
    }

    #[test]
    fn jit_list_de_strings_compila() {
        // lista de strings → `List(Dynamic)` (AyValue), suportada nativamente (esta fatia).
        assert_eq!(jit_main_locked("fn main() { let xs = [\"a\", \"b\"]  print(xs[0]) }"), Some(JitValue::Unit));
        // index/len de uma lista de strings, devolvendo um int.
        assert_eq!(int("fn main() -> int { let xs = [\"a\", \"b\", \"c\"]  return xs.len() }"), Some(3));
    }

    #[test]
    fn jit_list_heterogenea_compila() {
        // lista heterogénea `[1, "a", true]` → `List(Dynamic)`, compila nativamente.
        assert_eq!(int("fn main() -> int { let xs = [1, \"a\", true]  return xs.len() }"), Some(3));
        // mista numérica `[1, 2.0]` também (não coage → dinâmica).
        assert_eq!(int("fn main() -> int { let xs = [1, 2.0]  return xs.len() }"), Some(2));
    }

    #[test]
    fn jit_list_vazia_cai_no_interp() {
        assert_eq!(jit_main_locked("fn main() -> int { let xs = []  return xs.len() }"), None);
    }

    // ── Mutação de listas escalares: push + atribuição indexada (AEP-0019 Fase 4) ──────

    #[test]
    fn jit_list_push_len_e_get() {
        // push cresce a lista; len e o índice do novo elemento batem.
        let src = "fn main() -> int { let mut xs = [1, 2]  xs.push(3)  xs.push(4)  return xs.len() + xs[3] }";
        assert_eq!(int(src), Some(8)); // 4 (len) + 4 (xs[3])
    }

    #[test]
    fn jit_list_index_assign() {
        let src = "fn main() -> int { let mut xs = [10, 20, 30]  xs[1] = 99  return xs[1] }";
        assert_eq!(int(src), Some(99));
    }

    #[test]
    fn jit_list_aliasing_push() {
        // CRÍTICO: aliasing. `ys = xs` partilha o handle; `ys.push` faz o `xs` ver o
        // crescimento (igual ao `Rc<RefCell>` do interpretador).
        let src = "fn main() -> int { let xs = [1, 2]  let ys = xs  ys.push(3)  return xs.len() }";
        assert_eq!(int(src), Some(3));
    }

    #[test]
    fn jit_list_aliasing_index_assign() {
        // aliasing também na atribuição indexada: muta através do handle partilhado.
        let src = "fn main() -> int { let xs = [1, 2, 3]  let ys = xs  ys[0] = 42  return xs[0] }";
        assert_eq!(int(src), Some(42));
    }

    #[test]
    fn jit_list_push_loop_1000() {
        // crescimento ao longo de muitos pushes (vários reallocs), depois soma via for.
        let src = "fn main() -> int { let mut xs = [0]  let mut i = 1  while i < 1000 { xs.push(i)  i = i + 1 }  let mut s = 0  for x in xs { s = s + x }  return s }";
        assert_eq!(int(src), Some((0..1000).sum()));
    }

    #[test]
    fn jit_list_push_float() {
        let src = "fn main() -> float { let mut ys = [1.5]  ys.push(2.5)  return ys[0] + ys[1] }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Float(4.0)));
    }

    #[test]
    fn jit_list_index_assign_oob_cai_no_interp() {
        // OOB na atribuição indexada acende o flag → fallback (E0502 no interp).
        assert_eq!(jit_main_locked("fn main() -> int { let mut xs = [1, 2]  xs[99] = 1  return 0 }"), None);
    }

    #[test]
    fn jit_list_push_dinamica_compila() {
        // push numa lista de strings (`List(Dynamic)`) → boxa o argumento; suportado nativo.
        assert_eq!(int("fn main() -> int { let mut xs = [\"a\"]  xs.push(\"b\")  return xs.len() }"), Some(2));
    }

    #[test]
    fn leakfree_list_push_no_loop() {
        // STRESS leak: a cada iteração cria uma lista e empurra-lhe elementos (forçando
        // reallocs); o realloc tem de libertar o buffer antigo → leak-free no fim.
        let src = "fn main() {\n  let mut i = 0\n  while i < 5000 {\n    let mut xs = [i]\n    xs.push(i + 1)\n    xs.push(i + 2)\n    xs.push(i + 3)\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_list_index_assign() {
        assert_eq!(live_delta("fn main() -> int { let mut xs = [1, 2, 3]  xs[0] = 9  return xs[0] }"), 0);
    }

    #[test]
    fn leakfree_list_index_e_len() {
        assert_eq!(live_delta("fn main() -> int { let xs = [5, 6, 7]  return xs[1] + xs.len() }"), 0);
    }

    #[test]
    fn leakfree_list_for_sum() {
        let src = "fn main() -> int { let xs = [10, 20, 30, 40]  let mut s = 0  for x in xs { s = s + x }  return s }";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_list_construida_no_loop() {
        // STRESS: constrói uma lista a CADA iteração de um laço grande; cada uma é um
        // temporário-dono libertado no fim do bloco → memória limitada, leak-free no fim.
        let src = "fn main() {\n  let mut i = 0\n  while i < 100000 {\n    let xs = [i, i + 1, i + 2]\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_list_passada_e_retornada() {
        let src = "fn soma(xs: [int]) -> int { let mut s = 0  for x in xs { s = s + x }  return s } \
                   fn faz() -> [int] { return [1, 2, 3, 4] } \
                   fn main() -> int { return soma(faz()) }";
        assert_eq!(live_delta(src), 0);
    }

    // ── Valores DINÂMICOS / HETEROGÉNEOS — AyValue (AEP-0019 Fase 4) ──────────────────

    #[test]
    fn jit_heterogeneous_list_for_print() {
        // o caso canónico do AEP: itera uma lista heterogénea e imprime cada elemento.
        let src = "fn main() { let xs = [1, \"two\", true]  for x in xs { print(x) } }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Unit));
    }

    #[test]
    fn jit_dyn_list_index_e_len() {
        assert_eq!(int("fn main() -> int { let xs = [1, \"a\", true]  return xs.len() }"), Some(3));
    }

    #[test]
    fn jit_dyn_list_index_negativo() {
        // index dinâmico (negativo do fim) de uma lista heterogénea, depois print.
        let src = "fn main() { let xs = [1, \"a\", true]  print(xs[-1]) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Unit));
    }

    #[test]
    fn jit_dyn_list_push_e_index_assign() {
        let src = "fn main() -> int { let mut xs = [1, \"a\"]  xs.push(true)  xs[0] = 9  return xs.len() }";
        assert_eq!(int(src), Some(3));
    }

    #[test]
    fn jit_dyn_list_aliasing_push() {
        // aliasing preservado também numa lista dinâmica (handle partilhado).
        let src = "fn main() -> int { let xs = [1, \"a\"]  let ys = xs  ys.push(true)  return xs.len() }";
        assert_eq!(int(src), Some(3));
    }

    #[test]
    fn jit_dyn_list_oob_cai_no_interp() {
        // OOB numa lista dinâmica acende o flag → fallback (E0502 no interp).
        assert_eq!(jit_main_locked("fn main() { let xs = [1, \"a\"]  print(xs[9]) }"), None);
    }

    #[test]
    fn jit_dyn_type_error_cai_no_interp() {
        // somar um valor dinâmico string a um int em runtime → E0510 (flag dinâmico) → fallback.
        let src = "fn main() -> int { let xs = [1, \"a\"]  let total = xs[0] + xs[1]  return 0 }";
        assert_eq!(jit_main_locked(src), None);
    }

    #[test]
    fn jit_dyn_arith_int_em_runtime() {
        // os elementos são dinâmicos (lista heterogénea), mas em runtime são int+int: a soma
        // dinâmica devolve um int e NÃO cai no interpretador (compila via DynBinary).
        let src = "fn main() -> int { let xs = [10, \"a\", 20]  let s = xs[0] + xs[2]  if s == 30 { return 1 } return 0 }";
        assert_eq!(int(src), Some(1));
    }

    #[test]
    fn jit_dyn_nil_print() {
        // um nil dinâmico (op de runtime em erro produz nil; aqui via lista com nil literal
        // não existe — usamos uma comparação dinâmica que é false e imprime via interp). Em vez
        // disso, testamos o print de uma string dinâmica concatenada.
        let src = "fn main() { let xs = [\"a\", \"b\"]  print(xs[0]) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Unit));
    }

    #[test]
    fn leakfree_heterogeneous_list_loop() {
        // STRESS: constrói uma lista heterogénea (com strings) a cada iteração → o release
        // recursivo dos AyValue de heap tem de a deixar leak-free.
        let src = "fn main() {\n  let mut i = 0\n  while i < 50000 {\n    let xs = [i, \"x\", true]\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_dyn_list_push_strings_loop() {
        // STRESS: empurra strings (boxadas) para uma lista dinâmica num laço (vários reallocs +
        // payloads de heap) → leak-free.
        let src = "fn main() {\n  let mut i = 0\n  while i < 5000 {\n    let mut xs = [\"a\", i]\n    xs.push(\"b\")\n    xs.push(\"c\")\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_dyn_for_print() {
        let src = "fn main() { let xs = [1, \"two\", true]  for x in xs { print(x) } }";
        assert_eq!(live_delta(src), 0);
    }

    // ── Result (Ok/Err) + `?` (AEP-0019 Fase 4) ──────────────────────────────────────

    // NOTA: estes testes usam `print` (main devolve Unit, a regra escalar/unit-main do AOT).
    // O valor escalar é unboxado das condições/`is_ok`; um `main` que devolva o PAYLOAD escalar
    // de um Result directamente (ex.: `return unwrap_or(r, 0)` num `-> int`) tem `Ret(Dynamic)`
    // ≠ `I64` → fallback (a equivalência mantém-se via interpretador). A correcção do valor
    // impresso é validada contra o interpretador no `ayize-cli/tests/jit_equivalence.rs`.

    #[test]
    fn jit_result_is_ok_unwrap() {
        // is_ok/is_err sobre Ok/Err → bool extraível para uma condição.
        assert_eq!(int("fn main() -> int { let r = Ok(1)  if is_ok(r) { return 1 } return 0 }"), Some(1));
        assert_eq!(int("fn main() -> int { let r = Err(\"x\")  if r.is_err() { return 1 } return 0 }"), Some(1));
        // unwrap_or imprime (main devolve Unit) — compila e corre.
        assert_eq!(jit_main_locked("fn main() { let r = Ok(42)  print(unwrap_or(r, 0)) }"), Some(JitValue::Unit));
        assert_eq!(jit_main_locked("fn main() { let r = Err(\"e\")  print(r.unwrap_or(7)) }"), Some(JitValue::Unit));
    }

    #[test]
    fn jit_try_ok_unwraps() {
        // `?` num Ok desempacota e continua; `run` devolve Ok, main imprime o Result.
        let src = "fn checked_div(a: int, b: int) { if b == 0 { return Err(\"div by zero\") } return Ok(a / b) } \
                   fn run() { let x = checked_div(20, 4)?  return Ok(x + 100) } \
                   fn main() { print(run()) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Unit));
    }

    #[test]
    fn jit_try_err_propaga() {
        // `?` num Err propaga o Err para fora de `run`; main imprime `Err(div by zero)`.
        let src = "fn checked_div(a: int, b: int) { if b == 0 { return Err(\"div by zero\") } return Ok(a / b) } \
                   fn run() { let x = checked_div(10, 0)?  return Ok(x + 1) } \
                   fn main() { print(run()) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Unit));
    }

    #[test]
    fn jit_match_result() {
        let div = "fn checked_div(a: int, b: int) { if b == 0 { return Err(\"div by zero\") } return Ok(a / b) } ";
        // match liga `v` (Ok) / `e` (Err); o corpo imprime → main devolve Unit.
        let ok = format!("{div} fn main() {{ let r = checked_div(9, 3)  match r {{ Ok(v) => {{ print(v) }}, Err(e) => {{ print(e) }} }} }}");
        assert_eq!(jit_main_locked(&ok), Some(JitValue::Unit));
        let err = format!("{div} fn main() {{ let r = checked_div(9, 0)  match r {{ Ok(v) => {{ print(v) }}, Err(e) => {{ print(e) }} }} }}");
        assert_eq!(jit_main_locked(&err), Some(JitValue::Unit));
    }

    #[test]
    fn leakfree_result_loop() {
        // STRESS: cria Ok/Err com payloads de STRING + `?` (Err early-return) num laço → o
        // release recursivo da célula Result (e do payload de heap) e o caminho de `?`-on-Err
        // têm de a deixar leak-free. Um double-free no early-return faria crash.
        let src = "fn checked(s: string, b: int) { if b == 0 { return Err(\"boom: \" + s) } return Ok(b) } \
                   fn run(i: int) { let x = checked(\"x\", i % 2)?  return Ok(x + 1) } \
                   fn main() {\n  let mut i = 0\n  while i < 50000 { let r = run(i)  i = i + 1 }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_result_in_list() {
        // Result a viver numa lista heterogénea, construída a cada iteração → release recursivo.
        let src = "fn main() {\n  let mut i = 0\n  while i < 50000 {\n    let xs = [Ok(i), Err(\"e\")]\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_enum_loop() {
        // STRESS: cria valores de enum com payloads de STRING + LISTA num laço, faz match (que liga
        // e usa os campos via EnumField, retido) → o release recursivo da célula AyEnum (+ payloads
        // de heap) tem de a deixar leak-free. Um double-free no release recursivo faria crash.
        let src = "enum Box { S(string), L(int) } \
                   fn area(b) { return match b { S(s) => s, L(n) => \"n\" } } \
                   fn main() {\n  let mut i = 0\n  while i < 50000 {\n    let b = S(\"hi \" + \"x\")\n    let r = area(b)\n    print(r)\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn leakfree_enum_in_list() {
        // valores de enum (payload de string) a viver numa lista heterogénea, construída a cada
        // iteração → release recursivo da lista solta cada AyEnum, que solta o seu payload.
        let src = "enum Box { S(string), E } \
                   fn main() {\n  let mut i = 0\n  while i < 50000 {\n    let xs = [S(\"a\" + \"b\"), E]\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    // ── Genuinamente NÃO suportado: continua a cair no interpretador (distinção honesta) ──

    #[test]
    fn stdlib_value_pure_call_compila() {
        // AEP-0022 Fase 1: uma chamada à stdlib VALOR-PURA (math.sqrt/pow) num `print` COMPILA
        // nativamente pela ponte de marshalling (devolve `Unit` — `main` correu, não fallback).
        let src = "import math\nfn main() { print(math.sqrt(16.0))  print(math.pow(2.0, 10.0)) }";
        assert_eq!(jit_main_locked(src), Some(JitValue::Unit));
    }

    #[test]
    fn stdlib_value_pure_stats_json_hash_compila() {
        // stats.mean (lista→float), json.to_string (map→str), hash.sha256_hex (byte-list→str).
        assert_eq!(
            jit_main_locked("import stats\nfn main() { print(stats.mean([1.0, 2.0, 3.0])) }"),
            Some(JitValue::Unit)
        );
        assert_eq!(
            jit_main_locked("import json\nfn main() { print(json.to_string({\"a\": 1})) }"),
            Some(JitValue::Unit)
        );
        assert_eq!(
            jit_main_locked("import hash\nfn main() { print(hash.sha256_hex([97, 98, 99])) }"),
            Some(JitValue::Unit)
        );
    }

    #[test]
    fn stdlib_non_allowlisted_cai_no_interp() {
        // chamada a uma fn de stdlib FORA da allow-list — `parallel.go` devolve um handle de tarefa
        // (Task Object) e fica em fallback honesto. (`parallel.map` JÁ compila para nativo via o
        // trampolim *snapshotável* — ver `native_parallel_map_compila`.) NÃO um resultado errado.
        let src = "import parallel\n\
                   fn main() { let t = parallel.go(fn() => 1)  print(\"done\") }";
        assert_eq!(jit_main_locked(src), None);
    }

    #[test]
    fn native_parallel_map_compila() {
        // `parallel.map` com um callback PURO (snapshotável) compila para nativo: o trampolim
        // atravessa para threads-worker por `fn_ptr` + capturas deep-copiadas (env reconstruído
        // thread-local). Resultado == interpretador (a equivalência forte é no harness aot_native).
        let src = "import parallel\n\
                   fn main() { let r = parallel.map([1, 2, 3], fn(x) => x * x)  print(r) }";
        assert!(jit_main_locked(src).is_some());
    }

    #[test]
    fn stdlib_effectful_io_compila() {
        // AEP-0022 Fase 4: os módulos EFEITOSOS (io/fs/os/http) agora compilam — baixam pela ponte,
        // que executa o MESMO efeito de SO que o interpretador (o mesmo código de `ayize-stdlib`).
        // `os.env` lê do ambiente; `http.get` com host bloqueado devolve um Err marshalado (mesmo
        // erro do interp) sem cair em fallback.
        assert_eq!(
            jit_main_locked("import os\nfn main() { print(os.env(\"PATH\")) }"),
            Some(JitValue::Unit)
        );
        assert_eq!(
            jit_main_locked("import http\nfn main() { print(http.get(\"http://127.0.0.1:1/\")) }"),
            Some(JitValue::Unit)
        );
    }

    #[test]
    fn leakfree_stdlib_loop() {
        // STRESS: chamadas à stdlib que devolvem strings/listas a CADA iteração — os temporários
        // marshallados (o AyValue resultado, as listas-arg dinâmicas) são libertados no fim do
        // bloco; memória limitada e leak-free no fim (um double-free faria crash no JIT in-process).
        let src = "import hash\nimport json\nfn main() {\n  let mut i = 0\n  while i < 5000 {\n    let h = hash.sha256_hex([97, 98, 99])\n    let s = json.to_string({\"a\": 1, \"b\": 2})\n    i = i + 1\n  }\n}";
        assert_eq!(live_delta(src), 0);
    }

    #[test]
    fn empty_list_cai_no_interp() {
        // lista vazia: tipo de elemento desconhecido → fallback.
        assert_eq!(jit_main_locked("fn main() -> int { let xs = []  return xs.len() }"), None);
    }
}
