//! Motor de **autograd** (diferenciação automática reverse-mode), estilo micrograd
//! mas ao nível de tensor — a peça fundadora do TREINO (Raschka/Karpathy).
//!
//! Um `Var` é um nó num grafo de computação: guarda o valor (forward), o gradiente
//! acumulado e como o distribuir aos pais (backward). `backward()` faz a ordenação
//! topológica e propaga `d(loss)/d(·)` da raiz (escalar) até às folhas (parâmetros).
//!
//! A correção é garantida por **gradient checking** numérico nos testes — o padrão
//! de ouro para validar um autograd.

use crate::linalg::{self, Tensor};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

struct Node {
    value: Tensor,
    grad: Tensor, // mesma forma que `value`, começa a zeros
    parents: Vec<Var>,
    /// Dado o gradiente DESTE nó, acumula nos gradientes dos pais.
    backward: Box<dyn Fn(&Tensor)>,
}

/// Um nó diferenciável do grafo (partilhado e mutável).
#[derive(Clone)]
pub struct Var(Rc<RefCell<Node>>);

impl Var {
    /// Uma folha (parâmetro ou entrada): valor sem pais.
    pub fn new(value: Tensor) -> Self {
        let grad = Tensor::zeros(value.shape.clone());
        Var(Rc::new(RefCell::new(Node {
            value,
            grad,
            parents: Vec::new(),
            backward: Box::new(|_| {}),
        })))
    }

    /// O valor (forward) deste nó.
    pub fn value(&self) -> Tensor {
        self.0.borrow().value.clone()
    }

    /// O gradiente acumulado (após `backward`).
    pub fn grad(&self) -> Tensor {
        self.0.borrow().grad.clone()
    }

    /// Zera o gradiente deste nó (antes de um novo passo).
    pub fn zero_grad(&self) {
        let shape = self.0.borrow().value.shape.clone();
        self.0.borrow_mut().grad = Tensor::zeros(shape);
    }

    /// Substitui o valor deste nó (usado pelo optimizer para atualizar parâmetros
    /// in-place entre passos, mantendo o mesmo `Var` no grafo).
    pub fn set_value(&self, value: Tensor) {
        self.0.borrow_mut().value = value;
    }

    fn from(value: Tensor, parents: Vec<Var>, backward: Box<dyn Fn(&Tensor)>) -> Var {
        let grad = Tensor::zeros(value.shape.clone());
        Var(Rc::new(RefCell::new(Node { value, grad, parents, backward })))
    }
}

// ── Helpers elemento-a-elemento (formas garantidas iguais por construção) ──
fn ewise_add(a: &Tensor, b: &Tensor) -> Tensor {
    Tensor { shape: a.shape.clone(), data: a.data.iter().zip(&b.data).map(|(x, y)| x + y).collect() }
}
fn ewise_mul(a: &Tensor, b: &Tensor) -> Tensor {
    Tensor { shape: a.shape.clone(), data: a.data.iter().zip(&b.data).map(|(x, y)| x * y).collect() }
}
/// `dst.grad += contribution`
fn accumulate(v: &Var, contribution: Tensor) {
    let new = ewise_add(&v.0.borrow().grad, &contribution);
    v.0.borrow_mut().grad = new;
}

// ── Operações diferenciáveis ───────────────────────────────────────────────

/// Soma elemento-a-elemento (formas iguais). `d/da = d/db = 1`.
pub fn add(a: &Var, b: &Var) -> Var {
    let value = ewise_add(&a.value(), &b.value());
    let (ac, bc) = (a.clone(), b.clone());
    Var::from(
        value,
        vec![a.clone(), b.clone()],
        Box::new(move |g| {
            accumulate(&ac, g.clone());
            accumulate(&bc, g.clone());
        }),
    )
}

/// Produto de matrizes `[m,k] @ [k,n] -> [m,n]`.
/// `dA = G @ Bᵀ`, `dB = Aᵀ @ G`.
pub fn matmul(a: &Var, b: &Var) -> Var {
    let av = a.value();
    let bv = b.value();
    let value = linalg::matmul(&av, &bv).expect("autograd matmul shape invariant");
    let (ac, bc) = (a.clone(), b.clone());
    Var::from(
        value,
        vec![a.clone(), b.clone()],
        Box::new(move |g| {
            let bt = linalg::transpose(&bv).expect("autograd transpose");
            let at = linalg::transpose(&av).expect("autograd transpose");
            accumulate(&ac, linalg::matmul(g, &bt).expect("autograd dA"));
            accumulate(&bc, linalg::matmul(&at, g).expect("autograd dB"));
        }),
    )
}

/// ReLU elemento-a-elemento. `d/dx = 1 se x>0, senão 0`.
pub fn relu(a: &Var) -> Var {
    let av = a.value();
    let value = linalg::relu(&av);
    let mask = Tensor {
        shape: av.shape.clone(),
        data: av.data.iter().map(|x| if *x > 0.0 { 1.0 } else { 0.0 }).collect(),
    };
    let ac = a.clone();
    Var::from(
        value,
        vec![a.clone()],
        Box::new(move |g| accumulate(&ac, ewise_mul(g, &mask))),
    )
}

/// Soma um bias `[out]` a cada linha de `x` `[n, out]` (broadcast).
/// `dx = G`; `db = soma das linhas de G` (soma por coluna).
pub fn add_bias(x: &Var, b: &Var) -> Var {
    let xv = x.value();
    let bv = b.value();
    let (n, out) = (xv.shape[0], xv.shape[1]);
    let mut data = xv.data.clone();
    for i in 0..n {
        for j in 0..out {
            data[i * out + j] += bv.data[j];
        }
    }
    let xc = x.clone();
    let bc = b.clone();
    Var::from(
        Tensor { shape: vec![n, out], data },
        vec![x.clone(), b.clone()],
        Box::new(move |g| {
            accumulate(&xc, g.clone());
            let mut db = vec![0.0f32; out];
            for row in g.data.chunks_exact(out) {
                for (db_j, val) in db.iter_mut().zip(row) {
                    *db_j += val;
                }
            }
            accumulate(&bc, Tensor { shape: vec![out], data: db });
        }),
    )
}

/// Soma de todos os elementos → escalar `[1]`. `d/dx_i = 1`.
pub fn sum(a: &Var) -> Var {
    let av = a.value();
    let total: f32 = av.data.iter().sum();
    let shape = av.shape.clone();
    let ac = a.clone();
    Var::from(
        Tensor::vector(vec![total]),
        vec![a.clone()],
        Box::new(move |g| {
            let s = g.data[0];
            accumulate(&ac, Tensor { shape: shape.clone(), data: vec![s; av.data.len()] });
        }),
    )
}

/// Erro quadrático médio entre `pred` e o alvo (constante). Escalar `[1]`.
/// `d/dpred_i = (2/n)(pred_i - target_i)`.
pub fn mse(pred: &Var, target: &Tensor) -> Var {
    let pv = pred.value();
    let n = pv.data.len() as f32;
    let diff: Vec<f32> = pv.data.iter().zip(&target.data).map(|(p, t)| p - t).collect();
    let loss: f32 = diff.iter().map(|d| d * d).sum::<f32>() / n;
    let shape = pv.shape.clone();
    let pc = pred.clone();
    Var::from(
        Tensor::vector(vec![loss]),
        vec![pred.clone()],
        Box::new(move |g| {
            let s = g.data[0];
            let grad = Tensor { shape: shape.clone(), data: diff.iter().map(|d| s * 2.0 / n * d).collect() };
            accumulate(&pc, grad);
        }),
    )
}

/// Cross-entropy de classificação sobre `logits` `[n, c]` e índices de classe
/// `targets` (comprimento `n`). Funde o softmax: a loss é
/// `mean_i( -log softmax(logits_i)[target_i] )` e o gradiente é o famoso e estável
/// `(softmax(logits) - onehot(target)) / n`. É a loss de um modelo de linguagem.
pub fn cross_entropy(logits: &Var, targets: &[usize]) -> Var {
    let lv = logits.value();
    let (n, c) = (lv.shape[0], lv.shape[1]);
    let mut probs = vec![0.0f32; n * c];
    let mut loss = 0.0f32;
    for i in 0..n {
        let row = &lv.data[i * c..(i + 1) * c];
        let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let exps: Vec<f32> = row.iter().map(|x| (x - max).exp()).collect();
        let sum: f32 = exps.iter().sum();
        for j in 0..c {
            probs[i * c + j] = exps[j] / sum;
        }
        loss += -(probs[i * c + targets[i]].max(1e-12).ln());
    }
    loss /= n as f32;

    let targets = targets.to_vec();
    let pc = logits.clone();
    Var::from(
        Tensor::vector(vec![loss]),
        vec![logits.clone()],
        Box::new(move |g| {
            let s = g.data[0];
            let mut grad = probs.clone();
            for i in 0..n {
                grad[i * c + targets[i]] -= 1.0; // softmax - onehot
            }
            for x in grad.iter_mut() {
                *x *= s / n as f32;
            }
            accumulate(&pc, Tensor { shape: vec![n, c], data: grad });
        }),
    )
}

/// Retropropaga a partir de uma raiz **escalar** (a loss): ordena topologicamente
/// e propaga os gradientes em ordem inversa. Os gradientes acumulam-se (chama
/// `zero_grad` nos parâmetros entre passos).
pub fn backward(loss: &Var) {
    // 1) ordenação topológica (pós-ordem sobre os pais)
    let mut topo: Vec<Var> = Vec::new();
    let mut seen: HashSet<*const RefCell<Node>> = HashSet::new();
    build_topo(loss, &mut seen, &mut topo);

    // 2) semente: d(loss)/d(loss) = 1
    loss.0.borrow_mut().grad = Tensor::vector(vec![1.0]);

    // 3) propaga em ordem inversa
    for v in topo.iter().rev() {
        let node = v.0.borrow();
        (node.backward)(&node.grad);
    }
}

fn build_topo(v: &Var, seen: &mut HashSet<*const RefCell<Node>>, out: &mut Vec<Var>) {
    let ptr = Rc::as_ptr(&v.0);
    if seen.insert(ptr) {
        let parents = v.0.borrow().parents.clone();
        for p in &parents {
            build_topo(p, seen, out);
        }
        out.push(v.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gradiente numérico de `loss(w)` por diferenças centrais.
    fn numeric_grad(w0: &[f32], loss_of: &dyn Fn(&[f32]) -> f32) -> Vec<f32> {
        let eps = 1e-3;
        let mut g = vec![0.0f32; w0.len()];
        for i in 0..w0.len() {
            let mut wp = w0.to_vec();
            wp[i] += eps;
            let mut wm = w0.to_vec();
            wm[i] -= eps;
            g[i] = (loss_of(&wp) - loss_of(&wm)) / (2.0 * eps);
        }
        g
    }

    fn close(a: &[f32], b: &[f32], tol: f32) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < tol)
    }

    #[test]
    fn gradcheck_matmul_relu_sum() {
        // loss(W) = sum(relu(X @ W)),  X fixo [1,2], W [2,2]
        let x = Tensor::matrix(1, 2, vec![1.0, -2.0]).unwrap();
        let w0 = vec![0.5, -0.3, 0.8, 0.1];

        let loss_of = |wd: &[f32]| -> f32 {
            let xv = Var::new(x.clone());
            let w = Var::new(Tensor::matrix(2, 2, wd.to_vec()).unwrap());
            let l = sum(&relu(&matmul(&xv, &w)));
            l.value().data[0]
        };

        // gradiente analítico (um backward)
        let w = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
        let l = sum(&relu(&matmul(&Var::new(x.clone()), &w)));
        backward(&l);
        let analytic = w.grad().data;
        let numeric = numeric_grad(&w0, &loss_of);
        assert!(close(&analytic, &numeric, 1e-2), "analytic {analytic:?} vs numeric {numeric:?}");
    }

    #[test]
    fn gradcheck_matmul_mse() {
        // loss(W) = mse(X @ W, T)
        let x = Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        let t = Tensor::matrix(2, 1, vec![1.0, 0.0]).unwrap();
        let w0 = vec![0.1, -0.2]; // [2,1]

        let loss_of = |wd: &[f32]| -> f32 {
            let xv = Var::new(x.clone());
            let w = Var::new(Tensor::matrix(2, 1, wd.to_vec()).unwrap());
            mse(&matmul(&xv, &w), &t).value().data[0]
        };

        let w = Var::new(Tensor::matrix(2, 1, w0.clone()).unwrap());
        let l = mse(&matmul(&Var::new(x.clone()), &w), &t);
        backward(&l);
        let numeric = numeric_grad(&w0, &loss_of);
        assert!(close(&w.grad().data, &numeric, 1e-2), "{:?} vs {:?}", w.grad().data, numeric);
    }

    #[test]
    fn gradcheck_cross_entropy() {
        // loss(W) = cross_entropy(X @ W, targets) — gradiente analítico vs numérico.
        let x = Tensor::matrix(2, 2, vec![1.0, 2.0, -1.0, 0.5]).unwrap();
        let targets = [0usize, 1usize];
        let w0 = vec![0.2, -0.1, 0.4, 0.3]; // [2,2] → 2 classes

        let loss_of = |wd: &[f32]| -> f32 {
            let w = Var::new(Tensor::matrix(2, 2, wd.to_vec()).unwrap());
            cross_entropy(&matmul(&Var::new(x.clone()), &w), &targets).value().data[0]
        };
        let w = Var::new(Tensor::matrix(2, 2, w0.clone()).unwrap());
        let l = cross_entropy(&matmul(&Var::new(x.clone()), &w), &targets);
        backward(&l);
        let numeric = numeric_grad(&w0, &loss_of);
        assert!(close(&w.grad().data, &numeric, 1e-2), "{:?} vs {:?}", w.grad().data, numeric);
    }

    #[test]
    fn um_passo_de_descida_reduz_a_loss() {
        // treino mínimo: aprender W tal que X @ W ≈ T (uma iteração baixa a loss).
        let x = Tensor::matrix(2, 2, vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        let t = Tensor::matrix(2, 1, vec![1.0, 0.0]).unwrap();
        let w = Var::new(Tensor::matrix(2, 1, vec![0.1, -0.2]).unwrap());

        let loss0 = mse(&matmul(&Var::new(x.clone()), &w), &t).value().data[0];
        // backward + SGD manual
        let l = mse(&matmul(&Var::new(x.clone()), &w), &t);
        backward(&l);
        let g = w.grad();
        let lr = 0.01;
        let updated = linalg::add(&w.value(), &linalg::scale(&g, -lr)).unwrap();
        let loss1 = mse(&matmul(&Var::new(x.clone()), &Var::new(updated)), &t).value().data[0];
        assert!(loss1 < loss0, "loss não baixou: {loss0} -> {loss1}");
    }
}
