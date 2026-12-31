//! Chamadas em posição de cauda no nativo (AEP-0059).
//!
//! A pilha só cresce sem limite se uma cadeia de chamadas em cauda puder voltar à mesma função: sem um
//! ciclo, a cadeia é no máximo tão comprida como o programa. Por isso este passo só mexe nas chamadas que
//! fazem parte de um ciclo, e as outras ficam as chamadas normais que eram, com o mesmo desempenho.
//!
//! - A função chama-se a si própria: [`Terminator::Again`], um salto para o início.
//! - Chama outra: [`Terminator::TailCall`] ou [`Terminator::TailClosure`], que o codegen emite com `musttail`.
//!
//! De uma closure não se sabe que código corre, por isso conta como podendo ser qualquer uma com aquele
//! número de parâmetros. O que não se consegue garantir fica em `MirProgram::tail_refused`: o JIT cai no
//! interpretador e o AOT dá erro. Nunca se faz em silêncio uma chamada que gasta pilha.

use crate::mir::{Inst, LocalId, MirFunction, MirProgram, TailRefused, Terminator, Ty, ValueId};
use std::collections::HashSet;

/// O resultado de um `match` com valor passa por um local com este nome.
pub(crate) const MATCH_RESULT: &str = "__mv_r";

/// Uma chamada em posição de cauda.
struct Site {
    f: usize,
    block: usize,
    inst: usize,
    /// O retorno anotado de um lambda, se o resultado é conferido com ele antes de sair.
    owes: Option<Ty>,
    to: To,
}

enum To {
    Me,
    /// As funções que podem estar do outro lado.
    Others(Vec<usize>),
}

/// Trata as chamadas em cauda de `p`. Devolve os structs que têm de passar para o heap: os que morriam com o
/// frame que um `return` ou uma chamada em cauda deita fora, e os de `escape`. Nesse caso `p` não mudou, e tem
/// de ser refeito.
pub(crate) fn lower(p: &mut MirProgram) -> HashSet<u32> {
    if p.has_unsupported() {
        return HashSet::new();
    }
    let sites: Vec<Site> = (0..p.functions.len()).flat_map(|f| sites(p, f)).collect();
    let mut edges = vec![Vec::new(); p.functions.len()];
    for s in &sites {
        if let To::Others(gs) = &s.to {
            edges[s.f].extend(gs.iter().copied());
        }
    }
    let reach: Vec<Vec<bool>> = (0..edges.len()).map(|f| reachable(&edges, f)).collect();
    let cyclic: Vec<Site> = sites
        .into_iter()
        .filter(|s| match &s.to {
            To::Me => true,
            To::Others(gs) => gs.iter().any(|&g| reach[g][s.f]),
        })
        .collect();

    let mut heap: HashSet<u32> = cyclic.iter().flat_map(|s| dying_structs(p, s)).collect();
    heap.extend(p.functions.iter().flat_map(|f| returned_structs(p, f)));
    heap.extend(crate::escape::structs(p));
    if !heap.is_empty() {
        return heap;
    }
    for s in cyclic {
        convert(p, s);
    }
    HashSet::new()
}

/// `r[g]`: se `g` é `from` ou se chega lá por chamadas em cauda.
fn reachable(edges: &[Vec<usize>], from: usize) -> Vec<bool> {
    let mut seen = vec![false; edges.len()];
    let mut work = vec![from];
    while let Some(f) = work.pop() {
        if !std::mem::replace(&mut seen[f], true) {
            work.extend(&edges[f]);
        }
    }
    seen
}

fn sites(p: &MirProgram, fi: usize) -> Vec<Site> {
    let f = &p.functions[fi];
    let mut out = Vec::new();
    for (block, b) in f.blocks.iter().enumerate() {
        let Some(inst) = b.insts.iter().rposition(|i| matches!(i, Inst::Call { .. } | Inst::ClosureCall { .. })) else {
            continue;
        };
        let Some(owes) = gives_result(f, block, inst) else { continue };
        let to = match &b.insts[inst] {
            Inst::Call { func, .. } if *func as usize == fi => To::Me,
            Inst::Call { func, .. } => To::Others(vec![*func as usize]),
            Inst::ClosureCall { callee, args } if args.len() == f.params.len() && is_me(f, *callee) => To::Me,
            Inst::ClosureCall { args, .. } => To::Others(
                (0..p.functions.len())
                    .filter(|&g| p.functions[g].lifted_captures.is_some() && p.functions[g].params.len() == args.len())
                    .collect(),
            ),
            _ => continue,
        };
        out.push(Site { f: fi, block, inst, owes, to });
    }
    out
}

/// Se o valor de `inst` sai da função sem mais nada, e o tipo com que antes é conferido. Segue-o pelo resultado de um
/// `match`, mas não por um `let`: `let r = f(x)  return r` não é uma chamada em cauda.
fn gives_result(f: &MirFunction, mut block: usize, inst: usize) -> Option<Option<Ty>> {
    let mut v = f.blocks[block].inst_ids[inst];
    let mut from = inst + 1;
    let mut slot: Option<LocalId> = None;
    let mut owes = None;
    for _ in 0..=f.blocks.len() {
        let b = &f.blocks[block];
        for (i, id) in b.insts[from..].iter().zip(&b.inst_ids[from..]) {
            match i {
                Inst::Store { local, val } if *val == v && f.locals[local.0 as usize].name == MATCH_RESULT => slot = Some(*local),
                Inst::Load(l) if slot == Some(*l) => v = *id,
                Inst::Unbox { value, to_ty } if *value == v => owes = Some(to_ty.clone()),
                _ => return None,
            }
        }
        match &b.term {
            Terminator::Ret(Some(r)) if *r == v => return Some(owes),
            Terminator::Br(next) => (block, from) = (next.0 as usize, 0),
            _ => return None,
        }
    }
    None
}

/// Se `v` é a própria função local, que o prólogo guardou e ninguém trocou.
fn is_me(f: &MirFunction, v: ValueId) -> bool {
    let Some(me) = f.me else { return false };
    matches!(defines(f, v), Some(Inst::Load(l)) if *l == me) && stores(f, me) == 1
}

fn defines(f: &MirFunction, v: ValueId) -> Option<&Inst> {
    f.blocks.iter().find_map(|b| b.inst_ids.iter().position(|id| *id == v).map(|i| &b.insts[i]))
}

fn stores(f: &MirFunction, l: LocalId) -> usize {
    f.blocks.iter().flat_map(|b| &b.insts).filter(|i| matches!(i, Inst::Store { local, .. } if *local == l)).count()
}

/// Os structs só com números vivem no frame de quem os cria. Os que `s` passa e não vieram, tal como estão,
/// de quem chamou esta função têm de ir para o heap.
fn dying_structs(p: &MirProgram, s: &Site) -> Vec<u32> {
    let f = &p.functions[s.f];
    let Inst::Call { args, .. } = &f.blocks[s.block].insts[s.inst] else { return Vec::new() };
    args.iter().filter_map(|v| dies_with_frame(p, f, *v)).collect()
}

/// O mesmo para os que `f` devolve: quem chama ficava com um ponteiro para um frame que já acabou.
fn returned_structs(p: &MirProgram, f: &MirFunction) -> Vec<u32> {
    f.blocks
        .iter()
        .filter_map(|b| match &b.term {
            Terminator::Ret(Some(v)) => dies_with_frame(p, f, *v),
            _ => None,
        })
        .collect()
}

/// O struct de `v`, se pode viver no frame de `f`: não está no heap, nem é um parâmetro que ninguém trocou.
fn dies_with_frame(p: &MirProgram, f: &MirFunction, v: ValueId) -> Option<u32> {
    let Ty::Struct(i) = f.type_of(v) else { return None };
    let handed_down = matches!(defines(f, v), Some(Inst::Load(l)) if (l.0 as usize) < f.params.len() && stores(f, *l) == 0);
    (!p.structs[*i as usize].is_heap() && !handed_down).then_some(*i)
}

fn convert(p: &mut MirProgram, s: Site) {
    let refused = match &s.to {
        To::Me => None,
        To::Others(_) if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) => {
            Some("this processor has no guaranteed tail calls to another function")
        }
        To::Others(gs) => {
            let main = p.func_idx.get("main").map(|i| *i as usize);
            (main == Some(s.f) || gs.iter().any(|g| Some(*g) == main)).then_some("`main` is part of the cycle")
        }
    };
    let f = &mut p.functions[s.f];
    if let Some(why) = refused {
        let at = f.call_at.iter().find(|(v, _)| *v == f.blocks[s.block].inst_ids[s.inst]).map_or(0, |(_, at)| *at);
        p.tail_refused.get_or_insert(TailRefused { func: f.name.clone(), at, why });
        return;
    }
    let b = &mut f.blocks[s.block];
    let call = b.insts[s.inst].clone();
    b.insts.truncate(s.inst);
    b.inst_ids.truncate(s.inst);
    let lifted = f.lifted_captures.is_some();
    b.term = match (call, &s.to) {
        (Inst::Call { args, .. } | Inst::ClosureCall { args, .. }, To::Me) => Terminator::Again { args },
        (Inst::Call { func, args, .. }, _) => Terminator::TailCall { func, args, owes: s.owes },
        (Inst::ClosureCall { callee, args }, _) => Terminator::TailClosure { callee, args, owes: s.owes },
        _ => return,
    };
    if let To::Others(gs) = s.to {
        p.tail_closures |= lifted || matches!(p.functions[s.f].blocks[s.block].term, Terminator::TailClosure { .. });
        p.functions[s.f].tail = true;
        for g in gs {
            p.functions[g].tail = true;
        }
    }
    // As closures chamam-se por um endereço: ou todas têm a mesma convenção, ou nenhuma.
    if p.tail_closures {
        p.functions.iter_mut().filter(|f| f.lifted_captures.is_some()).for_each(|f| f.tail = true);
    }
}
