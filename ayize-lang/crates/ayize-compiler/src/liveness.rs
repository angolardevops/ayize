//! Vida dos valores da MIR que **atravessam blocos** — a base da disciplina de refcount do codegen.
//!
//! O codegen liberta os temporários-donos no fim do bloco onde nasceram. Isso só chega enquanto
//! uma expressão couber num bloco: `?`, `&&`/`||`, `unwrap_or` e `match` abrem blocos a MEIO da
//! expressão, por isso em `h("ab" + q, g(1)?)` a string nasce num bloco e é usada noutro — já
//! depois do release. Esta análise diz, para cada valor nessas condições, onde ele morre, para o
//! codegen o libertar aí: nem antes do último uso, nem só no fim da função (um laço cresceria).
//!
//! Fica fora do `llvm.rs` para ser testável no build base, sem a feature `llvm`.

use crate::mir::{BlockId, Inst, MirFunction, Terminator, ValueId};

/// Onde libertar os valores que atravessam blocos. Pressupõe SSA estrita (a definição domina os
/// usos), que o *lowering* garante.
///
/// Um ponto de `at_entry` pode ser alcançado por um caminho onde o valor já foi libertado ou nunca
/// foi criado. Quem consome isto tem de guardar o valor num slot nulo à partida e anulá-lo em cada
/// release, para o segundo ser um no-op.
#[derive(Debug, Default, PartialEq)]
pub struct CrossBlock {
    /// Os valores usados num bloco diferente daquele que os define, por ordem de `ValueId`.
    pub values: Vec<ValueId>,
    /// Por bloco: valores a libertar à entrada (vivos num predecessor, mortos aqui). É o caso do
    /// ramo de erro do `?`.
    pub at_entry: Vec<Vec<ValueId>>,
    /// Por bloco: valores cujo último uso é neste bloco, a libertar antes do terminador.
    pub at_exit: Vec<Vec<ValueId>>,
}

impl CrossBlock {
    /// Analisa `f`, considerando só os valores para os quais `tracked` é verdadeiro (os refcontados).
    pub fn analyse(f: &MirFunction, tracked: impl Fn(ValueId) -> bool) -> Self {
        let n = f.blocks.len();
        let mut def_block: Vec<Option<usize>> = vec![None; f.value_types.len()];
        for (bi, b) in f.blocks.iter().enumerate() {
            for id in &b.inst_ids {
                def_block[id.0 as usize] = Some(bi);
            }
        }

        // os blocos que usam cada valor FORA do bloco que o define.
        let mut outside_uses: Vec<Vec<usize>> = vec![Vec::new(); f.value_types.len()];
        for (bi, b) in f.blocks.iter().enumerate() {
            let mut note = |v: ValueId| {
                if def_block[v.0 as usize] != Some(bi) && tracked(v) {
                    outside_uses[v.0 as usize].push(bi);
                }
            };
            for inst in &b.insts {
                for_each_operand(inst, &mut note);
            }
            for_each_ref_operand(&b.term, &mut note);
        }

        let mut out = CrossBlock {
            values: Vec::new(),
            at_entry: vec![Vec::new(); n],
            at_exit: vec![Vec::new(); n],
        };
        if outside_uses.iter().all(Vec::is_empty) {
            return out; // o caso comum: nenhuma expressão abre blocos a meio com um valor pendente
        }

        let succs: Vec<Vec<usize>> = f.blocks.iter().map(|b| successors(&b.term)).collect();
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (bi, ss) in succs.iter().enumerate() {
            for &s in ss {
                preds[s].push(bi);
            }
        }

        for (vi, uses) in outside_uses.into_iter().enumerate() {
            let Some(def) = def_block[vi] else { continue };
            if uses.is_empty() {
                continue;
            }
            let v = ValueId(vi as u32);
            out.values.push(v);

            // vivo à entrada: dos usos para trás, até à definição.
            let mut live_in = vec![false; n];
            let mut work = uses;
            while let Some(b) = work.pop() {
                if b == def || live_in[b] {
                    continue;
                }
                live_in[b] = true;
                work.extend(&preds[b]);
            }

            for b in 0..n {
                let live_out = succs[b].iter().any(|&s| live_in[s]);
                if (live_in[b] || b == def) && !live_out {
                    out.at_exit[b].push(v);
                }
                // `live_out` do predecessor implica que ele detém o valor (o vivo só nasce em `def`).
                let held_by_pred = || preds[b].iter().any(|&p| succs[p].iter().any(|&s| live_in[s]));
                if !live_in[b] && held_by_pred() {
                    out.at_entry[b].push(v);
                }
            }
        }
        out
    }
}

/// Visita os operandos de um terminador que podem ser refcontados ou structs (uma condição nunca o é).
pub(crate) fn for_each_ref_operand(t: &Terminator, f: &mut impl FnMut(ValueId)) {
    match t {
        Terminator::Ret(Some(v)) => f(*v),
        Terminator::Again { args } | Terminator::TailCall { args, .. } => args.iter().copied().for_each(f),
        Terminator::TailClosure { callee, args, .. } => {
            f(*callee);
            args.iter().copied().for_each(f);
        }
        _ => {}
    }
}

/// Os blocos para onde um terminador pode saltar.
pub(crate) fn successors(t: &Terminator) -> Vec<usize> {
    let ix = |b: &BlockId| b.0 as usize;
    match t {
        Terminator::Br(b) => vec![ix(b)],
        Terminator::CondBr { then_blk, else_blk, .. } => vec![ix(then_blk), ix(else_blk)],
        Terminator::Switch { cases, default, .. } => {
            cases.iter().map(|(_, b)| ix(b)).chain([ix(default)]).collect()
        }
        // O início não vê nada do que estava vivo: `Again` recomeça com tudo largado.
        Terminator::Again { .. } | Terminator::TailCall { .. } | Terminator::TailClosure { .. } => Vec::new(),
        Terminator::Ret(_) | Terminator::Unset => Vec::new(),
    }
}

/// Visita os operandos de uma instrução. Exaustivo de propósito (sem `_`): uma instrução nova que
/// aqui faltasse seria um uso invisível, isto é, um valor libertado cedo de mais.
pub(crate) fn for_each_operand(inst: &Inst, f: &mut impl FnMut(ValueId)) {
    match inst {
        Inst::ConstInt(_)
        | Inst::ConstFloat(_)
        | Inst::ConstBool(_)
        | Inst::Load(_)
        | Inst::StrConst(_)
        | Inst::BytesConst(_)
        | Inst::BoxNil
        | Inst::Capture { .. }
        | Inst::MatchFail
        | Inst::Unsupported => {}

        Inst::Binary { lhs, rhs, .. }
        | Inst::Cmp { lhs, rhs, .. }
        | Inst::StrConcat { lhs, rhs }
        | Inst::StrEq { lhs, rhs, .. }
        | Inst::DynBinary { lhs, rhs, .. }
        | Inst::DynCmp { lhs, rhs, .. } => {
            f(*lhs);
            f(*rhs);
        }

        Inst::IntToFloat(v)
        | Inst::Unary { val: v, .. }
        | Inst::Store { val: v, .. }
        | Inst::StructGet { base: v, .. }
        | Inst::TupleExtract { base: v, .. }
        | Inst::BytesLen { bytes: v }
        | Inst::ToStr { value: v, .. }
        | Inst::Print { value: v, .. }
        | Inst::ListLen { list: v }
        | Inst::Box { value: v, .. }
        | Inst::Unbox { value: v, .. }
        | Inst::DynUnary { val: v, .. }
        | Inst::DynPrint { value: v }
        | Inst::DynTruthy { value: v }
        | Inst::DynToStr { value: v }
        | Inst::DynListLen { list: v }
        | Inst::DynListPop { list: v }
        | Inst::ResultOk { value: v }
        | Inst::ResultErr { value: v }
        | Inst::ResultIsOk { value: v }
        | Inst::ResultPayload { value: v }
        | Inst::MapLen { map: v }
        | Inst::MapKeysValues { map: v, .. }
        | Inst::SetLen { set: v }
        | Inst::SetToList { set: v }
        | Inst::EnumVariant { value: v }
        | Inst::EnumField { value: v, .. }
        | Inst::DynField { base: v, .. }
        | Inst::StructBoxDyn { base: v, .. }
        | Inst::DynTupleGet { base: v, .. }
        | Inst::ScalarListToDyn { list: v, .. } => f(*v),

        Inst::StructSet { base, val, .. } | Inst::DynSetField { base, val, .. } => {
            f(*base);
            f(*val);
        }
        Inst::BytesGet { bytes, index } => {
            f(*bytes);
            f(*index);
        }
        Inst::BytesSlice { bytes, start, end, .. } => {
            f(*bytes);
            f(*start);
            f(*end);
        }
        Inst::ListGet { list, index, .. } | Inst::DynListGet { list, index } => {
            f(*list);
            f(*index);
        }
        Inst::ListPush { list, value, .. } | Inst::DynListPush { list, value } => {
            f(*list);
            f(*value);
        }
        Inst::ListSet { list, index, value, .. } | Inst::DynListSet { list, index, value } => {
            f(*list);
            f(*index);
            f(*value);
        }
        Inst::MapGet { map, key }
        | Inst::MapGetOrNil { map, key }
        | Inst::MapContains { map, key }
        | Inst::MapRemove { map, key } => {
            f(*map);
            f(*key);
        }
        Inst::MapInsert { map, key, value } => {
            f(*map);
            f(*key);
            f(*value);
        }
        Inst::MapKeyAt { map, index } => {
            f(*map);
            f(*index);
        }
        Inst::SetAdd { set, value }
        | Inst::SetContains { set, value }
        | Inst::SetRemove { set, value } => {
            f(*set);
            f(*value);
        }
        Inst::SetBinOp { set, other, .. } => {
            f(*set);
            f(*other);
        }
        Inst::SetElemAt { set, index } => {
            f(*set);
            f(*index);
        }

        Inst::MapNew { pairs } => {
            for (k, v) in pairs {
                f(*k);
                f(*v);
            }
        }
        Inst::StructMake { fields: vs, .. }
        | Inst::TupleMake { elems: vs }
        | Inst::ListNew { elems: vs, .. }
        | Inst::DynListNew { elems: vs }
        | Inst::SetNew { elems: vs }
        | Inst::EnumNew { args: vs, .. }
        | Inst::ClosureNew { captures: vs, .. }
        | Inst::Call { args: vs, .. }
        | Inst::StdCall { args: vs, .. } => vs.iter().copied().for_each(f),
        Inst::ClosureCall { callee: v, args } | Inst::StdMethod { recv: v, args, .. } => {
            f(*v);
            args.iter().copied().for_each(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mir::{FnBuilder, Ty};

    fn all(f: &MirFunction) -> CrossBlock {
        CrossBlock::analyse(f, |v| matches!(f.type_of(v), Ty::Str))
    }

    /// `s` nasce em bb0; bb1 usa-o, bb2 (a saída antecipada) não.
    #[test]
    fn liberta_no_ultimo_uso_e_a_entrada_do_ramo_que_nao_usa() {
        let mut b = FnBuilder::new("t".into(), vec![], Ty::Unit);
        let s = b.emit(Inst::StrConst(b"a".to_vec()), Ty::Str);
        let cond = b.emit(Inst::ConstBool(true), Ty::Bool);
        let (ok, err) = (b.new_block(), b.new_block());
        b.terminate(Terminator::CondBr { cond, then_blk: ok, else_blk: err });
        b.switch_to(ok);
        b.emit_print(s, Ty::Str);
        b.terminate(Terminator::Ret(None));
        b.switch_to(err);
        b.terminate(Terminator::Ret(None));

        let x = all(&b.finish());
        assert_eq!(x.values, vec![s]);
        assert_eq!(x.at_exit, vec![vec![], vec![s], vec![]]);
        assert_eq!(x.at_entry, vec![vec![], vec![], vec![s]]);
    }

    /// O valor sobrevive aos dois braços de um diamante e morre na junção: um só release.
    #[test]
    fn diamante_liberta_uma_vez_na_juncao() {
        let mut b = FnBuilder::new("t".into(), vec![], Ty::Unit);
        let s = b.emit(Inst::StrConst(b"a".to_vec()), Ty::Str);
        let cond = b.emit(Inst::ConstBool(true), Ty::Bool);
        let (l, r, join) = (b.new_block(), b.new_block(), b.new_block());
        b.terminate(Terminator::CondBr { cond, then_blk: l, else_blk: r });
        for side in [l, r] {
            b.switch_to(side);
            b.terminate(Terminator::Br(join));
        }
        b.switch_to(join);
        b.emit_print(s, Ty::Str);
        b.terminate(Terminator::Ret(None));

        let x = all(&b.finish());
        assert_eq!(x.at_exit, vec![vec![], vec![], vec![], vec![s]]);
        assert!(x.at_entry.iter().all(Vec::is_empty));
    }

    /// Num laço, o valor de cada iteração morre dentro dela (não à saída da função).
    #[test]
    fn laco_liberta_em_cada_iteracao() {
        let mut b = FnBuilder::new("t".into(), vec![], Ty::Unit);
        let (body, tail, exit) = (b.new_block(), b.new_block(), b.new_block());
        b.terminate(Terminator::Br(body));
        b.switch_to(body);
        let s = b.emit(Inst::StrConst(b"a".to_vec()), Ty::Str);
        let cond = b.emit(Inst::ConstBool(true), Ty::Bool);
        b.terminate(Terminator::CondBr { cond, then_blk: tail, else_blk: body });
        b.switch_to(tail);
        b.emit_print(s, Ty::Str);
        b.terminate(Terminator::CondBr { cond, then_blk: body, else_blk: exit });
        b.switch_to(exit);
        b.terminate(Terminator::Ret(None));

        let x = all(&b.finish());
        assert_eq!(x.at_exit, vec![vec![], vec![], vec![s], vec![]]);
        // `body` volta a si próprio com o valor da iteração anterior ainda detido.
        assert_eq!(x.at_entry, vec![vec![], vec![s], vec![], vec![]]);
    }

    #[test]
    fn valor_usado_so_no_seu_bloco_nao_e_seguido() {
        let mut b = FnBuilder::new("t".into(), vec![], Ty::Unit);
        let s = b.emit(Inst::StrConst(b"a".to_vec()), Ty::Str);
        b.emit_print(s, Ty::Str);
        b.terminate(Terminator::Ret(None));
        assert!(all(&b.finish()).values.is_empty());
    }
}
