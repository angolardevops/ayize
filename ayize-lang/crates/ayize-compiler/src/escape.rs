//! Os structs só com escalares que não podem ficar na pilha, embora não saiam da função que os cria.
//!
//! O caminho rápido guarda o struct num `alloca` e passa-o por ponteiro. Falha em dois casos:
//!
//! - **O struct passa a valor dinâmico** (`[a]`, um retorno sem tipo, uma captura): `StructBoxDyn` copia-o, e uma
//!   mutação de um lado não se vê do outro. Se ninguém muta um struct desse tipo, a cópia não se nota.
//! - **O struct é criado num ciclo**, por um `P { … }` ou por uma função que o devolve (ver `returned`), e não há um
//!   limite para os das voltas anteriores que ainda se usam (`if c { old = p }`). Os `alloca` são por chamada e não por
//!   volta, para um ciclo não gastar pilha: um chega se o anterior já não se usa, e com `old = p` são dois, à vez (ver
//!   [`slots`]).
//!
//! A decisão é por tipo, como em `tail`: a representação de um struct é a mesma em todo o programa.

use crate::liveness::{for_each_operand, for_each_ref_operand, successors};
use crate::mir::{Inst, LocalId, MirFunction, MirProgram, Ty, ValueId};
use std::collections::{HashMap, HashSet};

pub(crate) fn structs(p: &MirProgram) -> HashSet<u32> {
    let mut out = HashSet::new();
    let mutated = mutated(p);
    for f in &p.functions {
        for block in &f.blocks {
            for inst in &block.insts {
                match inst {
                    Inst::StructBoxDyn { struct_idx, .. } if mutated.contains(struct_idx) => {
                        out.insert(*struct_idx);
                    }
                    _ => {
                        if let Some(s) = makes(p, inst).filter(|s| !out.contains(s)) {
                            if slots(p, f, inst).is_none() {
                                out.insert(s);
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

/// Os structs de que alguma função muda um campo. De um valor dinâmico só se sabe o nome do campo.
fn mutated(p: &MirProgram) -> HashSet<u32> {
    let mut out = HashSet::new();
    for f in &p.functions {
        for inst in f.blocks.iter().flat_map(|b| &b.insts) {
            match inst {
                Inst::StructSet { base, .. } => {
                    if let Ty::Struct(s) = f.type_of(*base) {
                        out.insert(*s);
                    }
                }
                Inst::DynSetField { name, .. } => {
                    let has = |s: &crate::mir::MirStruct| s.fields.iter().any(|(n, _)| n == name);
                    out.extend((0u32..).zip(&p.structs).filter(|(_, s)| has(s)).map(|(i, _)| i));
                }
                _ => {}
            }
        }
    }
    out
}

/// O struct da pilha que `inst` põe num lugar desta função: um `P { … }`, ou uma chamada que devolve um novo.
fn makes(p: &MirProgram, inst: &Inst) -> Option<u32> {
    let s = match inst {
        Inst::StructMake { struct_idx, .. } => *struct_idx,
        Inst::Call { func, ret_ty: Ty::Struct(s), .. } if p.functions[*func as usize].returned.fresh => *s,
        _ => return None,
    };
    (!p.structs[s as usize].is_heap()).then_some(s)
}

/// Quantos lugares da pilha precisa o struct que `make` cria: um, mais os das voltas anteriores do ciclo que ainda
/// se podem ler. `None`: não há um limite pequeno, e o struct tem de ir para o heap.
pub(crate) fn slots(p: &MirProgram, f: &MirFunction, make: &Inst) -> Option<u32> {
    let (b, i) = f.blocks.iter().enumerate().find_map(|(b, x)| Some((b, x.insts.iter().position(|y| std::ptr::eq(y, make))?)))?;
    let made = f.blocks[b].inst_ids[i];
    // A idade do struct mais velho que cada local ou valor pode ter, à entrada de cada bloco.
    let mut at: Vec<Ages> = vec![Ages::new(); f.blocks.len()];
    let mut work: Vec<usize> = (0..f.blocks.len()).rev().collect();
    while let Some(x) = work.pop() {
        let mut ages = at[x].clone();
        step(p, f, x, f.blocks[x].insts.len(), made, &mut ages);
        for s in successors(&f.blocks[x].term) {
            let mut grew = false;
            for (place, age) in &ages {
                if at[s].get(place).is_none_or(|old| old < age) {
                    at[s].insert(*place, *age);
                    grew = true;
                }
            }
            if grew {
                work.push(s);
            }
        }
    }
    let mut ages = std::mem::take(&mut at[b]);
    step(p, f, b, i, made, &mut ages);
    // O resultado de outra volta não conta: é trocado agora. E uma chamada pode ler, nos argumentos, o lugar que lhe
    // damos para o resultado: só lá escreve ao acabar.
    ages.remove(&Place::Value(made));
    let from = if matches!(make, Inst::Call { .. }) { i + 1 } else { i };
    match ages.into_iter().filter(|(place, _)| read_later(f, b, from, *place)).map(|(_, age)| age).max() {
        None => Some(1),
        Some(OLD) => None,
        Some(age) => Some((age + 2).next_power_of_two()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Place {
    Local(LocalId),
    Value(ValueId),
}

/// 0 é o último struct criado, 1 o anterior. A partir de `OLD` deixa de se contar.
type Ages = HashMap<Place, u32>;
const OLD: u32 = 3;

/// Passa `ages` pelas primeiras `n` instruções do bloco `b`.
fn step(p: &MirProgram, f: &MirFunction, b: usize, n: usize, made: ValueId, ages: &mut Ages) {
    for (inst, id) in f.blocks[b].insts[..n].iter().zip(&f.blocks[b].inst_ids) {
        let (to, age) = match inst {
            _ if *id == made => {
                ages.values_mut().for_each(|a| *a = OLD.min(*a + 1));
                (Place::Value(*id), Some(passed(p, inst, ages).unwrap_or(0)))
            }
            Inst::Store { local, val } => (Place::Local(*local), ages.get(&Place::Value(*val)).copied()),
            Inst::Load(l) => (Place::Value(*id), ages.get(&Place::Local(*l)).copied()),
            Inst::Call { .. } if f.type_of(*id) == f.type_of(made) => (Place::Value(*id), passed(p, inst, ages)),
            _ => continue,
        };
        match age {
            Some(a) => ages.insert(to, a),
            None => ages.remove(&to),
        };
    }
}

/// A idade do struct que uma chamada devolve, se for um dos que recebeu.
fn passed(p: &MirProgram, inst: &Inst, ages: &Ages) -> Option<u32> {
    match inst {
        Inst::Call { func, args, .. } if p.functions[*func as usize].returned.given => {
            args.iter().filter_map(|a| ages.get(&Place::Value(*a)).copied()).max()
        }
        _ => None,
    }
}

/// Se, a partir de `(b, i)`, há um caminho que lê `place` antes de lá se escrever outra coisa.
fn read_later(f: &MirFunction, b: usize, i: usize, place: Place) -> bool {
    let mut seen = vec![false; f.blocks.len()];
    let mut work = vec![(b, i)];
    'path: while let Some((bi, from)) = work.pop() {
        let block = &f.blocks[bi];
        for (inst, id) in block.insts[from..].iter().zip(&block.inst_ids[from..]) {
            let mut read = matches!(inst, Inst::Load(l) if place == Place::Local(*l));
            for_each_operand(inst, &mut |v| read |= place == Place::Value(v));
            if read {
                return true;
            }
            if place == Place::Value(*id) || matches!(inst, Inst::Store { local, .. } if place == Place::Local(*local)) {
                continue 'path;
            }
        }
        let mut read = false;
        for_each_ref_operand(&block.term, &mut |v| read |= place == Place::Value(v));
        if read {
            return true;
        }
        for s in successors(&block.term) {
            if !std::mem::replace(&mut seen[s], true) {
                work.push((s, 0));
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    /// Se o struct `P` de `src` vai para o heap.
    fn on_heap(src: &str) -> bool {
        let mir = crate::compile_to_mir(src).expect("programa válido");
        assert!(!mir.has_unsupported(), "devia compilar:\n{src}");
        mir.structs[0].is_heap()
    }

    #[test]
    fn so_vai_para_o_heap_o_que_se_muta_e_partilha() {
        let shared = |more: &str| on_heap(&format!("struct P {{ x: int }}\nfn main() {{ let a = P {{ x: 1 }}  let xs = [a]  {more}  print(xs[0].x + a.x) }}"));
        assert!(shared("a.x = 2"));
        assert!(shared("xs[0].x = 2"));
        assert!(!shared(""));
        assert!(!on_heap("struct P { x: int }\nfn main() { let a = P { x: 1 }  a.x = 2  print(a.x) }"));
    }

    #[test]
    fn num_ciclo_so_vai_para_o_heap_se_nao_houver_limite() {
        let turn = |body: &str| {
            on_heap(&format!("struct P {{ x: int }}\nfn main() {{ let mut p = P {{ x: 0 }}  let mut s = 0  for i in 0..9 {{ {body} }}  print(s + p.x) }}"))
        };
        assert!(!turn("p = P { x: p.x + i }"));
        assert!(!turn("let q = P { x: p.x + i }  s = s + q.x  p = q"));
        assert!(!turn("let q = P { x: i }  s = s + q.x - p.x  p = q"));
        assert!(turn("let q = P { x: i }  s = s + q.x - p.x  if i % 2 == 0 { p = q }"));
    }

    #[test]
    fn um_struct_devolvido_segue_a_mesma_regra() {
        let turn = |body: &str| {
            on_heap(&format!("struct P {{ x: int }}\nfn step(p: P) -> P {{ return P {{ x: p.x + 1 }} }}\nfn main() {{ let mut p = P {{ x: 0 }}  let mut s = 0  for i in 0..9 {{ {body} }}  print(s + p.x) }}"))
        };
        assert!(!turn("p = step(p)  s = s + i"));
        assert!(!turn("let q = step(p)  s = s + q.x - p.x + i  p = q"));
        assert!(turn("let q = step(p)  s = s + q.x - p.x  if i % 2 == 0 { p = q }"));
    }
}
