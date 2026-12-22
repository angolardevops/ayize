# LE-001 — Filosofia e propósito: o filtro de engenharia de linguagem

- **Estado:** Aceite (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** Pike (dono), Guido, Raschka
- **Relacionados:** [ADR-0001](../../adr/0001-ambito-e-declaracao.md) (âmbito e declaração), [ADR-0011](../../adr/0011-reducao-da-superficie.md), [GAP analysis](../AYIZE_RUST_GO_GAP_ANALYSIS.md)

## Contexto

O ADR-0001 fixa a declaração pública: *"linguagem para escrever, treinar, afinar e servir
modelos de linguagem — legível como Python, segura como Rust, concorrente como Go"*. O pedido de
engenharia de linguagem que originou este conjunto de ADRs propõe comparar a Ayize com 28
capacidades do Rust e 30 do Go, e enumera perfis como *Systems*, *Embedded* e *no_std*.

## Problema

Sem um critério explícito, uma matriz de 58 capacidades vira lista de compras: cada lacuna
parece um requisito. Isso contraria o princípio 1 (Pike: *"complexity must earn its keep"*) e
pode deslocar a identidade da Ayize para uma linguagem de sistemas, que não é o seu propósito.

## Alternativas

| Opção | Descrição | Avaliação |
|---|---|---|
| A. Convergir para Rust + Go | Adoptar todas as capacidades em que a Ayize está abaixo | Contra a identidade e o princípio 1; esforço sem fim |
| B. Ignorar as matrizes | Continuar a evoluir só pelo roteiro ML | Perde lições já pagas por Rust e Go (CSP, `Result`, gofmt) |
| **C. Matrizes como referência, com filtro** | Uma capacidade entra só se passar o filtro abaixo | **Escolhida** |

## Evidências

- A Ayize já tem equivalência funcional em erros como valores, `defer`, canais, interfaces
  estruturais, formatter, testes e doc integrados ([GAP §4.1](../AYIZE_RUST_GO_GAP_ANALYSIS.md)).
- As vantagens demonstradas vêm da identidade, não da cópia: deadlock detectado como erro
  (E0576), overflow verificado em release, escalonador determinista, kernels ML na stdlib
  (`tensor` 512²: 12,7 ms contra 20,2 ms em Rust e 50,5 ms em Go ingénuos — comparação
  assimétrica, ver [resultados](../AYIZE_BENCHMARK_RESULTS.md)).
- A implementação é 100 % Rust e não há uso de `no_std`/embedded no repositório
  ([auditoria](../AYIZE_CURRENT_STATE_AUDIT.md) §2.1).

## Trade-offs

Ganha-se foco e uma superfície pequena. Perde-se o mercado de sistemas de baixo nível e de
dispositivos embebidos, que fica explicitamente fora do âmbito.

## Decisão

1. **Filtro de admissão.** Uma capacidade inspirada em Rust ou Go só entra se:
   1. servir a declaração do ADR-0001;
   2. passar o teste de Pike: não se exprime com o que já existe;
   3. a garantia que dá não puder ser obtida por um mecanismo mais simples.
2. **Rust e Go são matrizes de referência, não alvos.** Cada linha da GAP analysis tem uma
   decisão ADOPT/ADAPT/IMPROVE/REPLACE/DEFER/REJECT justificada pelo filtro.
3. **Fora do âmbito:** programação de sistemas, `no_std`, embedded e perfis de runtime
   múltiplos (ver [LE-006](LE-006-runtime-e-scheduler.md)).
4. **Nenhuma afirmação comparativa** ("mais rápida que", "mais segura que") sem benchmark
   reprodutível ligado (invariante 5 e ADR-0010).

## Justificação

O filtro torna explícito o que os 6 princípios já pedem e dá a revisores e agentes uma pergunta
verificável por proposta. A opção C mantém as lições úteis (CSP do Go, `Result` do Rust) sem
importar mecanismos cujo custo só se paga em programação de sistemas.

## Consequências

- Ownership, borrowing, lifetimes, async/await, macros, traits e `no_std` ficam REJECT
  ([GAP §1](../AYIZE_RUST_GO_GAP_ANALYSIS.md)).
- Cada AEP novo inclui uma secção "Filtro LE-001" com as três respostas.

## Riscos

- Rejeitar cedo de mais algo que o uso real venha a exigir (por exemplo, FFI). Mitigação: DEFER
  com condição de reabertura, em vez de REJECT, quando a necessidade é plausível (R19, R21).

## Estratégia de validação

- O template de AEP (`docs/aep/template.md`) ganha a secção do filtro; a revisão verifica-a.
- `grep -ri "mais rápid\|faster than\|supera" docs/` sem resultados que não tenham um link para
  um JSON de benchmark.

## Condições para revisão

- Se o Steering Committee alargar o âmbito do ADR-0001 (por exemplo, para serviços genéricos
  ou sistemas).
- Se três ou mais AEPs consecutivos falharem o filtro por razões que a comunidade considere
  erradas.
