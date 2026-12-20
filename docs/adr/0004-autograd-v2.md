# ADR-0004 — Autograd v2: tape em arena, `Send`, recomputação de activações

- **Estado:** Proposto
- **Data:** 2026-12-20
- **Revisores:** Raschka (dono da correcção), Hugunin, Graydon
- **Portão:** G1 · **Depende de:** ADR-0003

## Contexto

`crates/ayize-stdlib/src/autograd.rs`: `pub struct Var(Rc<RefCell<Node>>)`, com *closures* de
backward por nó e ordenação topológica em cada `backward()`.

- `Rc`/`RefCell` ⇒ `!Send`: o grafo não atravessa threads (nem o `spawn go`, nem um futuro
  paralelismo intra-passo).
- Uma alocação de nó + closure por operação; o grafo inteiro de activações fica vivo até ao fim do
  backward.
- Não há recomputação (*activation checkpointing*): a memória de activações cresce
  linearmente com camadas × sequência × batch, e é ela que decide se um modelo cabe.
- Dois caminhos de backward (`backward` CPU e `backward_dev`), com a regra de escolha dispersa
  por cada op.

## Decisão

1. **Tape linear numa arena por passo.** O forward regista `(op, ids de entrada, ids de saída,
   tensores guardados)` num `Vec`; o backward percorre-o ao contrário. Ordem determinista e sem
   ordenação topológica. `Var` passa a ser um índice (`Copy`) na arena do passo.
2. **Backward por op como função, não closure**: `fn backward(op, saved, grad_out) -> grads`,
   despachada por `(op, device)`. Um só ponto decide CPU/GPU (o HAL v2, ADR-0006).
3. **`Send + Sync`** sobre o `Tensor` do ADR-0003.
4. **Recomputação opt-in por bloco:** `ag::checkpoint(|| bloco(x))` guarda só a entrada e
   recalcula o forward do bloco durante o backward. Exposto em `.az` como argumento do `train`
   (`checkpoint_activations: true`) — superfície num AEP.
5. **Acumulação de gradiente e `no_grad`** de primeira classe (micro-batches sem crescer o tape).
6. **Os testes `gradcheck_*` actuais são o contrato**: migram sem mudar tolerâncias; cada op nova
   entra com o seu `gradcheck`.

## Alternativas rejeitadas

- **Manter `Rc` e trocar por `Arc<Mutex>`**: resolve `Send`, mantém a alocação por nó e acrescenta
  contenção. Rejeitada.
- **Autograd por transformação de código (compilar o backward):** óptimo a prazo, mas depende de
  IR tipada de tensores que não existe. Fica para depois do G2.

## Consequências

- Redução esperada de alocações por passo de O(ops) para O(1) arenas; activações limitadas por
  `checkpoint`.
- Custo: reescrita de `autograd.rs` e das chamadas em `nn`/`gpt`/`model`. A API `ag::*` pública
  mantém as assinaturas sempre que possível.

## Critério de aceitação

- Testes `gradcheck_*` verdes (nº > 0), mesmas tolerâncias.
- Com `checkpoint` em todos os blocos, pico de memória de activações de um GPT de 12 camadas
  ≤ 1/3 do sem `checkpoint`, com gradientes **bit-idênticos** (mesma ordem de operações).
- Um passo de treino pode ser executado a partir de uma thread `spawn go` (teste).
