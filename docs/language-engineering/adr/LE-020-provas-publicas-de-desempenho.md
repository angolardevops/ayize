# LE-020 — Provas públicas de desempenho: `bench compare`, painel e registo de afirmações

- **Estado:** Proposto
- **Data:** 2026-12-21
- **Revisores:** Raschka (dono), Hugunin, Guido
- **Relacionados:** [ADR-0010](../../adr/0010-energia-medida.md), [LE-016](LE-016-engenharia-de-desempenho.md), [metodologia](../AYIZE_BENCHMARK_METHODOLOGY.md), [plano](../AYIZE_MEMORY_IO_NETWORK_PLAN.md)

## Contexto

O objectivo pedido é que a Ayize faça melhor do que Go e Rust em memória, I/O e rede, **com
provas ao vivo**. O invariante 5 proíbe *overclaiming*. O ADR-0010 já exige JSON e commit ao
lado de cada número. Esta sessão mostrou como é fácil um número enviesado: no modo `close`, o
servidor Go herdou `TIME_WAIT` da corrida anterior e pareceu 2× mais lento do que a Ayize.

## Problema

Sem uma infraestrutura que torne as afirmações reproduzíveis e que as **retire
automaticamente** quando deixam de se verificar, qualquer "mais rápido do que Go" é marketing.

## Alternativas

| Opção | Avaliação |
|---|---|
| A. Tabelas à mão em BENCHMARKS.md (hoje) | Rejeitada para afirmações comparativas: ninguém verifica se continuam verdadeiras |
| B. Benchmarks na CI partilhada do GitHub | Rejeitada: ruído (já documentado em BENCHMARKS.md) |
| **C. `ayize bench compare` + hardware dedicado + painel + `claims.toml` verificado pela CI** | **Escolhida** |

## Decisão

1. **`ayize bench compare --suite <net,mem,io,cpu> --against go,rust`** compila as referências
   a partir das fontes do repositório (versões e lockfiles fixados) e corre a suite com as
   regras estatísticas. Produz JSON + tabela. Qualquer pessoa reproduz na sua máquina: é a
   prova ao vivo.
2. **Regras:**
   - ≥ 10 rondas;
   - ordem rotativa;
   - pausa para o `TIME_WAIT` nos testes de rede;
   - aquecimento;
   - mediana + IC 95 % por bootstrap;
   - comparação "melhor" só sem sobreposição de ICs;
   - CV reportado.
3. **Concorrentes honestos:** cada workload tem a versão idiomática da std **e** o tecto do
   ecossistema (Rust: tokio/hyper). O relatório diz contra qual se compara.
4. **Hardware dedicado:** Linux x86_64 e macOS ARM64 (self-hosted), por release e nightly.
5. **Painel:** página estática por release com JSON brutos, commit, hardware e versões.
6. **`docs/claims.toml`:** cada afirmação pública de desempenho tem um id, um benchmark, um
   concorrente, uma plataforma e um limiar. A CI no hardware dedicado verifica-as; uma
   afirmação falsificada **falha a CI** até ser corrigida ou retirada da documentação.

## Justificação

Torna as afirmações falsificáveis e baratas de verificar. Protege a credibilidade do projecto,
que é o que dá valor a uma afirmação verdadeira.

## Consequências

- Custo de manter dois runners dedicados.
- As afirmações ficam por plataforma ("em Linux x86_64, …"), nunca gerais.

## Riscos

- Os concorrentes evoluem (uma versão nova do Go fica mais rápida). É desejável: o registo
  mostra-o.
- Má configuração dos concorrentes. Mitigação: código das referências revisto por quem conhece
  Go e Rust; flags documentadas na metodologia.

## Estratégia de validação

- `bench compare` reproduz em ±10 % numa segunda máquina do mesmo modelo.
- Uma afirmação falsa injectada de propósito faz a CI falhar (teste do próprio mecanismo).

## Condições para revisão

Se o custo dos runners dedicados for incomportável: correr só por release, mantendo o registo
de afirmações.
