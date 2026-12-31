//! De onde vem o struct que uma função devolve.
//!
//! Um struct só com escalares vive num `alloca` e circula por ponteiro, por isso o que uma função cria morre com o
//! frame dela. Para o devolver sem ir ao heap, quem chama reserva o lugar e passa-o num parâmetro a mais (`out`): o
//! `return` copia o struct para lá. Nada mais no frame que acaba pode ainda apontar para o original, por isso a cópia
//! não se nota.
//!
//! Um struct que veio de um parâmetro é outra coisa: quem chama já o tem, e copiá-lo separava os dois nomes. Esse
//! devolve-se pelo mesmo ponteiro. Quando a função pode fazer as duas coisas, o `return` compara o ponteiro com os
//! dos parâmetros.

use crate::mir::{Inst, LocalId, MirFunction, MirProgram, Terminator, Ty, ValueId};
use std::collections::{HashMap, HashSet};

/// O que uma função que devolve um struct da pilha pode devolver. Tudo a `false` nas outras funções.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Returned {
    /// Um struct criado nela, ou numa função que ela chamou: precisa de `out`.
    pub fresh: bool,
    /// Um struct que recebeu.
    pub given: bool,
    /// Um struct de que não se sabe a origem: o tipo tem de ir para o heap.
    unknown: bool,
}

/// Preenche `MirFunction::returned` em todo o programa. Devolve os structs que não se podem devolver assim.
pub(crate) fn analyse(p: &mut MirProgram) -> HashSet<u32> {
    let on_stack: Vec<(usize, u32)> = p
        .functions
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match f.ret {
            Ty::Struct(s) if !p.structs[s as usize].is_heap() => Some((i, s)),
            _ => None,
        })
        .collect();
    // Uma função devolve também o que as outras lhe devolvem: repete-se até nada mudar.
    loop {
        let mut changed = false;
        for &(i, _) in &on_stack {
            let now = origins(p, &p.functions[i]);
            changed |= std::mem::replace(&mut p.functions[i].returned, now) != now;
        }
        if !changed {
            break;
        }
    }
    // Quem corre o `main` não lhe passa `out`.
    let main = p.func_idx.get("main").map(|i| *i as usize);
    let refused = |&&(i, _): &&(usize, u32)| p.functions[i].returned.unknown || (Some(i) == main && p.functions[i].returned.fresh);
    on_stack.iter().filter(refused).map(|(_, s)| *s).collect()
}

fn origins(p: &MirProgram, f: &MirFunction) -> Returned {
    let mut defs: HashMap<ValueId, &Inst> = HashMap::new();
    let mut stores: HashMap<LocalId, Vec<ValueId>> = HashMap::new();
    let mut work = Vec::new();
    for b in &f.blocks {
        for (inst, id) in b.insts.iter().zip(&b.inst_ids) {
            defs.insert(*id, inst);
            if let Inst::Store { local, val } = inst {
                stores.entry(*local).or_default().push(*val);
            }
        }
        if let Terminator::Ret(Some(v)) = b.term {
            work.push(v);
        }
    }
    let mut out = Returned::default();
    let mut seen = HashSet::new();
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        match defs.get(&v) {
            Some(Inst::StructMake { .. }) => out.fresh = true,
            Some(Inst::Load(l)) => {
                out.given |= (l.0 as usize) < f.params.len();
                work.extend(stores.get(l).into_iter().flatten());
            }
            Some(Inst::Call { func, args, .. }) => {
                let r = p.functions[*func as usize].returned;
                out.fresh |= r.fresh;
                out.unknown |= r.unknown;
                if r.given {
                    work.extend(args.iter().filter(|a| f.type_of(**a) == f.type_of(v)));
                }
            }
            _ => out.unknown = true,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "struct P { x: int }\nfn same(p: P) -> P { return p }\nfn make(n: int) -> P { return P { x: n } }\n";

    /// O que `f` devolve, e se `P` foi para o heap.
    fn of(src: &str) -> (Returned, bool) {
        let mir = crate::compile_to_mir(&format!("{HEAD}{src}\nfn main() {{ let p = P {{ x: 1 }}  p.x = 2  print(f(p).x) }}")).expect("programa válido");
        assert!(!mir.has_unsupported(), "devia compilar:\n{src}");
        (mir.functions[mir.func_idx["f"] as usize].returned, mir.structs[0].is_heap())
    }

    #[test]
    fn segue_o_struct_por_locais_e_chamadas() {
        let r = |fresh, given| (Returned { fresh, given, unknown: false }, false);
        assert_eq!(of("fn f(p: P) -> P { return p }"), r(false, true));
        assert_eq!(of("fn f(p: P) -> P { return P { x: p.x } }"), r(true, false));
        assert_eq!(of("fn f(p: P) -> P { let q = make(p.x)  return q }"), r(true, false));
        assert_eq!(of("fn f(p: P) -> P { return same(p) }"), r(false, true));
        assert_eq!(of("fn f(p: P) -> P { let q = P { x: 3 }  return same(q) }"), r(true, false));
        assert_eq!(of("fn f(p: P) -> P { if p.x > 1 { return p }  return make(1) }"), r(true, true));
        assert_eq!(of("fn f(p: P) -> P { let mut q = p  if p.x > 1 { q = make(1) }  return q }"), r(true, true));
    }

    #[test]
    fn o_main_nao_tem_quem_lhe_reserve_o_lugar() {
        let mir = crate::compile_to_mir("struct P { x: int }\nfn main() -> P { return P { x: 1 } }").expect("programa válido");
        assert!(mir.structs[0].is_heap());
    }
}
