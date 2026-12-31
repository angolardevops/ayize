//! IR tipada de nível médio (MIR) da Ayize — AEP-0019, Fase 2.
//!
//! Esta é a **irmã rica** do `ir.rs` (que é aritmético-puro e serve a demo do
//! avaliador SSA): um **CFG de basic blocks**, cada um com instruções em SSA e um
//! **terminador** (`Br`/`CondBr`/`Switch`/`Ret`). Cada instrução é **tipada**
//! (`Ty`); a presença de `Ty::Dynamic` num nó marca-o como **não-compilável** — é
//! a decisão de *fallback* única e localizada (hoje espalhada por `classify_ty`/
//! `None` em `llvm.rs`).
//!
//! ## Estratégia de locais: alloca + load/store (não phi)
//!
//! Tal como o `llvm.rs` faz hoje (allocas + `mem2reg` do LLVM), cada variável-fonte
//! é um **slot de memória** (`Local`); lê-se com `Load` e escreve-se com `Store`.
//! Evita ter de construir phi-nodes nas junções do CFG durante o *lowering* — a
//! forma SSA "verdadeira" (com phis) é trabalho do LLVM (`mem2reg`) num sub-fase
//! posterior. Cada **instrução** continua a produzir um único `ValueId` (SSA ao
//! nível dos valores temporários); só os locais é que vivem em memória.
//!
//! ## Como o `llvm.rs` vai consumir esta MIR (sub-fase seguinte, ainda não feita)
//!
//! O próximo incremento troca o `llvm.rs` para baixar **a partir desta MIR** (e não
//! da AST), tornando-a a fonte única de verdade:
//!   1. **Fallback:** em vez de espalhar `None` por dezenas de sítios, basta
//!      `mir::verify` + a verificação "esta função contém `Dynamic`?" (`has_dynamic`).
//!      Se sim → cai no interpretador; se não → compila.
//!   2. **Codegen:** cada `Inst` mapeia 1:1 para uma instrução LLVM (`ConstInt`→
//!      `const_int`, `Binary{Add,I64}`→`llvm.sadd.with.overflow`, `Cmp`→`icmp`/`fcmp`,
//!      `IntToFloat`→`sitofp`, `Load`/`Store`→`load`/`store` sobre a `alloca` do
//!      `Local`, `StructGet`→`struct_gep`+`load`, `TupleMake`/`TupleExtract`→
//!      `alloca`+`gep`, terminadores → `br`/`cond_br`/`switch`/`ret`). A coerção
//!      int×float já está resolvida na MIR (instrução `IntToFloat` explícita), pelo
//!      que o codegen deixa de a decidir.
//!
//! Esta MIR está no **build base** (sem a feature `llvm`) — é sempre construível,
//! verificável e interpretável (ver `eval_mir`), como o `ir.rs`.

use std::collections::HashMap;
use std::fmt;

/// O tipo de um valor na MIR. Reflecte exactamente a lista do AEP-0019 §Fase 2.
///
/// **Nota de honestidade (Fase 2 start):** `I64`, `F64`, `Bool`, `Tuple`, `Struct`
/// e `Dynamic` são **produzidos** pelo *lowering* de hoje. `Str`, `List`, `Enum`,
/// `Closure` e `Result` estão **definidos mas ainda não produzidos** — o *lowering*
/// trata os construtos correspondentes como `Dynamic` (fallback). Existem aqui para
/// que as fases seguintes (strings/listas/enums/closures/Result nativos) não tenham
/// de mexer no `enum` — só passam a emiti-los.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ty {
    I64,
    F64,
    Bool,
    /// O tipo "unidade" (`()`/`nil`) — o retorno de uma função sem `return` de valor
    /// (ex.: `fn main() { print(...) }`). Produzido pelo lowering desde a Fase 4 para
    /// permitir um `main` que só faz `print`; no codegen mapeia para `void`.
    Unit,
    Str,
    /// `bytes` (AEP-0041): imutável, com fatias que partilham o buffer. No codegen é o ponteiro de uma
    /// `AyObject` cujo conteúdo só a ponte da stdlib conhece.
    Bytes,
    List(Box<Ty>),
    Tuple(Vec<Ty>),
    /// Um struct, identificado pelo índice no registo de structs do `MirProgram`.
    Struct(u32),
    /// Um enum (tipo-soma), identificado pelo índice no registo de enums.
    Enum(u32),
    /// Uma closure, com a sua assinatura (tipos dos parâmetros + tipo de retorno).
    Closure(Box<ClosureSig>),
    /// Um `Result(T)` — `Ok(T)`/`Err`. (Definido; ainda não produzido.)
    Result(Box<Ty>),
    /// O valor *tagged* (`AyValue`) — a contrapartida nativa do `Value` do interpretador para
    /// nós cujo tipo estático NÃO se consegue fixar num escalar/string/lista homogénea (ex.:
    /// elemento de uma lista heterogénea, valor que flui de algo que o sistema de tipos não
    /// fixa). Desde AEP-0019 Fase 4 (esta fatia) é **codegen-able**: um `AyValue` no runtime
    /// nativo (box/unbox + `ayize_rt_dyn_*`). NÃO força fallback (ao contrário de `Unsupported`).
    Dynamic,
    /// Um nó **genuinamente não suportado** pelo backend nativo (struct/tuplo/map/set/enum/
    /// closure como payload dinâmico, chamadas a stdlib/funções desconhecidas, …). A sua
    /// presença marca a função como **não-compilável** → fallback ao interpretador (JIT) /
    /// erro limpo (AOT). É a distinção honesta entre "dinâmico mas suportado" (`Dynamic` →
    /// AyValue) e "fora do subset" (`Unsupported` → fallback).
    Unsupported,
}

/// A assinatura de uma closure: tipos dos parâmetros + tipo de retorno.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClosureSig {
    pub params: Vec<Ty>,
    pub ret: Ty,
}

impl Ty {
    /// `true` se este tipo É o `AyValue` dinâmico (`Dynamic`) ou uma lista directa de
    /// dinâmicos. Usado pelo lowering para decidir quando boxar/desboxar. NÃO é o gatilho de
    /// fallback (ver `is_unsupported`) — `Dynamic` é suportado nativamente desde esta fatia.
    pub fn is_dynamic(&self) -> bool {
        matches!(self, Ty::Dynamic)
    }

    /// `true` se este tipo é (ou contém) `Unsupported` — o gatilho de **fallback** ao
    /// interpretador. Distingue "fora do subset" de "dinâmico mas suportado" (`Dynamic`).
    pub fn is_unsupported(&self) -> bool {
        match self {
            Ty::Unsupported => true,
            Ty::List(t) | Ty::Result(t) => t.is_unsupported(),
            Ty::Tuple(ts) => ts.iter().any(Ty::is_unsupported),
            Ty::Closure(s) => s.ret.is_unsupported() || s.params.iter().any(Ty::is_unsupported),
            _ => false,
        }
    }

    /// `true` se é um escalar numérico/booleano (cabe num registo LLVM directo).
    pub fn is_scalar(&self) -> bool {
        matches!(self, Ty::I64 | Ty::F64 | Ty::Bool)
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::I64 => write!(f, "i64"),
            Ty::F64 => write!(f, "f64"),
            Ty::Bool => write!(f, "bool"),
            Ty::Unit => write!(f, "unit"),
            Ty::Str => write!(f, "str"),
            Ty::Bytes => write!(f, "bytes"),
            Ty::List(t) => write!(f, "list<{t}>"),
            Ty::Tuple(ts) => {
                let parts: Vec<String> = ts.iter().map(ToString::to_string).collect();
                write!(f, "({})", parts.join(", "))
            }
            Ty::Struct(i) => write!(f, "struct#{i}"),
            Ty::Enum(i) => write!(f, "enum#{i}"),
            Ty::Closure(s) => {
                let ps: Vec<String> = s.params.iter().map(ToString::to_string).collect();
                write!(f, "fn({}) -> {}", ps.join(", "), s.ret)
            }
            Ty::Result(t) => write!(f, "Result<{t}>"),
            Ty::Dynamic => write!(f, "dynamic"),
            Ty::Unsupported => write!(f, "unsupported"),
        }
    }
}

/// Um valor SSA = o índice da instrução que o produz, na função.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ValueId(pub u32);

/// Um local (slot de memória estilo `alloca`) = o índice no registo de locais da função.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalId(pub u32);

/// Um basic block = o índice no `blocks` da função.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

/// Operadores aritméticos da MIR (sobre `I64` ou `F64`, conforme a `Ty` da instrução).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
}

/// Operadores de comparação (produzem sempre `Bool`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
}

/// Operadores unários.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    /// Negação aritmética (`-x`) — sobre `I64`/`F64`.
    Neg,
    /// Negação lógica (`!x`) — sobre `Bool`.
    Not,
}

/// Uma instrução SSA. Cada uma produz **um** valor (o `ValueId` = índice na função),
/// com o tipo dado por `result_ty`.
#[derive(Debug, Clone, PartialEq)]
pub enum Inst {
    /// Constante inteira (`I64`).
    ConstInt(i64),
    /// Constante de vírgula flutuante (`F64`).
    ConstFloat(f64),
    /// Constante booleana (`Bool`).
    ConstBool(bool),
    /// Aritmética binária: `op lhs, rhs`, com tipo de resultado `ty` (`I64` ou `F64`).
    /// Ambos os operandos têm de ser `ty` (a coerção já foi feita por `IntToFloat`).
    Binary {
        op: BinOp,
        ty: Ty,
        lhs: ValueId,
        rhs: ValueId,
    },
    /// Comparação: `op lhs, rhs` → `Bool`. `operand_ty` é o tipo dos operandos
    /// (`I64` ou `F64`), iguais entre si.
    Cmp {
        op: CmpOp,
        operand_ty: Ty,
        lhs: ValueId,
        rhs: ValueId,
    },
    // Nota: `&&`/`||` NÃO têm instrução própria — curto-circuitam, baixados para um
    // diamante de CFG (`CondBr` + blocos + `Load` na junção) por `lower_logical`.
    /// Operação unária, com tipo de resultado `ty`.
    Unary { op: UnOp, ty: Ty, val: ValueId },
    /// Coerção int→float (`sitofp`): consome um `I64`, produz um `F64`. A coerção
    /// int×float do AEP-5 vive aqui (no *lowering*), não no codegen.
    IntToFloat(ValueId),
    /// Lê o valor actual de um local (`load`). O tipo é o tipo declarado do local.
    Load(LocalId),
    /// Escreve um valor num local (`store`). NÃO produz um `ValueId` (é um efeito);
    /// na lista de instruções do bloco, o seu `inst_id` é um sentinela inutilizado.
    Store { local: LocalId, val: ValueId },
    /// Chamada a uma função de topo (`func_idx`) ou método (resolvido por nome no
    /// *lowering*), com os argumentos já tipados. `ret_ty` é o tipo de retorno.
    Call {
        func: u32,
        args: Vec<ValueId>,
        ret_ty: Ty,
    },
    /// Constrói um struct (`struct_idx`) a partir dos valores dos campos, por ordem.
    StructMake { struct_idx: u32, fields: Vec<ValueId> },
    /// Lê o campo `field_idx` de um struct (`base`), com tipo `field_ty`.
    StructGet {
        base: ValueId,
        field_idx: u32,
        field_ty: Ty,
    },
    /// Escreve `val` no campo `field_idx` de um struct (`base`). Structs têm semântica
    /// de referência (como o `Rc` do interpretador / o ponteiro do JIT), por isso isto
    /// muta o struct partilhado in-place. NÃO produz `ValueId` (é um efeito); o seu
    /// `inst_id` é um sentinela inutilizado (como o `Store`).
    StructSet {
        base: ValueId,
        field_idx: u32,
        field_ty: Ty,
        val: ValueId,
    },
    /// Constrói um tuplo a partir dos valores dos elementos, por ordem (tipo `Tuple`).
    TupleMake { elems: Vec<ValueId> },
    /// Extrai o elemento `index` de um tuplo (`base`), com tipo `elem_ty`.
    TupleExtract {
        base: ValueId,
        index: usize,
        elem_ty: Ty,
    },
    // ── Strings + print (AEP-0019 Fase 4) ───────────────────────────────────────
    /// Constante string (literal): os bytes UTF-8. Produz uma `AyStr` refcontada (tipo
    /// `Str`) via `ayize_rt_str_from` no codegen.
    StrConst(Vec<u8>),
    /// O literal `b"..."`. Temporário-dono, como `StrConst`. Tipo `Bytes`.
    BytesConst(Vec<u8>),
    /// `b.len()`. Tipo `I64`; não falha.
    BytesLen { bytes: ValueId },
    /// `b[i]`: o byte, com negativos a contar do fim; E0502 fora dos limites. Tipo `I64`.
    BytesGet { bytes: ValueId, index: ValueId },
    /// `b[start..end]` / `b[start..=end]`: uma fatia que partilha o buffer (temporário-dono); E0502
    /// fora dos limites. Tipo `Bytes`.
    BytesSlice { bytes: ValueId, start: ValueId, end: ValueId, inclusive: bool },
    /// `a + b` entre strings → concatenação (`Str`), via `ayize_rt_str_concat`.
    StrConcat { lhs: ValueId, rhs: ValueId },
    /// `a == b` / `a != b` entre strings → `Bool`, via `ayize_rt_str_eq` (com negação se
    /// `negate`). Igualdade byte-a-byte, como o interpretador.
    StrEq {
        lhs: ValueId,
        rhs: ValueId,
        negate: bool,
    },
    /// Converte um escalar (`I64`/`F64`/`Bool`) para uma `AyStr` nova (`Str`), formatada
    /// EXACTAMENTE como o `Display` do interpretador (`value::display`) — via
    /// `ayize_rt_{int,float,bool}_to_str`. É o que a interpolação (`"...${x}..."`) usa
    /// para a parte `${x}` quando `x` não é já uma string. `from_ty` é o tipo do operando
    /// (e escolhe a função de runtime); o resultado é sempre `Str` e é um temporário-dono
    /// (+1 → libertado no fim do bloco, como `StrConst`/`StrConcat`).
    ToStr { value: ValueId, from_ty: Ty },
    /// `print(value)` — imprime um valor escalar/string (Display, com `\n`), via
    /// `ayize_rt_print_{int,float,bool,str}`. NÃO produz valor SSA legível (é um
    /// efeito; o seu `inst_id` é um sentinela inutilizado, como o `Store`). `ty` é o
    /// tipo do argumento (`I64`/`F64`/`Bool`/`Str`).
    Print { value: ValueId, ty: Ty },
    // ── Listas escalares homogéneas imutáveis (AEP-0019 Fase 4) ──────────────────
    /// Literal de lista `[e1, e2, ...]` com TODOS os elementos do MESMO tipo escalar
    /// (`elem_ty` ∈ {I64, F64}). Aloca uma `AyList` (refcount +1) e guarda cada elemento
    /// por ordem (via `ayize_rt_list_new` + `ayize_rt_list_set_raw`). É um temporário-dono
    /// (libertado no fim do bloco, como `StrConst`). Tipo do resultado: `List(elem_ty)`.
    ListNew { elem_ty: Ty, elems: Vec<ValueId> },
    /// `list[index]` — leitura indexada, VERIFICADA por limites (negativos contam do fim,
    /// como o interpretador). Em OOB acende o flag de erro do runtime (como a div-por-zero)
    /// → fallback no JIT / erro no AOT (mesmo código que o interpretador, E0502). Produz um
    /// escalar de tipo `elem_ty`.
    ListGet {
        list: ValueId,
        index: ValueId,
        elem_ty: Ty,
    },
    /// `list.len()` → I64 (nº de elementos), via `ayize_rt_list_len`.
    ListLen { list: ValueId },
    /// `list.push(value)` — acrescenta `value` (escalar do tipo do elemento) ao FIM da lista
    /// MUTÁVEL, in-place (via `ayize_rt_list_push_raw`). É um efeito (não produz valor SSA
    /// legível); muta o handle partilhado, por isso todos os aliases vêem o crescimento.
    /// `elem_ty` ∈ {I64, F64} (escolhe o bitcast f64→bits). Espelha `xs.borrow_mut().push(v)`.
    ListPush {
        list: ValueId,
        value: ValueId,
        elem_ty: Ty,
    },
    /// `list[index] = value` — atribuição indexada VERIFICADA por limites (negativos contam
    /// do fim, como o interpretador). Em OOB acende o flag de erro (mesmo E0502 que o
    /// `ListGet`/o interpretador). É um efeito (não produz valor SSA legível); muta o buffer
    /// partilhado in-place. `elem_ty` ∈ {I64, F64}. Espelha `xs.borrow_mut()[i] = v`.
    ListSet {
        list: ValueId,
        index: ValueId,
        value: ValueId,
        elem_ty: Ty,
    },
    // ── Valores DINÂMICOS *tagged* `AyValue` (AEP-0019 Fase 4) ───────────────────────
    /// Embrulha um valor tipado (`from_ty` ∈ {I64,F64,Bool,Str,List,…}) num `AyValue`
    /// (tipo `Dynamic`), via `ayize_rt_box_*`. Boxar um Str/List RETÉM-no. É um temporário-
    /// dono (libertado por `val_release` no fim do bloco, como `StrConst`).
    Box { value: ValueId, from_ty: Ty },
    /// O valor dinâmico `nil` (`AyValue` Nil), via `ayize_rt_box_nil`. Temporário sem heap (no-op no
    /// release). Usado quando uma função `Dynamic` cai fora sem `return` (devolve `nil`, como o interp).
    BoxNil,
    /// Desembrulha um `AyValue` (`value`, tipo `Dynamic`) para o tipo tipado `to_ty`,
    /// VERIFICADO em runtime (tag errado → E0510 via flag). Via `ayize_rt_unbox_*`.
    Unbox { value: ValueId, to_ty: Ty },
    /// Aritmética binária dinâmica (`ayize_rt_dyn_{add,sub,…}`) — ambos os operandos são
    /// `AyValue`; resultado `AyValue`. Coerção/erros idênticos ao `apply_binop` do interp.
    DynBinary { op: BinOp, lhs: ValueId, rhs: ValueId },
    /// Comparação dinâmica (`ayize_rt_dyn_{eq,ne,lt,le,gt,ge}`) — operandos `AyValue`;
    /// resultado `Bool` (i8→i1 no codegen). `==`/`!=` estruturais; ordem só numérica.
    DynCmp { op: CmpOp, lhs: ValueId, rhs: ValueId },
    /// Unária dinâmica: `Neg` (`ayize_rt_dyn_neg`, `AyValue`→`AyValue`) ou `Not`
    /// (`ayize_rt_dyn_not`, idem). Resultado `AyValue`.
    DynUnary { op: UnOp, val: ValueId },
    /// `print(v)` de um `AyValue` (`ayize_rt_dyn_print`) — efeito (Display, com `\n`).
    DynPrint { value: ValueId },
    /// Veracidade de um `AyValue` para uma condição (`ayize_rt_dyn_truthy`, `AyValue`→`Bool`).
    /// A Ayize é estrita: não-bool → erro (E0505) via flag.
    DynTruthy { value: ValueId },
    /// `${v}` / conversão de um `AyValue` para `Str` (`ayize_rt_dyn_to_str`). Temporário-dono.
    DynToStr { value: ValueId },
    /// Literal de lista HETEROGÉNEA `[1, "a", true]` → uma `List(Dynamic)` de `AyValue`
    /// (`ayize_rt_dyn_list_new` + `_init`). Cada `elem` é já um `AyValue` (boxado no lowering).
    /// Temporário-dono (libertado no fim do bloco; o release recursivo liberta os payloads).
    DynListNew { elems: Vec<ValueId> },
    /// `list[index]` numa `List(Dynamic)` — leitura VERIFICADA por limites; resultado `AyValue`.
    DynListGet { list: ValueId, index: ValueId },
    /// `list.len()` numa `List(Dynamic)` → I64 (`ayize_rt_dyn_list_len`).
    DynListLen { list: ValueId },
    /// `list.push(v)` numa `List(Dynamic)` — efeito; `v` é um `AyValue` (retido pela lista).
    DynListPush { list: ValueId, value: ValueId },
    /// `list.pop()` numa `List(Dynamic)` — remove e devolve o último elemento (`Dynamic`), ou `Nil`
    /// se vazia. Efeito + valor (`ayize_rt_dyn_list_pop`; a posse do +1 transfere para o resultado).
    DynListPop { list: ValueId },
    /// `list[index] = v` numa `List(Dynamic)` — efeito VERIFICADO; liberta o antigo, retém o novo.
    DynListSet { list: ValueId, index: ValueId, value: ValueId },
    // ── Result (Ok/Err) + `?` (AEP-0019 Fase 4) ─────────────────────────────────────
    /// `Ok(e)` — constrói um Result `Ok` cujo payload é o `AyValue` `value` (`Ty::Dynamic`).
    /// O resultado é um `AyValue` com tag `Result` (`Ty::Dynamic`), via `ayize_rt_result_ok` —
    /// um valor dinâmico de primeira classe (pode viver em listas, ser devolvido, etc.).
    /// Temporário-dono (libertado no fim do bloco; o release recursivo solta o payload).
    ResultOk { value: ValueId },
    /// `Err(e)` — como `ResultOk` mas constrói um `Err` (via `ayize_rt_result_err`).
    ResultErr { value: ValueId },
    /// `r.is_ok()`/`is_ok(r)` → `Bool` (`ayize_rt_result_is_ok`; i8→i1 no codegen). `r` é um
    /// `AyValue` Result (`Ty::Dynamic`); tag errado (não-Result) acende E0510 (→ fallback/abort).
    ResultIsOk { value: ValueId },
    // ── Mapas e conjuntos (AEP-0019 Fase 4) ─────────────────────────────────────────
    /// Literal de mapa `{k: v, ...}` → um `AyValue` com tag Map (`Ty::Dynamic`). Cada par é
    /// `(chave Str, valor Dynamic)` — a chave é uma `Str`, o valor já boxado para `AyValue` no
    /// lowering. Constrói via `ayize_rt_map_new` + `ayize_rt_map_insert` (ordem de inserção,
    /// chave-repetida atualiza no lugar). Temporário-dono (libertado no fim do bloco).
    MapNew { pairs: Vec<(ValueId, ValueId)> },
    /// `m[k]` — leitura por chave VERIFICADA (chave em falta → E0553, como o interpretador).
    /// `key` é uma `Str`; resultado `AyValue` (`Ty::Dynamic`), temporário-dono. Via `ayize_rt_map_get`.
    MapGet { map: ValueId, key: ValueId },
    /// `m.get(k)` — leitura SUAVE: valor ou `nil` (sem erro). Resultado `Dynamic`, dono. `ayize_rt_map_get_or_nil`.
    MapGetOrNil { map: ValueId, key: ValueId },
    /// `m[k] = v` — inserção/atualização (efeito). `key` Str, `value` Dynamic. `ayize_rt_map_insert`.
    MapInsert { map: ValueId, key: ValueId, value: ValueId },
    /// `m.len()` → I64. `ayize_rt_map_len`.
    MapLen { map: ValueId },
    /// `m.contains(k)`/`m.has(k)` → Bool. `key` Str. `ayize_rt_map_contains`.
    MapContains { map: ValueId, key: ValueId },
    /// `m.remove(k)` → o valor removido ou `nil` (Dynamic, dono). `ayize_rt_map_remove`.
    MapRemove { map: ValueId, key: ValueId },
    /// `m.keys()`/`m.values()` → `List(Dynamic)` (dono). `which`: keys se `true`, senão values.
    MapKeysValues { map: ValueId, keys: bool },
    /// A chave `index` do mapa como `AyValue` Str (dono) — usada pela iteração `for k in m`.
    /// `ayize_rt_map_key_at`.
    MapKeyAt { map: ValueId, index: ValueId },
    /// Literal de conjunto `set{...}` → um `AyValue` com tag Set (`Ty::Dynamic`). Cada elemento já
    /// boxado para `AyValue`. `ayize_rt_set_new` + `ayize_rt_set_add` (dedup por igualdade, ordem).
    SetNew { elems: Vec<ValueId> },
    /// `s.len()` → I64. `ayize_rt_set_len`.
    SetLen { set: ValueId },
    /// `s.add(x)` → Bool (1=inserido). `value` Dynamic. `ayize_rt_set_add`.
    SetAdd { set: ValueId, value: ValueId },
    /// `s.contains(x)` → Bool. `ayize_rt_set_contains`.
    SetContains { set: ValueId, value: ValueId },
    /// `s.remove(x)` → Bool. `ayize_rt_set_remove`.
    SetRemove { set: ValueId, value: ValueId },
    /// `s.union/inter/diff(o)` → um NOVO conjunto (Dynamic, dono). `op`: 0=union,1=inter,2=diff.
    SetBinOp { set: ValueId, other: ValueId, op: u8 },
    /// `s.to_list()` → `List(Dynamic)` (dono). `ayize_rt_set_to_list`.
    SetToList { set: ValueId },
    /// O elemento `index` do conjunto como `AyValue` (dono) — usado pela iteração `for x in s`.
    SetElemAt { set: ValueId, index: ValueId },
    /// O `AyValue` interior de um Result (o `v` em `Ok(v)`/`Err(v)`), via `ayize_rt_result_payload`.
    /// É um temporário-DONO: o codegen RETÉM o interior (+1) para que sobreviva para lá da vida do
    /// Result (libertado no fim do bloco). Resultado `Ty::Dynamic`. Usado por `?` (desempacotar o
    /// Ok), `r.unwrap_or(d)` e o `match Ok(x)/Err(e)`. `r` é um Result (tag errado → E0510).
    ResultPayload { value: ValueId },
    // ── Enums (tipos-soma) + match (AEP-0019 Fase 4) ─────────────────────────────────
    /// Construção de uma variante de enum (`Circle(2.0)`, `Empty`) → um `AyValue` com tag Enum
    /// (`Ty::Dynamic`). `type_id`/`variant_id` identificam o enum/variante (índices nos registos
    /// da MIR). `args` são os campos JÁ boxados para `AyValue` (no lowering). Constrói via
    /// `ayize_rt_enum_new` + `ayize_rt_enum_set_field` por campo. Temporário-dono (libertado no
    /// fim do bloco; o release recursivo solta os payloads). Espelha `Value::Enum{..}` do interp.
    EnumNew { type_id: u32, variant_id: u32, args: Vec<ValueId> },
    /// O `variant_id` (I64) de um valor de enum (`value`, um `AyValue` Enum/`Ty::Dynamic`) — para o
    /// `match` despachar por variante num switch. Via `ayize_rt_enum_variant`; tag errado → E0510.
    EnumVariant { value: ValueId },
    /// O campo `index` do payload de um enum como `AyValue` (`Ty::Dynamic`), via `ayize_rt_enum_field`.
    /// É um temporário-DONO: o runtime RETÉM o campo (+1) para sobreviver para lá da vida do enum
    /// (libertado no fim do bloco). Usado pelo `match` para ligar os campos da variante às variáveis.
    EnumField { value: ValueId, index: u32 },
    // ── Acesso a campos num valor DINÂMICO (AEP-0019 Fase 4) ──────────────────────────────
    /// `base.field` quando `base` é estaticamente `Ty::Dynamic` (ex.: uma variável capturada numa
    /// closure, ou um struct que flui como valor dinâmico). Procura o campo POR NOME no registo do
    /// tipo do struct em runtime (`ayize_rt_dyn_field`), devolvendo o `AyValue` do campo RETIDO
    /// (`Ty::Dynamic`, temporário-dono — libertado no fim do bloco). Não-struct → E0540; campo
    /// inexistente → E0541 (os MESMOS códigos do interpretador). Espelha `Expr::Field` do interp
    /// quando o tipo estático não é um struct conhecido. O caminho rápido tipado (`StructGet`)
    /// continua a tratar os casos em que `base` é estaticamente um struct conhecido.
    DynField { base: ValueId, name: String },
    /// Boxa um struct de CAMINHO RÁPIDO (`struct_idx`, agregado escalar numa `alloca`) num `AyValue`
    /// Struct refcontado (`AyStruct`), para poder fluir como `Dynamic` (ex.: ser capturado por uma
    /// closure). Aloca uma célula `AyStruct` (+1, dono), lê cada campo escalar do agregado, boxa-o e
    /// acrescenta-o por ordem. Temporário-dono (libertado no fim do bloco). Os structs de heap já SÃO
    /// `AyValue` → boxam-se directamente por `Box` (sem esta instrução). Espelha o `Rc::clone` do
    /// interpretador (o struct passa a um valor dinâmico de primeira classe).
    StructBoxDyn { struct_idx: u32, base: ValueId },
    /// `base.field = val` quando `base` é estaticamente `Ty::Dynamic`. Muta a célula partilhada
    /// in-place por NOME (`ayize_rt_dyn_set_field`): liberta o antigo, retém o novo. `val` é já um
    /// `AyValue` (boxado no lowering). É um efeito (não produz `ValueId` legível, como `StructSet`).
    /// Não-struct → E0540; campo inexistente → E0541.
    DynSetField { base: ValueId, name: String, val: ValueId },
    /// `let (a, b) = base` quando `base` é estaticamente `Ty::Dynamic` (ex.: o resultado de um
    /// método/função da stdlib que devolve um tuplo — `TcpListener.accept`→`(stream, peer)`,
    /// `UdpSocket.recv`→`(bytes, from)`). Extrai o elemento `index` do tuplo dinâmico em runtime
    /// (`ayize_rt_tuple_get`), devolvendo o `AyValue` RETIDO (`Ty::Dynamic`, temporário-dono —
    /// libertado no fim do bloco). Não-tuplo / índice fora de alcance (aridade errada) → E0510 (o
    /// flag de erro) → o native cai no interpretador (JIT) / aborta limpo (AOT) — nunca resultado
    /// errado. Espelha o `Stmt::LetPat` do interpretador quando o tipo estático não é um tuplo
    /// conhecido (o caminho rápido tipado `TupleExtract` trata os tuplos escalares conhecidos).
    DynTupleGet { base: ValueId, index: usize },
    // ── Closures (funções anónimas com captura) + chamadas de ordem superior (AEP-0019 Fase 4) ──
    /// Constrói uma closure (`fn(x) => ...`) → um `AyValue` com tag Closure (`Ty::Dynamic`).
    /// `lifted_fn` é o índice (em `MirProgram.functions`) da função ICADA (lambda-lifted) que
    /// contém o corpo da lambda. `captures` são os valores ACTUAIS das variáveis livres, JÁ boxados
    /// para `AyValue` (no lowering), na ordem da análise de capturas — *snapshot* por valor no
    /// momento da criação. Constrói via `ayize_rt_closure_new` + `ayize_rt_closure_set_capture` por
    /// captura. Temporário-dono (libertado no fim do bloco; o release recursivo solta as capturas).
    ClosureNew { lifted_fn: u32, captures: Vec<ValueId> },
    /// Lê a captura `index` do ambiente da função ICADA actual (`ayize_rt_closure_capture` sobre o
    /// parâmetro-env implícito). Resultado `AyValue` (`Ty::Dynamic`) — *borrow*, não retém. Só é
    /// emitida no prólogo de uma função içada, para inicializar os locais das variáveis livres.
    Capture { index: u32 },
    /// Chamada de uma closure por VALOR (chamada de ordem superior): `f(args...)` onde `f` é um
    /// `AyValue` Closure (`Ty::Dynamic`). Carrega o `fn_ptr` + o env da célula e chama
    /// `fn_ptr(env, args...)` (chamada indirecta). Os `args` são já `AyValue` (boxados no lowering);
    /// o resultado é `AyValue` (`Ty::Dynamic`). Tag errado (não-Closure) / aridade errada → erro de
    /// runtime (flag → fallback/abort), como o interpretador (E0530/E0581). Temporário-dono.
    ClosureCall { callee: ValueId, args: Vec<ValueId> },
    // ── Chamadas à stdlib pela ponte de marshalling (AEP-0022 Fase 1) ──────────────────────────
    /// `module.func(args)` para um `module` IMPORTADO e VALOR-PURO (allow-list de
    /// `stdlib_allow`) — ex.: `math.sqrt(x)`, `json.parse(s)`. Os `args` são já `AyValue`
    /// (boxados no lowering). O codegen empacota-os num array na pilha e chama
    /// `ayize_rt_call(module_ptr, mlen, func_ptr, flen, args_ptr, nargs) -> AyValue`, que
    /// reencaminha pelo MESMO despacho do interpretador (`load_module`/`NativeFn`). O resultado é
    /// um `AyValue` (`Ty::Dynamic`, temporário-dono — libertado no fim do bloco). Um `Err` da
    /// stdlib acende o flag de erro (→ fallback/abort, com o código `E05xx` exacto). Uma chamada
    /// que NÃO está na allow-list NÃO usa esta instrução — fica `Unsupported` (fallback honesto).
    StdCall { module: String, func: String, args: Vec<ValueId> },
    /// `recv.method(args)` despachado pela ponte (`ayize_rt_method`). FASE 1: reservado para os
    /// métodos de `Object` (Fase 2); o lowering ainda NÃO o emite (métodos de valor são instruções
    /// nativas dedicadas). Definido para fechar a ABI/codegen sem mexer no `enum` na Fase 2. `recv`
    /// e `args` são `AyValue`; o resultado é `AyValue` (`Ty::Dynamic`).
    StdMethod { recv: ValueId, name: String, args: Vec<ValueId> },
    /// Converte uma lista ESCALAR (`List(I64)`/`List(F64)`) num `AyValue` lista DINÂMICA
    /// (`Ty::Dynamic`), boxando cada slot conforme `elem_is_float`. Necessária para passar uma
    /// lista escalar a uma `StdCall` (a ponte marshala listas *tagged*; uma escalar não guarda o
    /// tipo do elemento por-slot). Codegen: `ayize_rt_scalar_list_to_dyn` + `ayize_rt_box_list`.
    /// Temporário-dono (`AyValue`, libertado no fim do bloco).
    ScalarListToDyn { list: ValueId, elem_is_float: bool },
    /// Acende o flag de erro E0547 (`ayize_rt_match_fail`) — usado no ramo `default` de um
    /// `match-expr` de enum EXAUSTIVO sem `_` (provavelmente inalcançável; garante a mesma
    /// semântica do interpretador se um valor inesperado lá chegar). Efeito (sem valor SSA legível).
    MatchFail,
    /// Um nó **genuinamente não suportado** — qualquer construto fora do subset (incl. dinâmico
    /// não suportado, ex.: struct/closure como payload, chamada a stdlib). Carrega a `Ty`
    /// `Unsupported`; a sua presença marca a função como fallback ao interpretador.
    Unsupported,
}

/// O terminador de um basic block — o controlo de fluxo de saída.
#[derive(Debug, Clone, PartialEq)]
pub enum Terminator {
    /// Salto incondicional.
    Br(BlockId),
    /// Salto condicional: `cond` (um `Bool`) → `then` ou `els`.
    CondBr {
        cond: ValueId,
        then_blk: BlockId,
        else_blk: BlockId,
    },
    /// Despacho por valor inteiro (`match` sobre `int`): cada `(valor, bloco)`; se
    /// nenhum casar, `default`.
    Switch {
        scrutinee: ValueId,
        cases: Vec<(i64, BlockId)>,
        default: BlockId,
    },
    /// Retorno da função, com valor opcional.
    Ret(Option<ValueId>),
    /// A função chama-se a si própria em posição de cauda (AEP-0059): larga as variáveis locais, fica com
    /// `args` como parâmetros e volta ao início.
    Again { args: Vec<ValueId> },
    /// Chama outra função em posição de cauda, que toma o lugar desta. `owes`: o retorno anotado do lambda
    /// que sai, que fica por conferir a quem devolver.
    TailCall { func: u32, args: Vec<ValueId>, owes: Option<Ty> },
    /// O mesmo com uma closure.
    TailClosure { callee: ValueId, args: Vec<ValueId>, owes: Option<Ty> },
    /// Bloco sem terminador definido ainda (estado intermédio do *lowering*); um
    /// `verify` rejeita-o se sobreviver.
    Unset,
}

/// Um basic block: instruções em SSA + um terminador.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub insts: Vec<Inst>,
    /// Os `ValueId` que cada instrução deste bloco produziu, na ordem de emissão.
    /// (Os `ValueId` são globais à função; este vector liga-os ao bloco.)
    pub inst_ids: Vec<ValueId>,
    pub term: Terminator,
}

impl Block {
    fn new() -> Self {
        Block {
            insts: Vec::new(),
            inst_ids: Vec::new(),
            term: Terminator::Unset,
        }
    }
}

/// Um local da função: o tipo do slot de memória + o nome-fonte (para debug/dump).
#[derive(Debug, Clone, PartialEq)]
pub struct Local {
    pub ty: Ty,
    pub name: String,
}

/// Uma função em MIR: parâmetros tipados, tipo de retorno, locais e o CFG (blocks).
#[derive(Debug, Clone, PartialEq)]
pub struct MirFunction {
    pub name: String,
    pub params: Vec<Ty>,
    pub ret: Ty,
    pub locals: Vec<Local>,
    pub blocks: Vec<Block>,
    /// O tipo de cada `ValueId` produzido (indexado por `ValueId.0`).
    pub value_types: Vec<Ty>,
    /// O bloco de entrada (sempre `BlockId(0)`, mas explícito).
    pub entry: BlockId,
    /// `Some(n)` se esta é uma função ICADA de uma lambda (lambda-lifted) com `n` capturas. O
    /// codegen dá-lhe a assinatura especial das closures: um parâmetro-env (`*AyClosure`) ANTES dos
    /// `params` (todos `Dynamic`), e o prólogo inicializa os locais das capturas via `Inst::Capture`.
    /// `None` para funções de topo/métodos normais. Não chamável por `Inst::Call` (só `ClosureCall`).
    pub lifted_captures: Option<u32>,
    /// Numa `fn` local, o local que guarda a própria.
    pub me: Option<LocalId>,
    /// Onde está no texto (bytes) a instrução de cada chamada.
    pub call_at: Vec<(ValueId, usize)>,
    /// Se faz ou recebe chamadas em cauda de outra função: tem a convenção de chamada `tailcc`. Uma lambda
    /// nestas condições é também dona do env, porque quem a chamou pode já não existir.
    pub tail: bool,
    /// De onde vem o struct que devolve, se vive na pilha.
    pub returned: crate::returned::Returned,
    /// Onde esta função saiu do subset compilável, se saiu: o span (bytes) do statement mais
    /// interior que a envenenou, ou `(0, 0)` se foi a assinatura. Só serve o diagnóstico do
    /// `build --native` (AEP-0044, B5): dizer QUAL linha impede a compilação.
    pub unsupported_at: Option<(usize, usize)>,
}

impl MirFunction {
    /// Se recebe, num argumento a mais, os retornos por conferir das que lhe deram o lugar.
    pub fn takes_owed(&self) -> bool {
        self.tail && self.ret.is_dynamic()
    }

    /// `true` se a função contém algum nó `Unsupported` (ou tipo `Unsupported`) → fallback.
    /// É a decisão de fallback **única e localizada** que o `llvm.rs` vai consultar. Nós
    /// `Dynamic` (AyValue) NÃO contam — são suportados nativamente desde esta fatia.
    pub fn has_unsupported(&self) -> bool {
        if self.ret.is_unsupported() || self.params.iter().any(Ty::is_unsupported) {
            return true;
        }
        if self.locals.iter().any(|l| l.ty.is_unsupported()) {
            return true;
        }
        if self.value_types.iter().any(Ty::is_unsupported) {
            return true;
        }
        self.blocks
            .iter()
            .any(|b| b.insts.iter().any(|i| matches!(i, Inst::Unsupported)))
    }

    /// O tipo de um `ValueId`.
    pub fn type_of(&self, v: ValueId) -> &Ty {
        &self.value_types[v.0 as usize]
    }
}

/// Um struct registado na MIR: nome + os campos `(nome, tipo)` por ordem.
#[derive(Debug, Clone, PartialEq)]
pub struct MirStruct {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
    /// Tem de ir para o heap mesmo só com campos escalares: sobrevive ao frame ou à volta do ciclo que o cria, ou
    /// é mutado e partilhado com um valor dinâmico (ver `tail` e `escape`).
    pub boxed: bool,
}

impl MirStruct {
    /// `true` se ESTE struct precisa da representação de HEAP (`AyStruct` refcontado) em vez do
    /// caminho rápido (agregado escalar numa `alloca`): tem PELO MENOS um campo não-escalar
    /// (string/lista/mapa/conjunto/enum/closure/dinâmico). Um campo `Unsupported` NÃO entra aqui
    /// — esse continua a envenenar (não há representação para ele em nenhum caminho). Espelha a
    /// decisão do codegen (`StructMake`/`StructGet`/`StructSet`).
    pub fn is_heap(&self) -> bool {
        self.boxed || self.fields.iter().any(|(_, t)| !t.is_scalar() && !t.is_unsupported())
    }
}

/// Um enum (tipo-soma) registado na MIR: nome do tipo + as variantes por ordem de declaração.
/// O índice no `enums` do `MirProgram` é o `type_id`; o índice de uma variante neste vector é o
/// seu `variant_id` (ambos os ids usados pelo runtime — ver `AyEnum`). Espelha `EnumDecl` do AST.
#[derive(Debug, Clone, PartialEq)]
pub struct MirEnum {
    pub name: String,
    /// As variantes por ordem de declaração: `(nome, aridade)`. A aridade é o nº de campos
    /// (`Circle(float)` → 1, `Empty` → 0). Os tipos dos campos NÃO são guardados: os campos
    /// fluem sempre como `AyValue` (`Ty::Dynamic`), como o `Rc<Vec<Value>>` do interpretador.
    pub variants: Vec<(String, usize)>,
}

/// Um programa em MIR: o registo de structs + enums + as funções (topo + métodos).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MirProgram {
    pub structs: Vec<MirStruct>,
    /// O registo de enums (tipos-soma). O índice é o `type_id` usado pelo runtime/codegen.
    pub enums: Vec<MirEnum>,
    pub functions: Vec<MirFunction>,
    /// nome (função de topo ou `"Tipo.metodo"`) → índice em `functions`.
    pub func_idx: HashMap<String, u32>,
    /// Os `let` em que o tipo do lowering contradiz a side-table do typeck (AEP-0039 F4).
    /// Cada um envenena a sua função (fallback); os testes exigem a lista vazia.
    pub type_divergences: Vec<String>,
    /// Se há closures em ciclos de chamadas em cauda: todas passam a ter a convenção `tailcc`.
    pub tail_closures: bool,
    /// A primeira chamada em cauda que o nativo não consegue garantir.
    pub tail_refused: Option<TailRefused>,
}

/// Uma chamada em posição de cauda que gastaria pilha no nativo.
#[derive(Debug, Clone, PartialEq)]
pub struct TailRefused {
    /// A função que a faz.
    pub func: String,
    /// Onde está no texto, em bytes.
    pub at: usize,
    pub why: &'static str,
}

impl MirProgram {
    /// `true` se ALGUMA função do programa é não-compilável (tem `Unsupported`).
    pub fn has_unsupported(&self) -> bool {
        self.functions.iter().any(MirFunction::has_unsupported)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
//  Construtor (builder) — usado pelo lowering em `lower.rs`.
// ─────────────────────────────────────────────────────────────────────────────

/// Um construtor de `MirFunction`: emite instruções/blocos e gere os `ValueId`.
pub struct FnBuilder {
    pub name: String,
    pub params: Vec<Ty>,
    pub ret: Ty,
    pub locals: Vec<Local>,
    pub blocks: Vec<Block>,
    pub value_types: Vec<Ty>,
    /// O bloco onde as próximas instruções são emitidas.
    pub current: BlockId,
    /// `Some(n)` se esta função é uma lambda içada com `n` capturas (ver `MirFunction`).
    pub lifted_captures: Option<u32>,
    /// Ver `MirFunction`.
    pub me: Option<LocalId>,
    /// Ver `MirFunction`.
    pub call_at: Vec<(ValueId, usize)>,
}

impl FnBuilder {
    pub fn new(name: String, params: Vec<Ty>, ret: Ty) -> Self {
        let mut b = FnBuilder {
            name,
            params,
            ret,
            locals: Vec::new(),
            blocks: Vec::new(),
            value_types: Vec::new(),
            current: BlockId(0),
            lifted_captures: None,
            me: None,
            call_at: Vec::new(),
        };
        let entry = b.new_block();
        b.current = entry;
        b
    }

    /// Cria um novo basic block e devolve o seu id (não muda o bloco corrente).
    pub fn new_block(&mut self) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(Block::new());
        id
    }

    /// Passa a emitir no bloco `b`.
    pub fn switch_to(&mut self, b: BlockId) {
        self.current = b;
    }

    /// Declara um novo local (slot de memória) e devolve o seu id.
    pub fn new_local(&mut self, name: &str, ty: Ty) -> LocalId {
        let id = LocalId(self.locals.len() as u32);
        self.locals.push(Local {
            ty,
            name: name.to_string(),
        });
        id
    }

    /// Emite uma instrução no bloco corrente, registando o seu tipo, e devolve o `ValueId`.
    pub fn emit(&mut self, inst: Inst, ty: Ty) -> ValueId {
        let id = ValueId(self.value_types.len() as u32);
        self.value_types.push(ty);
        let blk = &mut self.blocks[self.current.0 as usize];
        blk.insts.push(inst);
        blk.inst_ids.push(id);
        id
    }

    /// Emite um `Store` (efeito; não produz valor SSA legível). Internamente regista
    /// um `ValueId` sentinela (tipo `Bool`, nunca lido) para manter `insts`/`inst_ids`
    /// alinhados; o `verify` trata o `Store` à parte (não verifica o tipo do sentinela).
    pub fn emit_store(&mut self, local: LocalId, val: ValueId) {
        self.emit(Inst::Store { local, val }, Ty::Bool);
    }

    /// Emite um `StructSet` (efeito; não produz valor SSA legível), com o mesmo truque
    /// do sentinela usado pelo `Store`.
    pub fn emit_struct_set(&mut self, base: ValueId, field_idx: u32, field_ty: Ty, val: ValueId) {
        self.emit(
            Inst::StructSet {
                base,
                field_idx,
                field_ty,
                val,
            },
            Ty::Bool,
        );
    }

    /// Emite um `DynSetField` (efeito; `obj.f = v` num base dinâmico), com o mesmo truque do
    /// sentinela usado pelo `Store`.
    pub fn emit_dyn_set_field(&mut self, base: ValueId, name: String, val: ValueId) {
        self.emit(Inst::DynSetField { base, name, val }, Ty::Bool);
    }

    /// Emite um `Print` (efeito; não produz valor SSA legível), com o mesmo truque do
    /// sentinela usado pelo `Store`.
    pub fn emit_print(&mut self, value: ValueId, ty: Ty) {
        self.emit(Inst::Print { value, ty }, Ty::Bool);
    }

    /// Emite um `ListSet` (efeito; `xs[i] = v`), com o mesmo truque do sentinela.
    pub fn emit_list_set(&mut self, list: ValueId, index: ValueId, value: ValueId, elem_ty: Ty) {
        self.emit(
            Inst::ListSet {
                list,
                index,
                value,
                elem_ty,
            },
            Ty::Bool,
        );
    }

    /// Emite um `DynListSet` (efeito; `xs[i] = v` dinâmico), com o mesmo truque do sentinela.
    pub fn emit_dyn_list_set(&mut self, list: ValueId, index: ValueId, value: ValueId) {
        self.emit(Inst::DynListSet { list, index, value }, Ty::Bool);
    }

    /// Emite um `MapInsert` (efeito; `m[k] = v`), com o mesmo truque do sentinela.
    pub fn emit_map_insert(&mut self, map: ValueId, key: ValueId, value: ValueId) {
        self.emit(Inst::MapInsert { map, key, value }, Ty::Bool);
    }

    /// Define o terminador do bloco corrente (se ainda for `Unset`).
    pub fn terminate(&mut self, t: Terminator) {
        let blk = &mut self.blocks[self.current.0 as usize];
        if matches!(blk.term, Terminator::Unset) {
            blk.term = t;
        }
    }

    /// `true` se o bloco corrente já tem terminador.
    pub fn is_terminated(&self) -> bool {
        !matches!(self.blocks[self.current.0 as usize].term, Terminator::Unset)
    }

    /// Finaliza a função.
    pub fn finish(self) -> MirFunction {
        MirFunction {
            name: self.name,
            params: self.params,
            ret: self.ret,
            locals: self.locals,
            blocks: self.blocks,
            value_types: self.value_types,
            entry: BlockId(0),
            lifted_captures: self.lifted_captures,
            me: self.me,
            call_at: self.call_at,
            tail: false,
            returned: Default::default(),
            unsupported_at: None,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
//  Verificador — type-check da MIR.
// ─────────────────────────────────────────────────────────────────────────────

/// Verifica a MIR: tipos dos operandos coerentes com a instrução, terminadores a
/// referir blocos válidos, e o tipo de retorno a bater com a função. Não verifica
/// funções marcadas `Dynamic` para além do mínimo estrutural (são fallback).
pub fn verify(program: &MirProgram) -> Result<(), String> {
    for f in &program.functions {
        verify_fn(program, f).map_err(|e| format!("function `{}`: {e}", f.name))?;
    }
    Ok(())
}

fn verify_fn(program: &MirProgram, f: &MirFunction) -> Result<(), String> {
    // Funções não-compiláveis (contêm `Unsupported`) são fallback ao interpretador — só
    // exigimos integridade estrutural mínima (cada bloco tem terminador), não o
    // type-check completo (os seus tipos podem estar incoerentes por desenho).
    if f.has_unsupported() {
        for (bi, block) in f.blocks.iter().enumerate() {
            if matches!(block.term, Terminator::Unset) {
                return Err(format!("block #{bi} has no terminator"));
            }
        }
        return Ok(());
    }
    let nblocks = f.blocks.len() as u32;
    let nvals = f.value_types.len() as u32;
    let check_val = |v: ValueId| -> Result<(), String> {
        if v.0 >= nvals {
            return Err(format!("reference to undefined value %{}", v.0));
        }
        Ok(())
    };
    let check_blk = |b: BlockId| -> Result<(), String> {
        if b.0 >= nblocks {
            return Err(format!("reference to undefined block #{}", b.0));
        }
        Ok(())
    };
    let ty_of = |v: ValueId| -> &Ty { &f.value_types[v.0 as usize] };

    for (bi, block) in f.blocks.iter().enumerate() {
        if block.insts.len() != block.inst_ids.len() {
            return Err(format!("block #{bi}: insts/inst_ids length mismatch"));
        }
        for (inst, &id) in block.insts.iter().zip(&block.inst_ids) {
            check_val(id)?;
            match inst {
                Inst::ConstInt(_) => req(ty_of(id), &Ty::I64, "ConstInt")?,
                Inst::ConstFloat(_) => req(ty_of(id), &Ty::F64, "ConstFloat")?,
                Inst::ConstBool(_) => req(ty_of(id), &Ty::Bool, "ConstBool")?,
                Inst::Binary { ty, lhs, rhs, .. } => {
                    check_val(*lhs)?;
                    check_val(*rhs)?;
                    if !matches!(ty, Ty::I64 | Ty::F64) {
                        return Err(format!("Binary result type must be i64/f64, got {ty}"));
                    }
                    req(ty_of(*lhs), ty, "Binary lhs")?;
                    req(ty_of(*rhs), ty, "Binary rhs")?;
                    req(ty_of(id), ty, "Binary result")?;
                }
                Inst::Cmp {
                    operand_ty, lhs, rhs, ..
                } => {
                    check_val(*lhs)?;
                    check_val(*rhs)?;
                    req(ty_of(*lhs), operand_ty, "Cmp lhs")?;
                    req(ty_of(*rhs), operand_ty, "Cmp rhs")?;
                    req(ty_of(id), &Ty::Bool, "Cmp result")?;
                }
                Inst::Unary { op, ty, val } => {
                    check_val(*val)?;
                    match op {
                        UnOp::Neg => {
                            if !matches!(ty, Ty::I64 | Ty::F64) {
                                return Err(format!("Neg type must be i64/f64, got {ty}"));
                            }
                        }
                        UnOp::Not => req(ty, &Ty::Bool, "Not type")?,
                    }
                    req(ty_of(*val), ty, "Unary operand")?;
                    req(ty_of(id), ty, "Unary result")?;
                }
                Inst::IntToFloat(v) => {
                    check_val(*v)?;
                    req(ty_of(*v), &Ty::I64, "IntToFloat operand")?;
                    req(ty_of(id), &Ty::F64, "IntToFloat result")?;
                }
                Inst::Load(l) => {
                    let lty = f
                        .locals
                        .get(l.0 as usize)
                        .ok_or_else(|| format!("Load of undefined local ${}", l.0))?;
                    req(ty_of(id), &lty.ty, "Load result")?;
                }
                Inst::Store { local, val } => {
                    check_val(*val)?;
                    let lty = f
                        .locals
                        .get(local.0 as usize)
                        .ok_or_else(|| format!("Store to undefined local ${}", local.0))?;
                    req(ty_of(*val), &lty.ty, "Store value")?;
                    // o sentinela do Store não é verificado (nunca é lido).
                }
                Inst::Call { func, args, ret_ty } => {
                    let callee = program.functions.get(*func as usize).ok_or_else(|| {
                        format!("Call to undefined function index {func}")
                    })?;
                    if callee.params.len() != args.len() {
                        return Err(format!(
                            "Call to `{}`: expected {} args, got {}",
                            callee.name,
                            callee.params.len(),
                            args.len()
                        ));
                    }
                    for (a, p) in args.iter().zip(&callee.params) {
                        check_val(*a)?;
                        req(ty_of(*a), p, "Call argument")?;
                    }
                    req(ret_ty, &callee.ret, "Call return type")?;
                    req(ty_of(id), ret_ty, "Call result")?;
                }
                Inst::StructMake { struct_idx, fields } => {
                    let sd = program.structs.get(*struct_idx as usize).ok_or_else(|| {
                        format!("StructMake of undefined struct {struct_idx}")
                    })?;
                    if sd.fields.len() != fields.len() {
                        return Err(format!(
                            "StructMake `{}`: expected {} fields, got {}",
                            sd.name,
                            sd.fields.len(),
                            fields.len()
                        ));
                    }
                    let heap = sd.is_heap();
                    for (fv, (_, fty)) in fields.iter().zip(&sd.fields) {
                        check_val(*fv)?;
                        // caminho de HEAP: cada campo flui como `AyValue` (`Dynamic`) na célula;
                        // caminho RÁPIDO: o campo tem o tipo escalar declarado.
                        let want = if heap { &Ty::Dynamic } else { fty };
                        req(ty_of(*fv), want, "StructMake field")?;
                    }
                    req(ty_of(id), &Ty::Struct(*struct_idx), "StructMake result")?;
                }
                Inst::StructGet {
                    base,
                    field_idx,
                    field_ty,
                } => {
                    check_val(*base)?;
                    let Ty::Struct(si) = ty_of(*base) else {
                        return Err(format!("StructGet base must be a struct, got {}", ty_of(*base)));
                    };
                    let sd = &program.structs[*si as usize];
                    let (_, declared) = sd
                        .fields
                        .get(*field_idx as usize)
                        .ok_or_else(|| format!("StructGet field {field_idx} out of range"))?;
                    // caminho de HEAP: o slot é um `AyValue` → `StructGet` produz `Dynamic`
                    // (o lowering desboxa depois); caminho RÁPIDO: produz o tipo declarado.
                    let want = if sd.is_heap() { &Ty::Dynamic } else { declared };
                    req(field_ty, want, "StructGet field type")?;
                    req(ty_of(id), field_ty, "StructGet result")?;
                }
                Inst::StructSet {
                    base,
                    field_idx,
                    field_ty,
                    val,
                } => {
                    check_val(*base)?;
                    check_val(*val)?;
                    let Ty::Struct(si) = ty_of(*base) else {
                        return Err(format!(
                            "StructSet base must be a struct, got {}",
                            ty_of(*base)
                        ));
                    };
                    let sd = &program.structs[*si as usize];
                    let (_, declared) = sd
                        .fields
                        .get(*field_idx as usize)
                        .ok_or_else(|| format!("StructSet field {field_idx} out of range"))?;
                    // caminho de HEAP: o slot é um `AyValue` (`Dynamic`); caminho RÁPIDO: escalar.
                    let want = if sd.is_heap() { &Ty::Dynamic } else { declared };
                    req(field_ty, want, "StructSet field type")?;
                    req(ty_of(*val), field_ty, "StructSet value type")?;
                    // o sentinela do StructSet não é verificado (nunca é lido).
                }
                Inst::TupleMake { elems } => {
                    for e in elems {
                        check_val(*e)?;
                    }
                    let expect: Vec<Ty> = elems.iter().map(|e| ty_of(*e).clone()).collect();
                    req(ty_of(id), &Ty::Tuple(expect), "TupleMake result")?;
                }
                Inst::TupleExtract {
                    base,
                    index,
                    elem_ty,
                } => {
                    check_val(*base)?;
                    let Ty::Tuple(ts) = ty_of(*base) else {
                        return Err(format!("TupleExtract base must be a tuple, got {}", ty_of(*base)));
                    };
                    let declared = ts
                        .get(*index)
                        .ok_or_else(|| format!("TupleExtract index {index} out of range"))?;
                    req(elem_ty, declared, "TupleExtract elem type")?;
                    req(ty_of(id), elem_ty, "TupleExtract result")?;
                }
                Inst::StrConst(_) => req(ty_of(id), &Ty::Str, "StrConst")?,
                Inst::BytesConst(_) => req(ty_of(id), &Ty::Bytes, "BytesConst")?,
                Inst::BytesLen { bytes } => {
                    check_val(*bytes)?;
                    req(ty_of(*bytes), &Ty::Bytes, "BytesLen operand")?;
                    req(ty_of(id), &Ty::I64, "BytesLen result")?;
                }
                Inst::BytesGet { bytes, index } => {
                    check_val(*bytes)?;
                    check_val(*index)?;
                    req(ty_of(*bytes), &Ty::Bytes, "BytesGet base")?;
                    req(ty_of(*index), &Ty::I64, "BytesGet index")?;
                    req(ty_of(id), &Ty::I64, "BytesGet result")?;
                }
                Inst::BytesSlice { bytes, start, end, .. } => {
                    check_val(*bytes)?;
                    check_val(*start)?;
                    check_val(*end)?;
                    req(ty_of(*bytes), &Ty::Bytes, "BytesSlice base")?;
                    req(ty_of(*start), &Ty::I64, "BytesSlice start")?;
                    req(ty_of(*end), &Ty::I64, "BytesSlice end")?;
                    req(ty_of(id), &Ty::Bytes, "BytesSlice result")?;
                }
                Inst::StrConcat { lhs, rhs } => {
                    check_val(*lhs)?;
                    check_val(*rhs)?;
                    req(ty_of(*lhs), &Ty::Str, "StrConcat lhs")?;
                    req(ty_of(*rhs), &Ty::Str, "StrConcat rhs")?;
                    req(ty_of(id), &Ty::Str, "StrConcat result")?;
                }
                Inst::StrEq { lhs, rhs, .. } => {
                    check_val(*lhs)?;
                    check_val(*rhs)?;
                    req(ty_of(*lhs), &Ty::Str, "StrEq lhs")?;
                    req(ty_of(*rhs), &Ty::Str, "StrEq rhs")?;
                    req(ty_of(id), &Ty::Bool, "StrEq result")?;
                }
                Inst::ToStr { value, from_ty } => {
                    check_val(*value)?;
                    if !matches!(from_ty, Ty::I64 | Ty::F64 | Ty::Bool) {
                        return Err(format!("ToStr of unsupported type {from_ty}"));
                    }
                    req(ty_of(*value), from_ty, "ToStr value")?;
                    req(ty_of(id), &Ty::Str, "ToStr result")?;
                }
                Inst::Print { value, ty } => {
                    check_val(*value)?;
                    if !matches!(ty, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Str) {
                        return Err(format!("Print of unsupported type {ty}"));
                    }
                    req(ty_of(*value), ty, "Print value")?;
                    // o sentinela do Print não é verificado (nunca é lido).
                }
                Inst::ListNew { elem_ty, elems } => {
                    if !matches!(elem_ty, Ty::I64 | Ty::F64) {
                        return Err(format!("ListNew element type must be i64/f64, got {elem_ty}"));
                    }
                    for e in elems {
                        check_val(*e)?;
                        req(ty_of(*e), elem_ty, "ListNew element")?;
                    }
                    req(ty_of(id), &Ty::List(Box::new(elem_ty.clone())), "ListNew result")?;
                }
                Inst::ListGet {
                    list,
                    index,
                    elem_ty,
                } => {
                    check_val(*list)?;
                    check_val(*index)?;
                    let Ty::List(declared) = ty_of(*list) else {
                        return Err(format!("ListGet base must be a list, got {}", ty_of(*list)));
                    };
                    req(declared, elem_ty, "ListGet element type")?;
                    req(ty_of(*index), &Ty::I64, "ListGet index")?;
                    req(ty_of(id), elem_ty, "ListGet result")?;
                }
                Inst::ListLen { list } => {
                    check_val(*list)?;
                    if !matches!(ty_of(*list), Ty::List(_)) {
                        return Err(format!("ListLen base must be a list, got {}", ty_of(*list)));
                    }
                    req(ty_of(id), &Ty::I64, "ListLen result")?;
                }
                Inst::ListPush {
                    list,
                    value,
                    elem_ty,
                } => {
                    check_val(*list)?;
                    check_val(*value)?;
                    if !matches!(elem_ty, Ty::I64 | Ty::F64) {
                        return Err(format!("ListPush element type must be i64/f64, got {elem_ty}"));
                    }
                    let Ty::List(declared) = ty_of(*list) else {
                        return Err(format!("ListPush base must be a list, got {}", ty_of(*list)));
                    };
                    req(declared, elem_ty, "ListPush element type")?;
                    req(ty_of(*value), elem_ty, "ListPush value")?;
                }
                Inst::ListSet {
                    list,
                    index,
                    value,
                    elem_ty,
                } => {
                    check_val(*list)?;
                    check_val(*index)?;
                    check_val(*value)?;
                    if !matches!(elem_ty, Ty::I64 | Ty::F64) {
                        return Err(format!("ListSet element type must be i64/f64, got {elem_ty}"));
                    }
                    let Ty::List(declared) = ty_of(*list) else {
                        return Err(format!("ListSet base must be a list, got {}", ty_of(*list)));
                    };
                    req(declared, elem_ty, "ListSet element type")?;
                    req(ty_of(*index), &Ty::I64, "ListSet index")?;
                    req(ty_of(*value), elem_ty, "ListSet value")?;
                }
                Inst::Box { value, from_ty } => {
                    check_val(*value)?;
                    req(ty_of(*value), from_ty, "Box value")?;
                    req(ty_of(id), &Ty::Dynamic, "Box result")?;
                }
                Inst::BoxNil => req(ty_of(id), &Ty::Dynamic, "BoxNil result")?,
                Inst::Unbox { value, to_ty } => {
                    check_val(*value)?;
                    req(ty_of(*value), &Ty::Dynamic, "Unbox value")?;
                    req(ty_of(id), to_ty, "Unbox result")?;
                }
                Inst::DynBinary { lhs, rhs, .. } => {
                    check_val(*lhs)?;
                    check_val(*rhs)?;
                    req(ty_of(*lhs), &Ty::Dynamic, "DynBinary lhs")?;
                    req(ty_of(*rhs), &Ty::Dynamic, "DynBinary rhs")?;
                    req(ty_of(id), &Ty::Dynamic, "DynBinary result")?;
                }
                Inst::DynCmp { lhs, rhs, .. } => {
                    check_val(*lhs)?;
                    check_val(*rhs)?;
                    req(ty_of(*lhs), &Ty::Dynamic, "DynCmp lhs")?;
                    req(ty_of(*rhs), &Ty::Dynamic, "DynCmp rhs")?;
                    req(ty_of(id), &Ty::Bool, "DynCmp result")?;
                }
                Inst::DynUnary { val, .. } => {
                    check_val(*val)?;
                    req(ty_of(*val), &Ty::Dynamic, "DynUnary operand")?;
                    req(ty_of(id), &Ty::Dynamic, "DynUnary result")?;
                }
                Inst::DynPrint { value } => {
                    check_val(*value)?;
                    req(ty_of(*value), &Ty::Dynamic, "DynPrint value")?;
                    // sentinela do efeito não verificado.
                }
                Inst::DynTruthy { value } => {
                    check_val(*value)?;
                    req(ty_of(*value), &Ty::Dynamic, "DynTruthy value")?;
                    req(ty_of(id), &Ty::Bool, "DynTruthy result")?;
                }
                Inst::DynToStr { value } => {
                    check_val(*value)?;
                    req(ty_of(*value), &Ty::Dynamic, "DynToStr value")?;
                    req(ty_of(id), &Ty::Str, "DynToStr result")?;
                }
                Inst::DynListNew { elems } => {
                    for e in elems {
                        check_val(*e)?;
                        req(ty_of(*e), &Ty::Dynamic, "DynListNew element")?;
                    }
                    req(ty_of(id), &Ty::List(Box::new(Ty::Dynamic)), "DynListNew result")?;
                }
                Inst::DynListGet { list, index } => {
                    check_val(*list)?;
                    check_val(*index)?;
                    req(ty_of(*list), &Ty::List(Box::new(Ty::Dynamic)), "DynListGet base")?;
                    req(ty_of(*index), &Ty::I64, "DynListGet index")?;
                    req(ty_of(id), &Ty::Dynamic, "DynListGet result")?;
                }
                Inst::DynListLen { list } => {
                    check_val(*list)?;
                    req(ty_of(*list), &Ty::List(Box::new(Ty::Dynamic)), "DynListLen base")?;
                    req(ty_of(id), &Ty::I64, "DynListLen result")?;
                }
                Inst::DynListPush { list, value } => {
                    check_val(*list)?;
                    check_val(*value)?;
                    req(ty_of(*list), &Ty::List(Box::new(Ty::Dynamic)), "DynListPush base")?;
                    req(ty_of(*value), &Ty::Dynamic, "DynListPush value")?;
                }
                Inst::DynListPop { list } => {
                    check_val(*list)?;
                    req(ty_of(*list), &Ty::List(Box::new(Ty::Dynamic)), "DynListPop base")?;
                    req(ty_of(id), &Ty::Dynamic, "DynListPop result")?;
                }
                Inst::DynListSet { list, index, value } => {
                    check_val(*list)?;
                    check_val(*index)?;
                    check_val(*value)?;
                    req(ty_of(*list), &Ty::List(Box::new(Ty::Dynamic)), "DynListSet base")?;
                    req(ty_of(*index), &Ty::I64, "DynListSet index")?;
                    req(ty_of(*value), &Ty::Dynamic, "DynListSet value")?;
                }
                Inst::ResultOk { value } | Inst::ResultErr { value } => {
                    check_val(*value)?;
                    req(ty_of(*value), &Ty::Dynamic, "Result constructor payload")?;
                    req(ty_of(id), &Ty::Dynamic, "Result constructor result")?;
                }
                Inst::ResultIsOk { value } => {
                    check_val(*value)?;
                    req(ty_of(*value), &Ty::Dynamic, "ResultIsOk value")?;
                    req(ty_of(id), &Ty::Bool, "ResultIsOk result")?;
                }
                Inst::ResultPayload { value } => {
                    check_val(*value)?;
                    req(ty_of(*value), &Ty::Dynamic, "ResultPayload value")?;
                    req(ty_of(id), &Ty::Dynamic, "ResultPayload result")?;
                }
                Inst::MapNew { pairs } => {
                    for (k, v) in pairs {
                        check_val(*k)?;
                        check_val(*v)?;
                        req(ty_of(*k), &Ty::Str, "MapNew key")?;
                        req(ty_of(*v), &Ty::Dynamic, "MapNew value")?;
                    }
                    req(ty_of(id), &Ty::Dynamic, "MapNew result")?;
                }
                Inst::MapGet { map, key } | Inst::MapGetOrNil { map, key } => {
                    check_val(*map)?;
                    check_val(*key)?;
                    req(ty_of(*map), &Ty::Dynamic, "MapGet base")?;
                    req(ty_of(*key), &Ty::Str, "MapGet key")?;
                    req(ty_of(id), &Ty::Dynamic, "MapGet result")?;
                }
                Inst::MapInsert { map, key, value } => {
                    check_val(*map)?;
                    check_val(*key)?;
                    check_val(*value)?;
                    req(ty_of(*map), &Ty::Dynamic, "MapInsert base")?;
                    req(ty_of(*key), &Ty::Str, "MapInsert key")?;
                    req(ty_of(*value), &Ty::Dynamic, "MapInsert value")?;
                }
                Inst::MapLen { map } => {
                    check_val(*map)?;
                    req(ty_of(*map), &Ty::Dynamic, "MapLen base")?;
                    req(ty_of(id), &Ty::I64, "MapLen result")?;
                }
                Inst::MapContains { map, key } => {
                    check_val(*map)?;
                    check_val(*key)?;
                    req(ty_of(*map), &Ty::Dynamic, "MapContains base")?;
                    req(ty_of(*key), &Ty::Str, "MapContains key")?;
                    req(ty_of(id), &Ty::Bool, "MapContains result")?;
                }
                Inst::MapRemove { map, key } => {
                    check_val(*map)?;
                    check_val(*key)?;
                    req(ty_of(*map), &Ty::Dynamic, "MapRemove base")?;
                    req(ty_of(*key), &Ty::Str, "MapRemove key")?;
                    req(ty_of(id), &Ty::Dynamic, "MapRemove result")?;
                }
                Inst::MapKeysValues { map, .. } => {
                    check_val(*map)?;
                    req(ty_of(*map), &Ty::Dynamic, "MapKeysValues base")?;
                    req(ty_of(id), &Ty::List(Box::new(Ty::Dynamic)), "MapKeysValues result")?;
                }
                Inst::MapKeyAt { map, index } => {
                    check_val(*map)?;
                    check_val(*index)?;
                    req(ty_of(*map), &Ty::Dynamic, "MapKeyAt base")?;
                    req(ty_of(*index), &Ty::I64, "MapKeyAt index")?;
                    req(ty_of(id), &Ty::Dynamic, "MapKeyAt result")?;
                }
                Inst::SetNew { elems } => {
                    for e in elems {
                        check_val(*e)?;
                        req(ty_of(*e), &Ty::Dynamic, "SetNew element")?;
                    }
                    req(ty_of(id), &Ty::Dynamic, "SetNew result")?;
                }
                Inst::SetLen { set } => {
                    check_val(*set)?;
                    req(ty_of(*set), &Ty::Dynamic, "SetLen base")?;
                    req(ty_of(id), &Ty::I64, "SetLen result")?;
                }
                Inst::SetAdd { set, value }
                | Inst::SetContains { set, value }
                | Inst::SetRemove { set, value } => {
                    check_val(*set)?;
                    check_val(*value)?;
                    req(ty_of(*set), &Ty::Dynamic, "Set op base")?;
                    req(ty_of(*value), &Ty::Dynamic, "Set op value")?;
                    req(ty_of(id), &Ty::Bool, "Set op result")?;
                }
                Inst::SetBinOp { set, other, .. } => {
                    check_val(*set)?;
                    check_val(*other)?;
                    req(ty_of(*set), &Ty::Dynamic, "SetBinOp base")?;
                    req(ty_of(*other), &Ty::Dynamic, "SetBinOp other")?;
                    req(ty_of(id), &Ty::Dynamic, "SetBinOp result")?;
                }
                Inst::SetToList { set } => {
                    check_val(*set)?;
                    req(ty_of(*set), &Ty::Dynamic, "SetToList base")?;
                    req(ty_of(id), &Ty::List(Box::new(Ty::Dynamic)), "SetToList result")?;
                }
                Inst::SetElemAt { set, index } => {
                    check_val(*set)?;
                    check_val(*index)?;
                    req(ty_of(*set), &Ty::Dynamic, "SetElemAt base")?;
                    req(ty_of(*index), &Ty::I64, "SetElemAt index")?;
                    req(ty_of(id), &Ty::Dynamic, "SetElemAt result")?;
                }
                Inst::EnumNew { args, .. } => {
                    for a in args {
                        check_val(*a)?;
                        req(ty_of(*a), &Ty::Dynamic, "EnumNew field")?;
                    }
                    req(ty_of(id), &Ty::Dynamic, "EnumNew result")?;
                }
                Inst::EnumVariant { value } => {
                    check_val(*value)?;
                    req(ty_of(*value), &Ty::Dynamic, "EnumVariant value")?;
                    req(ty_of(id), &Ty::I64, "EnumVariant result")?;
                }
                Inst::EnumField { value, .. } => {
                    check_val(*value)?;
                    req(ty_of(*value), &Ty::Dynamic, "EnumField value")?;
                    req(ty_of(id), &Ty::Dynamic, "EnumField result")?;
                }
                Inst::DynField { base, .. } => {
                    check_val(*base)?;
                    req(ty_of(*base), &Ty::Dynamic, "DynField base")?;
                    req(ty_of(id), &Ty::Dynamic, "DynField result")?;
                }
                Inst::StructBoxDyn { struct_idx, base } => {
                    check_val(*base)?;
                    let Ty::Struct(si) = ty_of(*base) else {
                        return Err(format!(
                            "StructBoxDyn base must be a struct, got {}",
                            ty_of(*base)
                        ));
                    };
                    if *si != *struct_idx {
                        return Err(format!(
                            "StructBoxDyn struct_idx {struct_idx} != base type {si}"
                        ));
                    }
                    req(ty_of(id), &Ty::Dynamic, "StructBoxDyn result")?;
                }
                Inst::DynSetField { base, val, .. } => {
                    check_val(*base)?;
                    check_val(*val)?;
                    req(ty_of(*base), &Ty::Dynamic, "DynSetField base")?;
                    req(ty_of(*val), &Ty::Dynamic, "DynSetField value")?;
                    // o sentinela do DynSetField não é verificado (nunca é lido).
                }
                Inst::DynTupleGet { base, .. } => {
                    check_val(*base)?;
                    req(ty_of(*base), &Ty::Dynamic, "DynTupleGet base")?;
                    req(ty_of(id), &Ty::Dynamic, "DynTupleGet result")?;
                }
                Inst::ClosureNew { lifted_fn, captures } => {
                    let callee = program.functions.get(*lifted_fn as usize).ok_or_else(|| {
                        format!("ClosureNew of undefined function index {lifted_fn}")
                    })?;
                    // A função alvo TEM de ser uma lambda içada com a aridade de capturas certa.
                    match callee.lifted_captures {
                        Some(n) if n as usize == captures.len() => {}
                        Some(n) => {
                            return Err(format!(
                                "ClosureNew `{}`: expected {n} captures, got {}",
                                callee.name,
                                captures.len()
                            ));
                        }
                        None => {
                            return Err(format!(
                                "ClosureNew target `{}` is not a lifted lambda",
                                callee.name
                            ));
                        }
                    }
                    for c in captures {
                        check_val(*c)?;
                        req(ty_of(*c), &Ty::Dynamic, "ClosureNew capture")?;
                    }
                    req(ty_of(id), &Ty::Dynamic, "ClosureNew result")?;
                }
                Inst::Capture { .. } => {
                    if f.lifted_captures.is_none() {
                        return Err("Capture outside a lifted lambda".to_string());
                    }
                    req(ty_of(id), &Ty::Dynamic, "Capture result")?;
                }
                Inst::ClosureCall { callee, args } => {
                    check_val(*callee)?;
                    req(ty_of(*callee), &Ty::Dynamic, "ClosureCall callee")?;
                    for a in args {
                        check_val(*a)?;
                        req(ty_of(*a), &Ty::Dynamic, "ClosureCall argument")?;
                    }
                    req(ty_of(id), &Ty::Dynamic, "ClosureCall result")?;
                }
                Inst::StdCall { args, .. } => {
                    // os args são já `AyValue` (boxados no lowering); o resultado é `Dynamic`.
                    for a in args {
                        check_val(*a)?;
                        req(ty_of(*a), &Ty::Dynamic, "StdCall argument")?;
                    }
                    req(ty_of(id), &Ty::Dynamic, "StdCall result")?;
                }
                Inst::StdMethod { recv, args, .. } => {
                    check_val(*recv)?;
                    req(ty_of(*recv), &Ty::Dynamic, "StdMethod receiver")?;
                    for a in args {
                        check_val(*a)?;
                        req(ty_of(*a), &Ty::Dynamic, "StdMethod argument")?;
                    }
                    req(ty_of(id), &Ty::Dynamic, "StdMethod result")?;
                }
                Inst::ScalarListToDyn { list, .. } => {
                    check_val(*list)?;
                    if !matches!(ty_of(*list), Ty::List(_)) {
                        return Err("ScalarListToDyn input must be a list".to_string());
                    }
                    req(ty_of(id), &Ty::Dynamic, "ScalarListToDyn result")?;
                }
                Inst::MatchFail => req(ty_of(id), &Ty::Unit, "MatchFail result")?,
                Inst::Unsupported => req(ty_of(id), &Ty::Unsupported, "Unsupported")?,
            }
        }
        // terminador
        match &block.term {
            Terminator::Br(t) => check_blk(*t)?,
            Terminator::CondBr {
                cond,
                then_blk,
                else_blk,
            } => {
                check_val(*cond)?;
                req(ty_of(*cond), &Ty::Bool, "CondBr condition")?;
                check_blk(*then_blk)?;
                check_blk(*else_blk)?;
            }
            Terminator::Switch {
                scrutinee,
                cases,
                default,
            } => {
                check_val(*scrutinee)?;
                req(ty_of(*scrutinee), &Ty::I64, "Switch scrutinee")?;
                for (_, b) in cases {
                    check_blk(*b)?;
                }
                check_blk(*default)?;
            }
            Terminator::Ret(v) => {
                if let Some(v) = v {
                    check_val(*v)?;
                    req(ty_of(*v), &f.ret, "Ret value")?;
                } else if !matches!(f.ret, Ty::Unit | Ty::Unsupported) {
                    // void-ish: aceitamos só se o retorno declarado for `Unit` (função sem
                    // valor de retorno, ex.: `fn main() { print(...) }`) ou `Unsupported`
                    // (fallback). Um `Ret(None)` numa função com retorno concreto (escalar/
                    // struct/dynamic) é erro — uma fn `Dynamic` tem de devolver um AyValue.
                    return Err(format!("Ret without value but function returns {}", f.ret));
                }
            }
            Terminator::Again { args } => tail_args(&ty_of, args, &f.params)?,
            Terminator::TailCall { func, args, .. } => {
                let g = program.functions.get(*func as usize).ok_or_else(|| format!("TailCall to undefined function index {func}"))?;
                if !f.tail || !g.tail {
                    return Err(format!("TailCall to `{}`: both functions must be marked `tail`", g.name));
                }
                req(&g.ret, &f.ret, "TailCall return")?;
                tail_args(&ty_of, args, &g.params)?;
            }
            Terminator::TailClosure { callee, args, .. } => {
                if !f.tail || !program.tail_closures {
                    return Err("TailClosure in a program without `tail_closures`".into());
                }
                req(&f.ret, &Ty::Dynamic, "TailClosure return")?;
                req(ty_of(*callee), &Ty::Dynamic, "TailClosure callee")?;
                args.iter().try_for_each(|a| req(ty_of(*a), &Ty::Dynamic, "TailClosure argument"))?;
            }
            Terminator::Unset => {
                return Err(format!("block #{bi} has no terminator"));
            }
        }
    }
    Ok(())
}

/// Os argumentos de uma chamada em cauda têm os tipos dos parâmetros.
fn tail_args<'t>(ty_of: &impl Fn(ValueId) -> &'t Ty, args: &[ValueId], params: &[Ty]) -> Result<(), String> {
    if args.len() != params.len() {
        return Err(format!("tail call: expected {} args, got {}", params.len(), args.len()));
    }
    args.iter().zip(params).try_for_each(|(a, p)| req(ty_of(*a), p, "tail call argument"))
}

/// Helper do verificador: exige que `got == want`.
fn req(got: &Ty, want: &Ty, ctx: &str) -> Result<(), String> {
    if got == want {
        Ok(())
    } else {
        Err(format!("{ctx}: expected {want}, got {got}"))
    }
}
