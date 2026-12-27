//! Interpretador da MIR tipada (AEP-0019 Fase 2).
//!
//! Executa o CFG bloco-a-bloco: um ciclo que avalia as instruções de um bloco, mantém
//! os locais num mapa e segue o terminador para o bloco seguinte. Devolve o resultado
//! de `main`, num `MirValue` comparável com a saída do interpretador
//! (`ayize_interp`).
//!
//! **Semântica idêntica ao interpretador** (a fonte de verdade do AEP-5):
//!   - overflow de inteiros (`+ - * ** /`) → erro (`E0521`);
//!   - divisão/resto por zero → erro (`E0501`);
//!   - expoente inteiro negativo → erro (`E0512`);
//!   - floats seguem IEEE-754 (div por 0.0 → ±inf/NaN, sem erro).
//!
//! Programas que contenham QUALQUER `Dynamic` são recusados (`Err`) — são os casos de
//! *fallback* (o interpretador é a verdade). Isto prova que a decisão de fallback está
//! localizada na MIR.

use crate::mir::{
    BinOp, BlockId, CmpOp, Inst, LocalId, MirFunction, MirProgram, Terminator, Ty, UnOp,
    ValueId,
};
use std::cell::RefCell;
use std::rc::Rc;

/// Um valor de runtime da MIR. Pequeno — só o que o subset produz.
#[derive(Debug, Clone, PartialEq)]
pub enum MirValue {
    Int(i64),
    Float(f64),
    Bool(bool),
    /// O valor unidade (`nil`/`()`), o retorno de uma função sem `return` de valor.
    /// Mostra-se como `nil` (igual ao `Value::Nil` do interpretador).
    Unit,
    /// `nil` — o valor `Nil` dinâmico (resultado de uma op dinâmica em erro, ou um `nil`
    /// literal num contexto dinâmico). Distinto de `Unit` na representação interna, mas com o
    /// mesmo `Display` (`nil`). Os valores `AyValue` boxados são representados pelo seu
    /// MirValue subjacente (o tag é implícito na variante); `Box`/`Unbox` são (quase) identidade
    /// na avaliação da MIR — a verificação de tag do `Unbox` espelha o runtime.
    Nil,
    /// Uma string imutável, partilhada por `Rc` (semântica de referência, como o
    /// `Value::Str(Rc<String>)` do interpretador). Espelha a `AyStr` refcontada do
    /// runtime nativo.
    Str(Rc<String>),
    Tuple(Vec<MirValue>),
    /// Uma lista escalar homogénea MUTÁVEL (AEP-0019 Fase 4), partilhada por
    /// `Rc<RefCell<…>>` (semântica de referência, IGUAL ao `Value::List(Rc<RefCell<Vec>>)`
    /// do interpretador — espelha a `AyList` handle+buffer refcontada do runtime). `push`/
    /// atribuição indexada mutam o `Vec` partilhado, por isso todos os aliases vêem a
    /// mudança (mesmo aliasing que o JIT/AOT preservam pelo handle que nunca se move).
    List(Rc<RefCell<Vec<MirValue>>>),
    /// Um `Result` (`Ok(v)`/`Err(v)`) — espelha `Value::Result(bool, Rc<Value>)` do
    /// interpretador (`true` = `Ok`). Um valor dinâmico de primeira classe; mostra-se como
    /// `Ok(..)`/`Err(..)`, igual a `value::display`. Espelha a célula `AyResult` do runtime.
    Result(bool, Rc<MirValue>),
    /// Um struct: índice do tipo + campos por ordem. Os campos vivem num
    /// `Rc<RefCell<…>>` para dar **semântica de referência** (como o `Rc` do
    /// interpretador e o ponteiro do JIT): `StructSet` muta o struct partilhado
    /// in-place, e leituras subsequentes (mesmo através de outra binding/`self`)
    /// veem a alteração.
    Struct(u32, Rc<RefCell<Vec<MirValue>>>),
    /// Um mapa com ordem de inserção (chaves string → valores) — espelha
    /// `Value::Map(Rc<RefCell<Vec<(String, Value)>>>)` do interpretador e o `AyMap` do runtime.
    Map(Rc<RefCell<Vec<(String, MirValue)>>>),
    /// Um conjunto com ordem de inserção (elementos únicos por igualdade) — espelha
    /// `Value::Set(Rc<RefCell<Vec<Value>>>)` e o `AySet` do runtime.
    Set(Rc<RefCell<Vec<MirValue>>>),
    /// Um valor de enum (tipo-soma): nome-do-enum + nome-da-variante + os campos do payload —
    /// espelha `Value::Enum{enum_name, variant, payload}` do interpretador e a célula `AyEnum` do
    /// runtime. Guardamos os NOMES (resolvidos do registo de enums na construção) para o `Display`
    /// e a igualdade baterem byte-a-byte com o interpretador (que casa por nome, não por id).
    Enum {
        enum_name: Rc<String>,
        variant: Rc<String>,
        payload: Rc<Vec<MirValue>>,
    },
    /// Uma closure: o índice da função ICADA (lambda-lifted) em `MirProgram.functions` + as capturas
    /// (variáveis livres, por valor no momento da criação) partilhadas por `Rc`. Espelha
    /// `Value::Closure{params, body, env}` do interpretador e a célula `AyClosure` do runtime. O
    /// `Display` é `<fn>` (igual a `value::display`).
    Closure {
        lifted_fn: u32,
        captures: Rc<Vec<MirValue>>,
    },
    /// Um handle OPACO da stdlib (Tensor/Var/Frame/Regex/Rng/… — AEP-0022 Fase 2). O avaliador da
    /// MIR é o ORÁCULO de equivalência: para encaminhar Objects pelo MESMO despacho do interpretador
    /// (`StdCall`/`StdMethod` → `call_method`), guarda o `Value::Object` do interpretador tal-e-qual
    /// (partilhado por `Rc`, igual ao nativo que partilha a célula refcontada). `Display` = o do
    /// interpretador (`<Tensor>`). Um `bytes` também anda aqui, como na célula do runtime. Os operadores
    /// são os do interpretador (`dispatch_binop`).
    Object(Rc<ayize_interp::Value>),
}

impl MirValue {
    /// Representação textual igual à do `value::display` do interpretador (para o
    /// teste de equivalência comparar saídas).
    pub fn display(&self) -> String {
        match self {
            MirValue::Object(v) => ayize_interp::value::display(v),
            _ => self.display_nested(),
        }
    }

    /// Como [`display`](Self::display), dentro de outro valor.
    fn display_nested(&self) -> String {
        match self {
            MirValue::Int(n) => n.to_string(),
            MirValue::Float(x) => {
                if x.is_finite() && x.fract() == 0.0 {
                    format!("{x:.1}")
                } else {
                    x.to_string()
                }
            }
            MirValue::Bool(b) => b.to_string(),
            MirValue::Unit | MirValue::Nil => "nil".to_string(),
            MirValue::Str(s) => (**s).clone(),
            MirValue::Tuple(xs) => {
                let parts: Vec<String> = xs.iter().map(MirValue::display_nested).collect();
                format!("({})", parts.join(", "))
            }
            MirValue::List(xs) => {
                let parts: Vec<String> = xs.borrow().iter().map(MirValue::display_nested).collect();
                format!("[{}]", parts.join(", "))
            }
            MirValue::Struct(_, fs) => {
                let parts: Vec<String> = fs.borrow().iter().map(MirValue::display_nested).collect();
                format!("{{{}}}", parts.join(", "))
            }
            MirValue::Result(true, v) => format!("Ok({})", v.display_nested()),
            MirValue::Result(false, v) => format!("Err({})", v.display_nested()),
            MirValue::Map(m) => {
                let parts: Vec<String> =
                    m.borrow().iter().map(|(k, v)| format!("{k}: {}", v.display_nested())).collect();
                format!("{{{}}}", parts.join(", "))
            }
            MirValue::Set(s) => {
                let parts: Vec<String> = s.borrow().iter().map(MirValue::display_nested).collect();
                format!("set{{{}}}", parts.join(", "))
            }
            // `Variant` (nulária) / `Variant(c1, c2, ...)`, idêntico a `value::display`.
            MirValue::Enum { variant, payload, .. } => {
                if payload.is_empty() {
                    (**variant).clone()
                } else {
                    let parts: Vec<String> = payload.iter().map(MirValue::display_nested).collect();
                    format!("{variant}({})", parts.join(", "))
                }
            }
            // `<fn>`, igual a `value::display` do interpretador para uma `Closure`.
            MirValue::Closure { .. } => "<fn>".to_string(),
            // handle opaco: `<Tensor>`/`<Frame>`/… — delega ao `value::display` do interpretador.
            MirValue::Object(v) => ayize_interp::value::display_nested(v),
        }
    }
}

/// Avalia a MIR a partir de `main`. `Err` se o programa contiver `Dynamic` (fallback),
/// se não houver `main`, ou se um erro de runtime ocorrer (com a mesma classe do
/// interpretador, ex.: `E0521 integer overflow`).
pub fn eval_mir(program: &MirProgram) -> Result<MirValue, String> {
    if program.has_unsupported() {
        return Err("program contains Unsupported nodes (fallback to interpreter)".to_string());
    }
    let main_idx = *program
        .func_idx
        .get("main")
        .ok_or_else(|| "missing the `fn main` function".to_string())?;
    let main = &program.functions[main_idx as usize];
    eval_function(program, main, Vec::new(), &[])
}

/// Como acaba o corpo de uma função.
enum Exit {
    Value(MirValue),
    /// Outra vez a mesma função, com estes argumentos.
    Again(Vec<MirValue>),
    /// Outra função no lugar desta: índice, argumentos, capturas e o retorno que ficou por conferir.
    Tail(u32, Vec<MirValue>, Rc<Vec<MirValue>>, Option<Ty>),
}

/// Avalia uma função da MIR e as que lhe tomarem o lugar em posição de cauda. Ver [`eval_body`].
fn eval_function(program: &MirProgram, f: &MirFunction, args: Vec<MirValue>, captures: &[MirValue]) -> Result<MirValue, String> {
    let mut exit = eval_body(program, f, args, captures)?;
    let mut now: Option<(&MirFunction, Rc<Vec<MirValue>>)> = None;
    let mut owed: Vec<Ty> = Vec::new();
    loop {
        exit = match exit {
            Exit::Value(v) => {
                owed.iter().try_for_each(|t| unbox_check(v.clone(), t).map(drop))?;
                return Ok(v);
            }
            Exit::Again(args) => match &now {
                Some((g, caps)) => eval_body(program, g, args, caps)?,
                None => eval_body(program, f, args, captures)?,
            },
            Exit::Tail(g, args, caps, owes) => {
                owed.extend(owes.filter(|t| !owed.contains(t)));
                let g = &program.functions[g as usize];
                let next = eval_body(program, g, args, &caps)?;
                now = Some((g, caps));
                next
            }
        };
    }
}

/// Chama uma função que a stdlib devolveu (`lib.fn` do `ffi`). `None` se `callee` não for uma.
fn call_foreign(program: &MirProgram, callee: &MirValue, args: &[MirValue]) -> Option<Result<MirValue, String>> {
    let MirValue::Object(o) = callee else { return None };
    let ayize_interp::Value::NativeClosure(f) = &**o else { return None };
    let argv: Vec<_> = args.iter().map(|a| mir_arg_to_value(program, a)).collect();
    Some((f.thunk)(&argv).and_then(|v| value_to_mir(&v)))
}

/// Avalia o corpo de uma função da MIR com os argumentos dados (já no tipo dos parâmetros). `captures` são as
/// capturas do ambiente (vazio para funções normais; preenchido para uma função ICADA de uma
/// lambda, lidas por `Inst::Capture`).
fn eval_body(
    program: &MirProgram,
    f: &MirFunction,
    args: Vec<MirValue>,
    captures: &[MirValue],
) -> Result<Exit, String> {
    // os valores SSA produzidos (indexados por ValueId.0).
    let mut values: Vec<Option<MirValue>> = vec![None; f.value_types.len()];
    // os locais (indexados por LocalId.0). Numa função ICADA, os primeiros `n_captures` locais são
    // as capturas (preenchidas no prólogo por `Capture`), por isso os argumentos preenchem os
    // locais a PARTIR de `n_captures`. Numa função normal, a partir de 0.
    let mut locals: Vec<Option<MirValue>> = vec![None; f.locals.len()];
    let arg_base = f.lifted_captures.unwrap_or(0) as usize;
    for (i, a) in args.into_iter().enumerate() {
        locals[arg_base + i] = Some(a);
    }

    let get = |values: &Vec<Option<MirValue>>, v: ValueId| -> Result<MirValue, String> {
        values[v.0 as usize]
            .clone()
            .ok_or_else(|| format!("value %{} used before defined", v.0))
    };

    let mut cur: BlockId = f.entry;
    let mut steps = 0usize;
    let limit = 50_000_000usize; // guarda anti-loop-infinito (o interp tem limites próprios)
    loop {
        steps += 1;
        if steps > limit {
            return Err("MIR evaluation step limit exceeded".to_string());
        }
        let block = &f.blocks[cur.0 as usize];
        for (inst, &id) in block.insts.iter().zip(&block.inst_ids) {
            let result: Option<MirValue> = match inst {
                Inst::ConstInt(n) => Some(MirValue::Int(*n)),
                Inst::ConstFloat(x) => Some(MirValue::Float(*x)),
                Inst::ConstBool(b) => Some(MirValue::Bool(*b)),
                Inst::Binary { op, ty, lhs, rhs } => {
                    let a = get(&values, *lhs)?;
                    let b = get(&values, *rhs)?;
                    Some(eval_binary(*op, ty, a, b)?)
                }
                Inst::Cmp {
                    op, operand_ty, lhs, rhs,
                } => {
                    let a = get(&values, *lhs)?;
                    let b = get(&values, *rhs)?;
                    Some(MirValue::Bool(eval_cmp(*op, operand_ty, a, b)))
                }
                Inst::Unary { op, ty, val } => {
                    let v = get(&values, *val)?;
                    Some(eval_unary(*op, ty, v)?)
                }
                Inst::IntToFloat(v) => {
                    let MirValue::Int(n) = get(&values, *v)? else {
                        return Err("IntToFloat on non-int".to_string());
                    };
                    Some(MirValue::Float(n as f64))
                }
                Inst::Load(l) => Some(read_local(&locals, *l)?),
                Inst::Store { local, val } => {
                    let v = get(&values, *val)?;
                    locals[local.0 as usize] = Some(v);
                    None // efeito: não produz valor legível
                }
                Inst::Call { func, args, .. } => {
                    let argv: Vec<MirValue> =
                        args.iter().map(|a| get(&values, *a)).collect::<Result<_, _>>()?;
                    let callee = &program.functions[*func as usize];
                    Some(eval_function(program, callee, argv, &[])?)
                }
                Inst::StructMake { struct_idx, fields } => {
                    let fs: Vec<MirValue> =
                        fields.iter().map(|a| get(&values, *a)).collect::<Result<_, _>>()?;
                    Some(MirValue::Struct(*struct_idx, Rc::new(RefCell::new(fs))))
                }
                Inst::StructGet { base, field_idx, .. } => {
                    let MirValue::Struct(_, fs) = get(&values, *base)? else {
                        return Err("StructGet on non-struct".to_string());
                    };
                    let field = fs.borrow()[*field_idx as usize].clone();
                    Some(field)
                }
                Inst::StructSet {
                    base,
                    field_idx,
                    val,
                    ..
                } => {
                    let MirValue::Struct(_, fs) = get(&values, *base)? else {
                        return Err("StructSet on non-struct".to_string());
                    };
                    let v = get(&values, *val)?;
                    fs.borrow_mut()[*field_idx as usize] = v;
                    None // efeito: muta o struct partilhado, não produz valor legível
                }
                Inst::TupleMake { elems } => {
                    let es: Vec<MirValue> =
                        elems.iter().map(|a| get(&values, *a)).collect::<Result<_, _>>()?;
                    Some(MirValue::Tuple(es))
                }
                Inst::TupleExtract { base, index, .. } => {
                    let MirValue::Tuple(es) = get(&values, *base)? else {
                        return Err("TupleExtract on non-tuple".to_string());
                    };
                    Some(es[*index].clone())
                }
                Inst::StrConst(bytes) => {
                    let s = String::from_utf8(bytes.clone())
                        .map_err(|_| "StrConst: invalid UTF-8".to_string())?;
                    Some(MirValue::Str(Rc::new(s)))
                }
                Inst::BytesConst(data) => Some(bytes_value(ayize_interp::bytes::Bytes::new(data.clone()))),
                Inst::BytesLen { bytes } => {
                    Some(MirValue::Int(as_bytes(&get(&values, *bytes)?)?.len() as i64))
                }
                Inst::BytesGet { bytes, index } => {
                    let b = as_bytes(&get(&values, *bytes)?)?;
                    let MirValue::Int(i) = get(&values, *index)? else {
                        return Err("BytesGet index is not an int".to_string());
                    };
                    match norm_index(i, b.len()) {
                        Some(at) => Some(MirValue::Int(i64::from(b[at]))),
                        None => {
                            return Err(format!(
                                "E0502 index {i} out of range: the bytes have {} elements",
                                b.len()
                            ))
                        }
                    }
                }
                Inst::BytesSlice { bytes, start, end, inclusive } => {
                    let b = as_bytes(&get(&values, *bytes)?)?;
                    let (MirValue::Int(a), MirValue::Int(z)) = (get(&values, *start)?, get(&values, *end)?)
                    else {
                        return Err("BytesSlice bounds are not ints".to_string());
                    };
                    Some(value_to_mir(&ayize_interp::bytes::index_range(&b, a, z, *inclusive)?)?)
                }
                Inst::StrConcat { lhs, rhs } => {
                    let (MirValue::Str(a), MirValue::Str(b)) =
                        (get(&values, *lhs)?, get(&values, *rhs)?)
                    else {
                        return Err("StrConcat on non-string operands".to_string());
                    };
                    Some(MirValue::Str(Rc::new(format!("{a}{b}"))))
                }
                Inst::StrEq { lhs, rhs, negate } => {
                    let (MirValue::Str(a), MirValue::Str(b)) =
                        (get(&values, *lhs)?, get(&values, *rhs)?)
                    else {
                        return Err("StrEq on non-string operands".to_string());
                    };
                    let eq = a == b;
                    Some(MirValue::Bool(if *negate { !eq } else { eq }))
                }
                Inst::ToStr { value, .. } => {
                    // Formatação IDÊNTICA ao `Display` do interpretador (e ao runtime nativo
                    // `ayize_rt_*_to_str`): `MirValue::display` já reflecte `value::display`.
                    let s = get(&values, *value)?.display();
                    Some(MirValue::Str(Rc::new(s)))
                }
                Inst::ListNew { elems, .. } => {
                    let xs: Vec<MirValue> =
                        elems.iter().map(|a| get(&values, *a)).collect::<Result<_, _>>()?;
                    Some(MirValue::List(Rc::new(RefCell::new(xs))))
                }
                Inst::ListGet { list, index, .. } => {
                    let MirValue::List(xs) = get(&values, *list)? else {
                        return Err("ListGet on non-list".to_string());
                    };
                    let MirValue::Int(idx) = get(&values, *index)? else {
                        return Err("ListGet index is not an int".to_string());
                    };
                    // negativos contam do fim (`-1` = último) — IGUAL ao interpretador
                    // (`norm_index`); OOB = E0502, com a MESMA mensagem.
                    let len = xs.borrow().len();
                    match norm_index(idx, len) {
                        Some(i) => Some(xs.borrow()[i].clone()),
                        None => {
                            return Err(format!(
                                "E0502 index {idx} out of range: the list has {len} elements"
                            ))
                        }
                    }
                }
                Inst::ListLen { list } => {
                    let MirValue::List(xs) = get(&values, *list)? else {
                        return Err("ListLen on non-list".to_string());
                    };
                    let n = xs.borrow().len() as i64;
                    Some(MirValue::Int(n))
                }
                Inst::ListPush { list, value, .. } => {
                    let MirValue::List(xs) = get(&values, *list)? else {
                        return Err("ListPush on non-list".to_string());
                    };
                    let v = get(&values, *value)?;
                    // muta o `Vec` partilhado — todos os aliases vêem (Rc<RefCell>).
                    xs.borrow_mut().push(v);
                    None // efeito
                }
                Inst::ListSet {
                    list, index, value, ..
                } => {
                    let MirValue::List(xs) = get(&values, *list)? else {
                        return Err("ListSet on non-list".to_string());
                    };
                    let MirValue::Int(idx) = get(&values, *index)? else {
                        return Err("ListSet index is not an int".to_string());
                    };
                    let v = get(&values, *value)?;
                    // negativos contam do fim; OOB = E0502, MESMA mensagem que o interpretador.
                    let len = xs.borrow().len();
                    match norm_index(idx, len) {
                        Some(i) => {
                            xs.borrow_mut()[i] = v;
                            None // efeito
                        }
                        None => {
                            return Err(format!(
                                "E0502 index {idx} out of range: the list has {len} elements"
                            ))
                        }
                    }
                }
                Inst::Print { value, .. } => {
                    // efeito: imprime no stdout (Display, com `\n`), igual ao interpretador.
                    // Devolve `Unit` (o `print` do interpretador devolve `nil`).
                    println!("{}", get(&values, *value)?.display());
                    Some(MirValue::Unit)
                }
                // ── Valores DINÂMICOS (AyValue): box/unbox são (quase) identidade na MIR;
                //    o tag é implícito na variante do MirValue (ver `MirValue::Nil`). ──────
                Inst::Box { value, .. } => Some(get(&values, *value)?),
                Inst::BoxNil => Some(MirValue::Nil),
                // ── Closures + chamadas de ordem superior (AEP-0019 Fase 4) ──────────────
                Inst::ClosureNew { lifted_fn, captures } => {
                    let caps: Vec<MirValue> =
                        captures.iter().map(|c| get(&values, *c)).collect::<Result<_, _>>()?;
                    Some(MirValue::Closure {
                        lifted_fn: *lifted_fn,
                        captures: Rc::new(caps),
                    })
                }
                Inst::Capture { index } => Some(
                    captures
                        .get(*index as usize)
                        .cloned()
                        .ok_or_else(|| "Capture index out of range".to_string())?,
                ),
                Inst::ClosureCall { callee, args } => {
                    let callee = get(&values, *callee)?;
                    let argv: Vec<MirValue> =
                        args.iter().map(|a| get(&values, *a)).collect::<Result<_, _>>()?;
                    if let Some(r) = call_foreign(program, &callee, &argv) {
                        Some(r?)
                    } else {
                        let MirValue::Closure { lifted_fn, captures: caps } = callee else {
                            // não-closure → erro de runtime (como E0530 do interpretador).
                            return Err("cannot call a non-closure value".to_string());
                        };
                        let lifted = &program.functions[lifted_fn as usize];
                        Some(eval_function(program, lifted, argv, &caps)?)
                    }
                }
                Inst::Unbox { value, to_ty } => {
                    let v = get(&values, *value)?;
                    Some(unbox_check(v, to_ty)?)
                }
                Inst::DynBinary { op, lhs, rhs } => {
                    let a = get(&values, *lhs)?;
                    let b = get(&values, *rhs)?;
                    Some(dyn_binary(*op, a, b)?)
                }
                Inst::DynCmp { op, lhs, rhs } => {
                    let a = get(&values, *lhs)?;
                    let b = get(&values, *rhs)?;
                    Some(MirValue::Bool(dyn_cmp(*op, a, b)?))
                }
                Inst::DynUnary { op, val } => {
                    let v = get(&values, *val)?;
                    Some(dyn_unary(*op, v)?)
                }
                Inst::DynPrint { value } => {
                    println!("{}", display_val(program, &get(&values, *value)?));
                    Some(MirValue::Unit)
                }
                Inst::DynTruthy { value } => {
                    // a Ayize é estrita: só Bool é condição (E0505 caso contrário).
                    match get(&values, *value)? {
                        MirValue::Bool(b) => Some(MirValue::Bool(b)),
                        other => {
                            return Err(format!(
                                "E0505 condition must be a boolean, but it is {}",
                                dyn_type_name(&other)
                            ))
                        }
                    }
                }
                Inst::DynToStr { value } => {
                    let s = display_val(program, &get(&values, *value)?);
                    Some(MirValue::Str(Rc::new(s)))
                }
                Inst::DynListNew { elems } => {
                    let xs: Vec<MirValue> =
                        elems.iter().map(|a| get(&values, *a)).collect::<Result<_, _>>()?;
                    Some(MirValue::List(Rc::new(RefCell::new(xs))))
                }
                Inst::DynListGet { list, index } => {
                    let MirValue::List(xs) = get(&values, *list)? else {
                        return Err("DynListGet on non-list".to_string());
                    };
                    let MirValue::Int(idx) = get(&values, *index)? else {
                        return Err("DynListGet index is not an int".to_string());
                    };
                    let len = xs.borrow().len();
                    match norm_index(idx, len) {
                        Some(i) => Some(xs.borrow()[i].clone()),
                        None => {
                            return Err(format!(
                                "E0502 index {idx} out of range: the list has {len} elements"
                            ))
                        }
                    }
                }
                Inst::DynListLen { list } => {
                    let MirValue::List(xs) = get(&values, *list)? else {
                        return Err("DynListLen on non-list".to_string());
                    };
                    let n = xs.borrow().len() as i64;
                    Some(MirValue::Int(n))
                }
                Inst::DynListPush { list, value } => {
                    let MirValue::List(xs) = get(&values, *list)? else {
                        return Err("DynListPush on non-list".to_string());
                    };
                    let v = get(&values, *value)?;
                    xs.borrow_mut().push(v);
                    None
                }
                Inst::DynListPop { list } => {
                    let MirValue::List(xs) = get(&values, *list)? else {
                        return Err("DynListPop on non-list".to_string());
                    };
                    // remove e devolve o último (== interpretador: nil se vazia).
                    let popped = xs.borrow_mut().pop().unwrap_or(MirValue::Nil);
                    Some(popped)
                }
                Inst::DynListSet { list, index, value } => {
                    let MirValue::List(xs) = get(&values, *list)? else {
                        return Err("DynListSet on non-list".to_string());
                    };
                    let MirValue::Int(idx) = get(&values, *index)? else {
                        return Err("DynListSet index is not an int".to_string());
                    };
                    let v = get(&values, *value)?;
                    let len = xs.borrow().len();
                    match norm_index(idx, len) {
                        Some(i) => {
                            xs.borrow_mut()[i] = v;
                            None
                        }
                        None => {
                            return Err(format!(
                                "E0502 index {idx} out of range: the list has {len} elements"
                            ))
                        }
                    }
                }
                Inst::ResultOk { value } => {
                    Some(MirValue::Result(true, Rc::new(get(&values, *value)?)))
                }
                Inst::ResultErr { value } => {
                    Some(MirValue::Result(false, Rc::new(get(&values, *value)?)))
                }
                Inst::ResultIsOk { value } => match get(&values, *value)? {
                    MirValue::Result(ok, _) => Some(MirValue::Bool(ok)),
                    other => {
                        return Err(format!(
                            "E0510 `is_ok` on a non-Result value (got {})",
                            dyn_type_name(&other)
                        ))
                    }
                },
                Inst::ResultPayload { value } => match get(&values, *value)? {
                    MirValue::Result(_, inner) => Some((*inner).clone()),
                    other => {
                        return Err(format!(
                            "E0510 cannot unwrap a non-Result value (got {})",
                            dyn_type_name(&other)
                        ))
                    }
                },
                // ── Enums (tipos-soma) + match (AEP-0019 Fase 4) ──────────────────────
                Inst::EnumNew { type_id, variant_id, args } => {
                    let edecl = &program.enums[*type_id as usize];
                    let (vname, _) = &edecl.variants[*variant_id as usize];
                    let mut payload: Vec<MirValue> = Vec::with_capacity(args.len());
                    for a in args {
                        payload.push(get(&values, *a)?);
                    }
                    Some(MirValue::Enum {
                        enum_name: Rc::new(edecl.name.clone()),
                        variant: Rc::new(vname.clone()),
                        payload: Rc::new(payload),
                    })
                }
                Inst::EnumVariant { value } => match get(&values, *value)? {
                    // o variant_id é o índice da variante no enum; recuperamo-lo pelo nome para o
                    // switch (espelha o despacho por variante). O type_id não é necessário aqui.
                    MirValue::Enum { enum_name, variant, .. } => {
                        let edecl = program
                            .enums
                            .iter()
                            .find(|e| e.name == **enum_name)
                            .ok_or_else(|| "unknown enum in EnumVariant".to_string())?;
                        let vid = edecl
                            .variants
                            .iter()
                            .position(|(n, _)| n == &**variant)
                            .ok_or_else(|| "unknown variant in EnumVariant".to_string())?;
                        Some(MirValue::Int(vid as i64))
                    }
                    other => {
                        return Err(format!(
                            "E0510 match on a non-enum value (got {})",
                            dyn_type_name(&other)
                        ))
                    }
                },
                Inst::EnumField { value, index } => match get(&values, *value)? {
                    MirValue::Enum { payload, .. } => payload
                        .get(*index as usize)
                        .cloned()
                        .ok_or_else(|| "E0510 enum field index out of range".to_string())
                        .map(Some)?,
                    other => {
                        return Err(format!(
                            "E0510 enum field on a non-enum value (got {})",
                            dyn_type_name(&other)
                        ))
                    }
                },
                // Acesso a um campo POR NOME num valor dinâmico (ex.: variável capturada): procura o
                // nome no registo do tipo do struct, espelhando `Expr::Field` do interpretador.
                Inst::DynField { base, name } => match get(&values, *base)? {
                    MirValue::Struct(idx, fs) => {
                        let sd = &program.structs[idx as usize];
                        match sd.fields.iter().position(|(n, _)| n == name) {
                            Some(i) => Some(fs.borrow()[i].clone()),
                            None => {
                                return Err(format!(
                                    "E0541 struct `{}` has no field `{name}`",
                                    sd.name
                                ))
                            }
                        }
                    }
                    other => {
                        return Err(format!(
                            "E0540 cannot access field `{name}` on {}",
                            dyn_type_name(&other)
                        ))
                    }
                },
                // Boxa um struct de caminho rápido num valor dinâmico: no interpretador da MIR um
                // struct já é um `Rc<RefCell<..>>` partilhado → boxar é só clonar o handle.
                Inst::StructBoxDyn { base, .. } => Some(get(&values, *base)?),
                // `obj.f = v` por NOME num valor dinâmico (semântica de referência: muta in-place).
                Inst::DynSetField { base, name, val } => match get(&values, *base)? {
                    MirValue::Struct(idx, fs) => {
                        let sd = &program.structs[idx as usize];
                        match sd.fields.iter().position(|(n, _)| n == name) {
                            Some(i) => {
                                let v = get(&values, *val)?;
                                fs.borrow_mut()[i] = v;
                                None // efeito: muta o struct partilhado
                            }
                            None => {
                                return Err(format!(
                                    "E0541 struct `{}` has no field `{name}`",
                                    sd.name
                                ))
                            }
                        }
                    }
                    other => {
                        return Err(format!(
                            "E0540 cannot access field `{name}` on {}",
                            dyn_type_name(&other)
                        ))
                    }
                },
                // `let (a, b) = base` por POSIÇÃO num tuplo dinâmico (resultado da ponte). Índice
                // fora de alcance (aridade errada) → erro → fallback (igual à rede do flag de erro
                // do runtime nativo).
                Inst::DynTupleGet { base, index } => match get(&values, *base)? {
                    MirValue::Tuple(es) => {
                        if *index >= es.len() {
                            return Err(format!(
                                "E0510 tuple index {index} out of range (len {})",
                                es.len()
                            ));
                        }
                        Some(es[*index].clone())
                    }
                    other => {
                        return Err(format!(
                            "E0510 cannot destructure {} as a tuple",
                            dyn_type_name(&other)
                        ))
                    }
                },
                // ── Chamadas à stdlib pela ponte (AEP-0022 Fase 1) ───────────────────────────
                // Reutiliza o MESMO despacho do interpretador (`modules::load_module`/`NativeFn`),
                // convertendo `MirValue ↔ ayize_interp::Value` na fronteira — `MIR ≡ interpretador`
                // por construção (é o mesmo código Rust da stdlib).
                Inst::ScalarListToDyn { list, .. } => {
                    // No interpretador da MIR uma lista já é um `Rc<RefCell<Vec<MirValue>>>` com os
                    // valores tipados — "tornar dinâmica" é identidade (o tag é implícito na variante).
                    Some(get(&values, *list)?)
                }
                Inst::StdCall { module, func, args } => {
                    let argv: Vec<MirValue> =
                        args.iter().map(|a| get(&values, *a)).collect::<Result<_, _>>()?;
                    Some(eval_std_call(program, module, func, &argv)?)
                }
                Inst::StdMethod { recv, name, args } => {
                    let r = get(&values, *recv)?;
                    let argv: Vec<MirValue> =
                        args.iter().map(|a| get(&values, *a)).collect::<Result<_, _>>()?;
                    Some(eval_std_method(program, &r, name, &argv)?)
                }
                Inst::MatchFail => {
                    // ramo default de um match-expr de enum exaustivo: como o interpretador, é E0547.
                    return Err("E0547 no match arm matched the value (add a `_` arm)".to_string());
                }
                // ── Mapas e conjuntos (AEP-0019 Fase 4) ──────────────────────────────
                Inst::MapNew { pairs } => {
                    let mut m: Vec<(String, MirValue)> = Vec::with_capacity(pairs.len());
                    for (k, v) in pairs {
                        let key = match get(&values, *k)? {
                            MirValue::Str(s) => (*s).clone(),
                            other => {
                                return Err(format!(
                                    "E0548 map keys must be strings, got {}",
                                    dyn_type_name(&other)
                                ))
                            }
                        };
                        let val = get(&values, *v)?;
                        // chave repetida: a última prevalece (mantém a 1ª posição).
                        if let Some(slot) = m.iter_mut().find(|(kk, _)| *kk == key) {
                            slot.1 = val;
                        } else {
                            m.push((key, val));
                        }
                    }
                    Some(MirValue::Map(Rc::new(RefCell::new(m))))
                }
                Inst::MapGet { map, key } => {
                    let m = as_map(&get(&values, *map)?)?;
                    let k = key_str(&get(&values, *key)?)?;
                    let found = m.borrow().iter().find(|(kk, _)| *kk == k).map(|(_, v)| v.clone());
                    match found {
                        Some(v) => Some(v),
                        None => return Err(format!("E0553 key `{k}` not found in map")),
                    }
                }
                Inst::MapGetOrNil { map, key } => {
                    let m = as_map(&get(&values, *map)?)?;
                    let k = key_str(&get(&values, *key)?)?;
                    let found = m.borrow().iter().find(|(kk, _)| *kk == k).map(|(_, v)| v.clone());
                    Some(found.unwrap_or(MirValue::Nil))
                }
                Inst::MapInsert { map, key, value } => {
                    let m = as_map(&get(&values, *map)?)?;
                    let k = key_str(&get(&values, *key)?)?;
                    let v = get(&values, *value)?;
                    let mut b = m.borrow_mut();
                    if let Some(slot) = b.iter_mut().find(|(kk, _)| *kk == k) {
                        slot.1 = v;
                    } else {
                        b.push((k, v));
                    }
                    None
                }
                Inst::MapLen { map } => {
                    let m = as_map(&get(&values, *map)?)?;
                    let n = m.borrow().len() as i64;
                    Some(MirValue::Int(n))
                }
                Inst::MapContains { map, key } => {
                    let m = as_map(&get(&values, *map)?)?;
                    let k = key_str(&get(&values, *key)?)?;
                    let has = m.borrow().iter().any(|(kk, _)| *kk == k);
                    Some(MirValue::Bool(has))
                }
                Inst::MapRemove { map, key } => {
                    let m = as_map(&get(&values, *map)?)?;
                    let k = key_str(&get(&values, *key)?)?;
                    let mut b = m.borrow_mut();
                    match b.iter().position(|(kk, _)| *kk == k) {
                        Some(pos) => Some(b.remove(pos).1),
                        None => Some(MirValue::Nil),
                    }
                }
                Inst::MapKeysValues { map, keys } => {
                    let m = as_map(&get(&values, *map)?)?;
                    let out: Vec<MirValue> = if *keys {
                        m.borrow().iter().map(|(k, _)| MirValue::Str(Rc::new(k.clone()))).collect()
                    } else {
                        m.borrow().iter().map(|(_, v)| v.clone()).collect()
                    };
                    Some(MirValue::List(Rc::new(RefCell::new(out))))
                }
                Inst::MapKeyAt { map, index } => {
                    let m = as_map(&get(&values, *map)?)?;
                    let MirValue::Int(i) = get(&values, *index)? else {
                        return Err("MapKeyAt index is not an int".to_string());
                    };
                    let b = m.borrow();
                    match b.get(i as usize) {
                        Some((k, _)) => Some(MirValue::Str(Rc::new(k.clone()))),
                        None => Some(MirValue::Nil),
                    }
                }
                Inst::SetNew { elems } => {
                    let mut s: Vec<MirValue> = Vec::new();
                    for e in elems {
                        let v = get(&values, *e)?;
                        if !s.iter().any(|x| mir_equal(x, &v)) {
                            s.push(v);
                        }
                    }
                    Some(MirValue::Set(Rc::new(RefCell::new(s))))
                }
                Inst::SetLen { set } => {
                    let s = as_set(&get(&values, *set)?)?;
                    let n = s.borrow().len() as i64;
                    Some(MirValue::Int(n))
                }
                Inst::SetAdd { set, value } => {
                    let s = as_set(&get(&values, *set)?)?;
                    let v = get(&values, *value)?;
                    let mut b = s.borrow_mut();
                    if b.iter().any(|x| mir_equal(x, &v)) {
                        Some(MirValue::Bool(false))
                    } else {
                        b.push(v);
                        Some(MirValue::Bool(true))
                    }
                }
                Inst::SetContains { set, value } => {
                    let s = as_set(&get(&values, *set)?)?;
                    let v = get(&values, *value)?;
                    let has = s.borrow().iter().any(|x| mir_equal(x, &v));
                    Some(MirValue::Bool(has))
                }
                Inst::SetRemove { set, value } => {
                    let s = as_set(&get(&values, *set)?)?;
                    let v = get(&values, *value)?;
                    let mut b = s.borrow_mut();
                    match b.iter().position(|x| mir_equal(x, &v)) {
                        Some(pos) => {
                            b.remove(pos);
                            Some(MirValue::Bool(true))
                        }
                        None => Some(MirValue::Bool(false)),
                    }
                }
                Inst::SetBinOp { set, other, op } => {
                    let s = as_set(&get(&values, *set)?)?;
                    let o = as_set(&get(&values, *other)?)?;
                    let (sb, ob) = (s.borrow(), o.borrow());
                    let out: Vec<MirValue> = match op {
                        0 => {
                            // union: elementos de s + os de o que faltam.
                            let mut out = sb.clone();
                            for v in ob.iter() {
                                if !out.iter().any(|x| mir_equal(x, v)) {
                                    out.push(v.clone());
                                }
                            }
                            out
                        }
                        1 => sb.iter().filter(|e| ob.iter().any(|x| mir_equal(x, e))).cloned().collect(),
                        _ => sb.iter().filter(|e| !ob.iter().any(|x| mir_equal(x, e))).cloned().collect(),
                    };
                    Some(MirValue::Set(Rc::new(RefCell::new(out))))
                }
                Inst::SetToList { set } => {
                    let s = as_set(&get(&values, *set)?)?;
                    let copy = s.borrow().clone();
                    Some(MirValue::List(Rc::new(RefCell::new(copy))))
                }
                Inst::SetElemAt { set, index } => {
                    let s = as_set(&get(&values, *set)?)?;
                    let MirValue::Int(i) = get(&values, *index)? else {
                        return Err("SetElemAt index is not an int".to_string());
                    };
                    let e = s.borrow().get(i as usize).cloned().unwrap_or(MirValue::Nil);
                    Some(e)
                }
                Inst::Unsupported => {
                    return Err("Unsupported node reached (should be fallback)".to_string())
                }
            };
            values[id.0 as usize] = result;
        }

        match &block.term {
            Terminator::Br(t) => cur = *t,
            Terminator::CondBr {
                cond,
                then_blk,
                else_blk,
            } => {
                let MirValue::Bool(c) = get(&values, *cond)? else {
                    return Err("CondBr on non-bool".to_string());
                };
                cur = if c { *then_blk } else { *else_blk };
            }
            Terminator::Switch {
                scrutinee,
                cases,
                default,
            } => {
                let MirValue::Int(s) = get(&values, *scrutinee)? else {
                    return Err("Switch on non-int".to_string());
                };
                cur = cases
                    .iter()
                    .find(|(v, _)| *v == s)
                    .map(|(_, b)| *b)
                    .unwrap_or(*default);
            }
            Terminator::Ret(v) => {
                return match v {
                    Some(v) => get(&values, *v).map(Exit::Value),
                    // `Ret(None)` = retorno de unidade (função sem valor, ex.: só `print`).
                    None => Ok(Exit::Value(MirValue::Unit)),
                };
            }
            Terminator::Again { args } => {
                let argv = args.iter().map(|a| get(&values, *a)).collect::<Result<_, _>>()?;
                return Ok(Exit::Again(argv));
            }
            Terminator::TailCall { func, args, owes } => {
                let argv = args.iter().map(|a| get(&values, *a)).collect::<Result<_, _>>()?;
                return Ok(Exit::Tail(*func, argv, Rc::default(), owes.clone()));
            }
            Terminator::TailClosure { callee, args, owes } => {
                let callee = get(&values, *callee)?;
                let argv: Vec<MirValue> = args.iter().map(|a| get(&values, *a)).collect::<Result<_, _>>()?;
                if let Some(r) = call_foreign(program, &callee, &argv) {
                    let v = r?;
                    if let Some(t) = owes {
                        unbox_check(v.clone(), t)?;
                    }
                    return Ok(Exit::Value(v));
                }
                let MirValue::Closure { lifted_fn, captures } = callee else {
                    return Err("cannot call a non-closure value".to_string());
                };
                return Ok(Exit::Tail(lifted_fn, argv, captures, owes.clone()));
            }
            Terminator::Unset => return Err("reached block without terminator".to_string()),
        }
    }
}

/// Normaliza um índice (negativos contam do fim) — IDÊNTICO ao `norm_index` do
/// interpretador (`ayize-interp/src/eval.rs`). `None` = fora de limites.
fn norm_index(idx: i64, len: usize) -> Option<usize> {
    let i = if idx < 0 { idx + len as i64 } else { idx };
    if i < 0 || i as usize >= len {
        None
    } else {
        Some(i as usize)
    }
}

fn read_local(locals: &[Option<MirValue>], l: LocalId) -> Result<MirValue, String> {
    locals[l.0 as usize]
        .clone()
        .ok_or_else(|| format!("local ${} read before written", l.0))
}

/// Aritmética — espelha `int_binop`/`float_binop` do interpretador.
fn eval_binary(op: BinOp, ty: &Ty, a: MirValue, b: MirValue) -> Result<MirValue, String> {
    match ty {
        Ty::I64 => {
            let (MirValue::Int(a), MirValue::Int(b)) = (a, b) else {
                return Err("integer op on non-int operands".to_string());
            };
            let ovf = |sym: &str| format!("E0521 integer overflow: {a} {sym} {b}");
            Ok(MirValue::Int(match op {
                BinOp::Add => a.checked_add(b).ok_or_else(|| ovf("+"))?,
                BinOp::Sub => a.checked_sub(b).ok_or_else(|| ovf("-"))?,
                BinOp::Mul => a.checked_mul(b).ok_or_else(|| ovf("*"))?,
                BinOp::Div => {
                    if b == 0 {
                        return Err(format!("E0501 division by zero: {a} / 0"));
                    }
                    a.checked_div(b).ok_or_else(|| ovf("/"))?
                }
                BinOp::Mod => {
                    if b == 0 {
                        return Err(format!("E0501 modulo by zero: {a} % 0"));
                    }
                    a.checked_rem(b).ok_or_else(|| ovf("%"))?
                }
                BinOp::Pow => {
                    if b < 0 {
                        return Err(format!("E0512 negative exponent ({b}) in integer power"));
                    }
                    let exp = u32::try_from(b).map_err(|_| ovf("**"))?;
                    a.checked_pow(exp).ok_or_else(|| ovf("**"))?
                }
            }))
        }
        Ty::F64 => {
            let (MirValue::Float(a), MirValue::Float(b)) = (a, b) else {
                return Err("float op on non-float operands".to_string());
            };
            Ok(MirValue::Float(match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div => a / b,
                BinOp::Pow => a.powf(b),
                BinOp::Mod => return Err("modulo on floats not in subset".to_string()),
            }))
        }
        _ => Err(format!("Binary on non-numeric type {ty}")),
    }
}

/// Comparação — produz sempre `Bool`. Espelha o interpretador.
fn eval_cmp(op: CmpOp, operand_ty: &Ty, a: MirValue, b: MirValue) -> bool {
    macro_rules! cmp {
        ($a:expr, $b:expr) => {
            match op {
                CmpOp::Eq => $a == $b,
                CmpOp::Ne => $a != $b,
                CmpOp::Lt => $a < $b,
                CmpOp::Gt => $a > $b,
                CmpOp::Le => $a <= $b,
                CmpOp::Ge => $a >= $b,
            }
        };
    }
    match (operand_ty, a, b) {
        (Ty::I64, MirValue::Int(a), MirValue::Int(b)) => cmp!(a, b),
        (Ty::F64, MirValue::Float(a), MirValue::Float(b)) => cmp!(a, b),
        (Ty::Bool, MirValue::Bool(a), MirValue::Bool(b)) => cmp!(a, b),
        _ => false,
    }
}

fn eval_unary(op: UnOp, ty: &Ty, v: MirValue) -> Result<MirValue, String> {
    match (op, v) {
        (UnOp::Neg, MirValue::Int(n)) => n
            .checked_neg()
            .map(MirValue::Int)
            .ok_or_else(|| format!("E0521 integer overflow: -({n})")),
        (UnOp::Neg, MirValue::Float(x)) => Ok(MirValue::Float(-x)),
        (UnOp::Not, MirValue::Bool(b)) => Ok(MirValue::Bool(!b)),
        _ => Err(format!("invalid unary {op:?} on type {ty}")),
    }
}

/// Nome do tipo de um `MirValue` (para mensagens de erro dinâmicas) — espelha `type_name`.
fn dyn_type_name(v: &MirValue) -> &'static str {
    match v {
        MirValue::Int(_) => "integer",
        MirValue::Float(_) => "float",
        MirValue::Bool(_) => "boolean",
        MirValue::Str(_) => "string",
        MirValue::Nil | MirValue::Unit => "nil",
        MirValue::List(_) => "list",
        MirValue::Tuple(_) => "tuple",
        MirValue::Struct(..) => "struct",
        MirValue::Result(..) => "result",
        MirValue::Map(_) => "map",
        MirValue::Set(_) => "set",
        MirValue::Enum { .. } => "enum",
        MirValue::Closure { .. } => "function",
        MirValue::Object(v) if matches!(**v, ayize_interp::Value::Bytes(_)) => "bytes",
        MirValue::Object(_) => "object",
    }
}

/// `Unbox`: verifica o tag do `AyValue` (a variante do MirValue), com coerção Int→Float (como
/// o runtime `unbox_float`). Tag errado → E0510, igual ao `ayize_rt_unbox_*`.
fn unbox_check(v: MirValue, to_ty: &Ty) -> Result<MirValue, String> {
    match (to_ty, &v) {
        (Ty::I64, MirValue::Int(_))
        | (Ty::F64, MirValue::Float(_))
        | (Ty::Bool, MirValue::Bool(_))
        | (Ty::Str, MirValue::Str(_)) => Ok(v),
        // unbox para float coage int (como o runtime).
        (Ty::F64, MirValue::Int(n)) => Ok(MirValue::Float(*n as f64)),
        // desboxar um valor-lista para QUALQUER tipo de lista é identidade na MIR (os elementos já
        // são `MirValue`); espelha o `Unbox` do codegen (verifica o tag de lista, que passa). Sem
        // isto, `xs.map(f).len()`/`.pop()` — cujo resultado da ponte desboxa a `list<dynamic>` —
        // seriam recusados pelo eval_mir embora compilem e corram no AOT.
        (Ty::List(_), MirValue::List(_)) => Ok(v),
        (Ty::Bytes, MirValue::Object(o)) if matches!(**o, ayize_interp::Value::Bytes(_)) => Ok(v),
        _ => Err(format!(
            "E0510 cannot use a {} where a {to_ty} is required",
            dyn_type_name(&v)
        )),
    }
}

/// Aritmética dinâmica — espelha EXACTAMENTE `apply_binop` (`ayize-interp/src/eval.rs`):
/// mesma coerção Int↔Float, mesmos erros (E0501 div0, E0510 tipo, E0521 overflow), `+` entre
/// strings concatena.
fn dyn_binary(op: BinOp, a: MirValue, b: MirValue) -> Result<MirValue, String> {
    use MirValue::*;
    match (&a, &b) {
        (Int(x), Int(y)) => eval_binary(op, &Ty::I64, Int(*x), Int(*y)),
        (Float(x), Float(y)) => eval_binary(op, &Ty::F64, Float(*x), Float(*y)),
        (Int(x), Float(y)) => eval_binary(op, &Ty::F64, Float(*x as f64), Float(*y)),
        (Float(x), Int(y)) => eval_binary(op, &Ty::F64, Float(*x), Float(*y as f64)),
        (Str(x), Str(y)) if matches!(op, BinOp::Add) => {
            Ok(Str(Rc::new(format!("{x}{y}"))))
        }
        (List(x), List(y)) if matches!(op, BinOp::Add) => {
            Ok(List(Rc::new(RefCell::new([&x.borrow()[..], &y.borrow()[..]].concat()))))
        }
        (Object(_), _) | (_, Object(_)) => {
            use ayize_parser::ast::BinOp as Op;
            let op = match op {
                BinOp::Add => Op::Add,
                BinOp::Sub => Op::Sub,
                BinOp::Mul => Op::Mul,
                BinOp::Div => Op::Div,
                BinOp::Mod => Op::Mod,
                BinOp::Pow => Op::Pow,
            };
            value_to_mir(&ayize_interp::eval::dispatch_binop(&op, mir_to_value(&a), mir_to_value(&b))?)
        }
        _ => Err(format!(
            "E0510 invalid operation between {} and {}",
            dyn_type_name(&a),
            dyn_type_name(&b)
        )),
    }
}

/// Comparação dinâmica — espelha `apply_binop`: `==`/`!=` ESTRUTURAIS para qualquer par;
/// ordem (`< <= > >=`) só entre numéricos (com coerção) — outros → E0510.
fn dyn_cmp(op: CmpOp, a: MirValue, b: MirValue) -> Result<bool, String> {
    use MirValue::*;
    // `==`/`!=` estruturais (tipos diferentes ⇒ não-iguais; NÃO erro).
    if matches!(op, CmpOp::Eq | CmpOp::Ne) && !matches!((&a, &b), (Object(_), _) | (_, Object(_))) {
        let eq = mir_equal(&a, &b);
        return Ok(if matches!(op, CmpOp::Eq) { eq } else { !eq });
    }
    if matches!((&a, &b), (Object(_), _) | (_, Object(_))) {
        use ayize_parser::ast::BinOp as Op;
        let op = match op {
            CmpOp::Lt => Op::Lt,
            CmpOp::Le => Op::Le,
            CmpOp::Gt => Op::Gt,
            CmpOp::Ge => Op::Ge,
            CmpOp::Eq => Op::Eq,
            CmpOp::Ne => Op::Ne,
        };
        let r = ayize_interp::eval::dispatch_binop(&op, mir_to_value(&a), mir_to_value(&b))?;
        return match r {
            ayize_interp::Value::Bool(b) => Ok(b),
            _ => Err("E0510 the comparison does not give a boolean".into()),
        };
    }
    if let (Str(x), Str(y)) = (&a, &b) {
        return Ok(match op {
            CmpOp::Lt => x < y,
            CmpOp::Le => x <= y,
            CmpOp::Gt => x > y,
            _ => x >= y,
        });
    }
    // De resto, só há ordem entre numéricos (com coerção).
    let pair: Option<(f64, f64)> = match (&a, &b) {
        (Int(x), Int(y)) => Some((*x as f64, *y as f64)),
        (Float(x), Float(y)) => Some((*x, *y)),
        (Int(x), Float(y)) => Some((*x as f64, *y)),
        (Float(x), Int(y)) => Some((*x, *y as f64)),
        _ => None,
    };
    let Some((x, y)) = pair else {
        return Err(format!(
            "E0510 invalid comparison between {} and {}",
            dyn_type_name(&a),
            dyn_type_name(&b)
        ));
    };
    Ok(match op {
        CmpOp::Lt => x < y,
        CmpOp::Le => x <= y,
        CmpOp::Gt => x > y,
        CmpOp::Ge => x >= y,
        _ => unreachable!(),
    })
}

/// Igualdade estrutural de dois `MirValue` — espelha `Value::eq` do interpretador (numéricos
/// com coerção Int/Float, strings, listas elemento-a-elemento, nil==nil; resto ⇒ false).
/// O armazenamento partilhado de um mapa da MIR (pares chave→valor por ordem de inserção).
type MapCell = Rc<RefCell<Vec<(String, MirValue)>>>;

/// Extrai o `Rc` de um mapa (erro se não for um `Map`).
fn as_map(v: &MirValue) -> Result<MapCell, String> {
    match v {
        MirValue::Map(m) => Ok(m.clone()),
        other => Err(format!("expected a map, got {}", dyn_type_name(other))),
    }
}
fn bytes_value(b: ayize_interp::bytes::Bytes) -> MirValue {
    MirValue::Object(Rc::new(ayize_interp::Value::Bytes(b)))
}
/// O `bytes` de um valor (partilha o buffer).
fn as_bytes(v: &MirValue) -> Result<ayize_interp::bytes::Bytes, String> {
    if let MirValue::Object(o) = v {
        if let ayize_interp::Value::Bytes(b) = &**o {
            return Ok(b.clone());
        }
    }
    Err(format!("expected bytes, got {}", dyn_type_name(v)))
}
/// Extrai o `Rc` de um conjunto (erro se não for um `Set`).
fn as_set(v: &MirValue) -> Result<Rc<RefCell<Vec<MirValue>>>, String> {
    match v {
        MirValue::Set(s) => Ok(s.clone()),
        other => Err(format!("expected a set, got {}", dyn_type_name(other))),
    }
}
/// Extrai a chave string de um valor (erro se não for `Str`).
fn key_str(v: &MirValue) -> Result<String, String> {
    match v {
        MirValue::Str(s) => Ok((**s).clone()),
        other => Err(format!("map key must be a string, got {}", dyn_type_name(other))),
    }
}

/// `Display` de um `MirValue` COM acesso ao programa — necessário para os structs, cujo `MirValue`
/// só guarda o `type_id` (não os nomes do tipo/campos). Rende `T { a: 1, name: "x" }` com os campos
/// por ordem ALFABÉTICA do nome, IDÊNTICO ao `value::display` do interpretador. Para os outros
/// valores delega no `MirValue::display` (recursão pelos campos via este helper, para que um struct
/// ANINHADO dentro de uma lista/mapa/struct também use os nomes).
fn display_val(program: &MirProgram, v: &MirValue) -> String {
    match v {
        MirValue::Struct(idx, fs) => {
            let sd = &program.structs[*idx as usize];
            let f = fs.borrow();
            // pares (nome-do-campo, valor) na ordem de declaração; depois ordena por nome.
            let mut parts: Vec<(String, String)> = sd
                .fields
                .iter()
                .zip(f.iter())
                .map(|((name, _), val)| (name.clone(), display_val(program, val)))
                .collect();
            parts.sort_by(|a, b| a.0.cmp(&b.0));
            let body: Vec<String> = parts.iter().map(|(k, val)| format!("{k}: {val}")).collect();
            format!("{} {{ {} }}", sd.name, body.join(", "))
        }
        MirValue::List(xs) => {
            let parts: Vec<String> = xs.borrow().iter().map(|e| display_val(program, e)).collect();
            format!("[{}]", parts.join(", "))
        }
        MirValue::Tuple(xs) => {
            let parts: Vec<String> = xs.iter().map(|e| display_val(program, e)).collect();
            format!("({})", parts.join(", "))
        }
        MirValue::Map(m) => {
            let parts: Vec<String> = m
                .borrow()
                .iter()
                .map(|(k, val)| format!("{k}: {}", display_val(program, val)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        MirValue::Set(s) => {
            let parts: Vec<String> = s.borrow().iter().map(|e| display_val(program, e)).collect();
            format!("set{{{}}}", parts.join(", "))
        }
        MirValue::Result(true, v) => format!("Ok({})", display_val(program, v)),
        MirValue::Result(false, v) => format!("Err({})", display_val(program, v)),
        MirValue::Enum { variant, payload, .. } => {
            if payload.is_empty() {
                (**variant).clone()
            } else {
                let parts: Vec<String> = payload.iter().map(|e| display_val(program, e)).collect();
                format!("{variant}({})", parts.join(", "))
            }
        }
        // escalares/string/nil/closure: sem campos a recorrer → o `display` directo basta.
        other => other.display(),
    }
}

fn mir_equal(a: &MirValue, b: &MirValue) -> bool {
    use MirValue::*;
    match (a, b) {
        (Int(x), Int(y)) => x == y,
        (Float(x), Float(y)) => x == y,
        (Int(x), Float(y)) => (*x as f64) == *y,
        (Float(x), Int(y)) => *x == (*y as f64),
        (Bool(x), Bool(y)) => x == y,
        (Str(x), Str(y)) => x == y,
        (Object(x), Object(y)) => x == y,
        (Nil, Nil) | (Unit, Unit) | (Nil, Unit) | (Unit, Nil) => true,
        (List(x), List(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| mir_equal(p, q))
        }
        // Result: igual variante (Ok/Err) + interior igual — espelha `Value::eq` do interp.
        (Result(oa, a), Result(ob, b)) => oa == ob && mir_equal(a, b),
        // Mapas iguais = mesmos pares na MESMA ordem (Vec, como o interpretador).
        (Map(x), Map(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len()
                && x.iter().zip(y.iter()).all(|((kx, vx), (ky, vy))| kx == ky && mir_equal(vx, vy))
        }
        // Conjuntos iguais = mesmos elementos, SEM ordem (como o interpretador).
        (Set(x), Set(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len() && x.iter().all(|e| y.iter().any(|o| mir_equal(e, o)))
        }
        // Structs iguais = mesmo type_id + campos iguais (ordem de declaração; equivale a comparar
        // os mapas, como o `PartialEq` do interpretador `type_name == && fields ==`).
        (Struct(tx, x), Struct(ty, y)) => {
            tx == ty && {
                let (x, y) = (x.borrow(), y.borrow());
                x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| mir_equal(p, q))
            }
        }
        _ => false,
    }
}

/// Unária dinâmica — espelha `apply_unop`: `-int` (verificado, E0521) / `-float`; `!bool`.
fn dyn_unary(op: UnOp, v: MirValue) -> Result<MirValue, String> {
    match (op, &v) {
        (UnOp::Neg, MirValue::Int(n)) => n
            .checked_neg()
            .map(MirValue::Int)
            .ok_or_else(|| format!("E0521 integer overflow: -({n})")),
        (UnOp::Neg, MirValue::Float(x)) => Ok(MirValue::Float(-x)),
        (UnOp::Not, MirValue::Bool(b)) => Ok(MirValue::Bool(!b)),
        _ => Err(format!(
            "E0510/E0511 invalid unary operator on {}",
            dyn_type_name(&v)
        )),
    }
}

// ── Ponte da stdlib no interpretador da MIR (AEP-0022 Fase 1) ───────────────────────────────
//
// `eval_std_call`/`eval_std_method` reutilizam o MESMO despacho que o interpretador
// (`ayize_interp::modules`), convertendo `MirValue ↔ ayize_interp::Value` na fronteira. Assim a
// avaliação da MIR de uma chamada à stdlib é, byte-a-byte, a do interpretador — `MIR ≡ interp`.

/// Converte um `MirValue` (valor-puro) para um `ayize_interp::Value`. Os tipos fora do valor-puro
/// (Closure/…) não devem chegar aqui (a allow-list garante-o); mapeiam para `Nil` defensivamente.
fn mir_to_value(v: &MirValue) -> ayize_interp::Value {
    use ayize_interp::Value as V;
    match v {
        MirValue::Int(n) => V::Int(*n),
        MirValue::Float(x) => V::Float(*x),
        MirValue::Bool(b) => V::Bool(*b),
        MirValue::Unit | MirValue::Nil => V::Nil,
        MirValue::Str(s) => V::Str(Rc::new((**s).clone())),
        MirValue::List(xs) => {
            V::list(xs.borrow().iter().map(mir_to_value).collect())
        }
        MirValue::Set(s) => {
            V::Set(Rc::new(RefCell::new(s.borrow().iter().map(mir_to_value).collect())))
        }
        MirValue::Tuple(xs) => V::Tuple(Rc::new(xs.iter().map(mir_to_value).collect())),
        MirValue::Map(m) => V::Map(Rc::new(RefCell::new(
            m.borrow().iter().map(|(k, val)| (k.clone(), mir_to_value(val))).collect(),
        ))),
        MirValue::Result(ok, inner) => V::Result(*ok, Rc::new(mir_to_value(inner))),
        // handle opaco (AEP-0022 Fase 2): entrega o `Value::Object` partilhado tal-e-qual (o `Rc`
        // interior do `data` é partilhado → aliasing como o nativo/interpretador).
        MirValue::Object(v) => (**v).clone(),
        // Struct/Enum/Closure não são valor-puro/objecto da stdlib → defensivo.
        _ => V::Nil,
    }
}

/// Converte um `ayize_interp::Value` (devolvido pela stdlib) de volta para um `MirValue`. Um
/// `Object`/`Closure`/… (fora do valor-puro) → `Err` (acende o caminho de fallback, como o nativo).
fn value_to_mir(v: &ayize_interp::Value) -> Result<MirValue, String> {
    use ayize_interp::Value as V;
    Ok(match v {
        V::Int(n) => MirValue::Int(*n),
        V::Float(x) => MirValue::Float(*x),
        V::Bool(b) => MirValue::Bool(*b),
        V::Nil => MirValue::Nil,
        V::Str(s) => MirValue::Str(Rc::new((**s).clone())),
        V::List(xs) => MirValue::List(Rc::new(RefCell::new(
            xs.borrow().iter().map(value_to_mir).collect::<Result<_, _>>()?,
        ))),
        V::Set(s) => MirValue::Set(Rc::new(RefCell::new(
            s.borrow().iter().map(value_to_mir).collect::<Result<_, _>>()?,
        ))),
        V::Tuple(xs) => {
            MirValue::Tuple(xs.iter().map(value_to_mir).collect::<Result<_, _>>()?)
        }
        V::Map(m) => MirValue::Map(Rc::new(RefCell::new(
            m.borrow()
                .iter()
                .map(|(k, val)| Ok((k.clone(), value_to_mir(val)?)))
                .collect::<Result<_, String>>()?,
        ))),
        V::Result(ok, inner) => MirValue::Result(*ok, Rc::new(value_to_mir(inner)?)),
        // handle opaco (AEP-0022 Fase 2): embrulha o `Value::Object` partilhado (`Rc::clone` do
        // `data` interior) — espelha o nativo que boxa um `Box<Value>` refcontado.
        obj @ (V::Object { .. } | V::Bytes(_) | V::NativeClosure(_)) => MirValue::Object(Rc::new(obj.clone())),
        // Fora do valor-puro/objecto (Closure/Module/Tuple-de-não-valores/…) — Fase 3.
        _ => return Err("E0598 stdlib returned a non-marshalable value".to_string()),
    })
}

/// Avalia `module.func(args)` reusando o despacho do interpretador. Espelha `ayize_rt_call`.
fn eval_std_call(
    program: &MirProgram,
    module: &str,
    func: &str,
    args: &[MirValue],
) -> Result<MirValue, String> {
    use ayize_interp::Value as V;
    // Um arg callback (`retry.run`, AEP-0022 Fase 3) marshala como `Value::NativeClosure` (trampolim),
    // como na ponte nativa; os outros pelo marshalling de valor normal.
    let argv: Vec<V> = args.iter().map(|a| mir_arg_to_value(program, a)).collect();
    let module_val = ayize_interp::modules::load_module(module)
        .ok_or_else(|| format!("E0510 unknown module `{module}`"))?;
    let V::Module { items, .. } = &module_val else {
        return Err("E0510 not a module".to_string());
    };
    let result = match items.get(func) {
        Some(V::NativeFn(nf)) => nf(&argv),
        Some(V::Native(nf)) => Ok(nf(&argv)),
        _ => return Err(format!("E0544 module `{module}` has no member `{func}`")),
    };
    match result {
        Ok(v) => value_to_mir(&v),
        Err(msg) => Err(msg), // o `Err` da stdlib embute o código E05xx (fallback honesto)
    }
}

/// Avalia `recv.method(args)` para um receptor `Object` reusando `call_method`. Espelha
/// `ayize_rt_method`. FASE 1: o lowering não emite `StdMethod` (só Fase 2), mas o caminho existe.
fn eval_std_method(
    program: &MirProgram,
    recv: &MirValue,
    name: &str,
    args: &[MirValue],
) -> Result<MirValue, String> {
    use ayize_interp::Value as V;
    let rv = mir_to_value(recv);
    // Os args marshalam para `Value`; um `MirValue::Closure` (callback de ordem superior, AEP-0022
    // Fase 3) vira um `Value::NativeClosure` (trampolim) que re-entra `eval_function` — espelha o
    // trampolim nativo da ponte. O `MirProgram` vive durante toda a chamada síncrona (a closure não
    // escapa do `dispatch_builtin_method`), por isso o ponteiro cru é válido enquanto o thunk corre.
    let argv: Vec<V> = args.iter().map(|a| mir_arg_to_value(program, a)).collect();
    if let V::Object { type_name, data } = &rv {
        return match ayize_interp::modules::call_method(type_name, name, data, &argv) {
            Some(Ok(v)) => value_to_mir(&v),
            Some(Err(msg)) => Err(msg),
            None => Err(format!("E0542 `{type_name}` has no method `{name}`")),
        };
    }
    // Funções de ordem superior de colecção (lista/conjunto/mapa) — o MESMO despacho do interpretador.
    if matches!(rv, V::List(_) | V::Set(_) | V::Map(_) | V::Str(_) | V::Bytes(_)) {
        return match ayize_interp::eval::dispatch_builtin_method(&rv, name, &argv) {
            Ok(v) => value_to_mir(&v),
            Err(msg) => Err(msg),
        };
    }
    Err("E0598 stdlib method on a non-object receiver (Phase 2)".to_string())
}

/// Marshala um `MirValue` arg → `Value`, com o caso especial do callback (`MirValue::Closure` →
/// `Value::NativeClosure` trampolim que re-entra `eval_function`). É o análogo, no oráculo MIR, do
/// trampolim nativo da ponte (`ayize-rt-std`). O `program` é capturado por ponteiro cru — válido
/// porque a HOF chama o callback de forma SÍNCRONA (a closure nunca escapa desta chamada).
fn mir_arg_to_value(program: &MirProgram, v: &MirValue) -> ayize_interp::Value {
    use ayize_interp::value::NativeClosure;
    use ayize_interp::Value as V;
    if let MirValue::Closure { lifted_fn, captures } = v {
        let lifted_fn = *lifted_fn;
        let captures2 = captures.clone();
        let prog_ptr = program as *const MirProgram as usize;
        let thunk = move |cargs: &[V]| -> Result<V, String> {
            // SAFETY: `prog_ptr` aponta para o `MirProgram` que está vivo enquanto a HOF síncrona
            // corre (o callback não escapa de `dispatch_builtin_method`).
            let program: &MirProgram = unsafe { &*(prog_ptr as *const MirProgram) };
            let lifted = &program.functions[lifted_fn as usize];
            let margs: Vec<MirValue> = cargs.iter().map(value_to_mir).collect::<Result<_, _>>()?;
            match eval_function(program, lifted, margs, &captures2) {
                Ok(r) => Ok(mir_to_value(&r)),
                Err(e) => Err(e),
            }
        };
        // O interpretador da MIR não tem `fn_ptr` nativo → NÃO-snapshotável (fn_ptr=0): só corre
        // same-thread via o `thunk` (nunca atravessa para uma worker).
        return V::NativeClosure(Rc::new(NativeClosure {
            thunk: Box::new(thunk),
            fn_ptr: 0,
            captures: Vec::new(),
            // `-1`: aridade desconhecida — irrelevante, pois fn_ptr=0 ⇒ só corre same-thread via o
            // `thunk` (que valida a aridade ele próprio); nunca atravessa para uma worker.
            arity: -1,
            held: None,
        }));
    }
    mir_to_value(v)
}
