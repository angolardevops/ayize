# Relatório de diferenciação

> **Data:** 2026-12-21 · **Regra:** cada diferenciação tem uma classificação. Nenhuma afirmação
> "supera Rust ou Go" sem evidência reproduzível (pedido §20, invariante 5).
>
> Classificações: **Hipótese** (ideia) → **Proposta** (com desenho) → **Protótipo** (código
> existe, sem validação completa) → **Implementação validada** (testada) → **Vantagem
> demonstrada** (medida contra Rust/Go, com dados publicados).

| # | Diferenciação | Classificação | Evidência | O que falta para subir |
|---|---|---|---|---|
| D1 | **IA como construção da linguagem** (`train`, `infer`, `model`) com autograd verificado | Implementação validada | gradcheck (25 testes), conformance 21/22, ADR-0001 | Comparação de ergonomia (linhas e erros) contra PyTorch num caso de referência; ADR-0011 reduz a superfície |
| D2 | **Concorrência segura sem borrow checker:** isolamento por cópia, sem data races possíveis em `.az` | Implementação validada (garantia); **abaixo do Go** em custo | E0558/E0571; `shared.az`; sem mutex na superfície | Manter a garantia com M:N (Fase 3); move-on-send para o custo da cópia |
| D3 | **Deadlock global e uso incorrecto de canais como erro-valor** (E0576, E0572, E0565), não `fatal error`/pânico | Implementação validada | sondas `dead.az`, `chsem.az`, `dclose.az` | Documentar o limite: deadlocks parciais e livelocks não detectados |
| D4 | **Determinismo do escalonador por defeito** (reprodutível entre execuções) | Implementação validada | mesmo hash em 3 execuções (`det.az`) | Preservar com M:N via modo determinista; publicar como característica |
| D5 | **Overflow inteiro sempre verificado**, incluindo no AOT optimizado | Vantagem demonstrada (paridade de desempenho com a verificação ligada) | E0521 interp e AOT; `loop` AOT a 0,99× do Rust (que não verifica em release) | — (confirmar em mais workloads) |
| D6 | **AOT com paridade com Rust/Go** em código escalar | Vantagem demonstrada **de paridade** (não superioridade), num subset | `fib` 1,30×, `loop` 0,99×, `floats` 1,08× | Alargar o subset; tornar distribuível |
| D7 | **Código ML idiomático mais rápido do que o código ingénuo** equivalente | Vantagem demonstrada **de ergonomia** (assimétrica, declarada) | `tensor` 512²: 12,7 ms contra 20,2 (Rust) e 50,5 (Go) | Comparar com BLAS/gonum para medir o kernel em si |
| D8 | **Um programa, três tiers, um contrato de equivalência** (AEP-5) | Protótipo | `jit_equivalence.rs`, `aot_native.rs`, `mir_equivalence.rs`; não bloqueantes na CI | CI bloqueante; cobertura da conformance nos três tiers |
| D9 | **Diagnósticos pedagógicos bilingues** (PT/EN) com hint | Implementação validada (parcial) | `AYIZE_LANG=pt`; 82 códigos | did-you-mean; ERRORS.md sincronizado; estudo com utilizadores (hipótese) |
| D10 | **Toolchain única** (fmt, lint, test, bench, doc, pacotes, LSP, `install`) num binário | Implementação validada (parcial) | 18 subcomandos | LSP completo; `doctor` |
| D11 | **Segurança de memória com menor complexidade conceptual** (RC + colector, sem lifetimes) | Proposta | [memória](AYIZE_MEMORY_MODEL.md) | P-MEM-1 |
| D12 | **Concorrência estruturada com sintaxe simples** (`task.scope`) | Proposta | [concorrência](AYIZE_CONCURRENCY_MODEL.md) | Fase 3 |
| D13 | **Observabilidade integrada** (profile, trace, `mem.stats`) | Hipótese | — | Fase 5 |
| D14 | **Energia como métrica de primeira classe** (`ayize bench train` mede mJ/token) | Implementação validada (medição); sem comparação | [BENCHMARKS.md](../BENCHMARKS.md) | Comparar com PyTorch/llm.c no mesmo hardware |
| D15 | **Compilação rápida** | Hipótese (0,05–0,07 s por ficheiro pequeno) | auditoria do compilador | Programas grandes; comparação com `go build`/`rustc` |
| D16 | Inferência de lifetimes "acessível" | **Rejeitada** | GAP §5 | — (sem lifetimes na linguagem) |
| D17 | Programação de baixo nível / sistemas | **Rejeitada** (fora do âmbito) | ADR-0001 | — |
| D18 | Integração nativa cloud-native | Hipótese | — | Depende das Fases 3 e 4 (reactor, sinais, cgroups, tracing) |

## Onde **não** há diferenciação (honestidade)

- **Desempenho do interpretador:** abaixo de Rust, Go **e** CPython (15× em `fib`).
- **Concorrência em escala:** três ordens de grandeza abaixo do Go com 10k tarefas.
- **Sistema de tipos:** abaixo de Rust e Go em garantias estáticas.
- **Ecossistema:** pacotes via git, sem registo; sem FFI.

## Síntese

A diferenciação real e defensável da Ayize **não é ser "um Rust mais simples" nem "um Go mais
seguro"**. É a combinação, já validada em parte, de:

1. IA como linguagem;
2. erros que nunca são silenciosos, incluindo em concorrência e aritmética;
3. determinismo;
4. concorrência sem data races e sem borrow checker;
5. um caminho do REPL ao binário nativo com a mesma semântica.

Os pontos 2 e 4 só ficam completos depois das Fases 0.5, 2a e 3.
