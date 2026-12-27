# LE-020 — Provas públicas de desempenho: `bench compare`, painel e registo de afirmações

- **Estado:** Aceite com ajuste (2026-12-21, pelo mantenedor): ver [Ajuste aceite](#ajuste-aceite-runners-dedicados-adiados)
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
   *Adiado no arranque*: ver [Ajuste aceite](#ajuste-aceite-runners-dedicados-adiados).
5. **Painel:** página estática por release com JSON brutos, commit, hardware e versões.
6. **`docs/claims.toml`:** cada afirmação pública de desempenho tem um id, um benchmark, um
   concorrente, uma plataforma e um limiar. A CI no hardware dedicado verifica-as; uma
   afirmação falsificada **falha a CI** até ser corrigida ou retirada da documentação.

## Ajuste aceite: runners dedicados adiados

Decidido pelo mantenedor ao aceitar. Até haver orçamento para os dois runners dedicados:

- **Onde se mede:** o `ayize bench compare` corre **manualmente** numa máquina fixa (o MacBook M5
  Pro do mantenedor), parada e ligada à corrente, **antes de cada release**. O JSON resultante
  fica versionado em `docs/language-engineering/benchmarks/results/` com o commit da release, o
  hardware e as versões dos compiladores.
- **Como a CI verifica o `claims.toml`:** a CI (runners gratuitos) **não mede**. Valida que cada
  afirmação aponta para um JSON existente, que esse JSON passa o limiar com a regra estatística e
  que foi medido sobre o commit da release ou um commit posterior que não toque nos crates em
  causa. Se faltar, estiver desactualizado ou falhar o limiar, a CI falha.
- **Âmbito das afirmações:** só **macOS ARM64**. Não se publica nenhuma afirmação para Linux
  x86_64 até haver medição nessa plataforma.
- **Painel:** gerado a partir dos JSON versionados, igual ao previsto.
- **Reprodução por terceiros:** inalterada. Qualquer pessoa corre o mesmo comando e pode
  contestar um número com o seu JSON.

**Fim do ajuste:** quando existirem os runners dedicados, vale o ponto 4 da Decisão, e as
afirmações passam a ser re-medidas por release e nightly.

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

## Implementação

- `ayize bench compare` e `ayize bench claims` (`ayize-cli/src/bench_compare.rs`), a suite em
  `benchmarks/suite.toml` e o job `claims` na CI.
- Primeira corrida com 12 afirmações de CPU. Na re-medição com a 0.52.0 ficaram 11: o tempo do
  `fib` contra o Rust deu 1,33× e foi retirado, como manda o ponto 3. Ver
  [resultados §8](../AYIZE_BENCHMARK_RESULTS.md).
- Suite `net` (servidor HTTP `hello`, keep-alive com c=32 e c=256) e 4 afirmações de rede:
  [resultados §8.1](../AYIZE_BENCHMARK_RESULTS.md).
- Python e numpy como referências, arranque separado da execução e veredictos só dentro da mesma categoria
  (interpretador, nativo, biblioteca).
- Ainda falta:
  - a suite `io`;
  - mais workloads de rede (corpo grande, cliente lento, TLS);
  - o tecto do Rust (tokio/hyper) nos workloads de rede;
  - o painel público (ponto 5);
  - a reprodução em ±10 % numa segunda máquina.

## Estratégia de validação

- `bench compare` reproduz em ±10 % numa segunda máquina do mesmo modelo.
- Uma afirmação falsa injectada de propósito faz a CI falhar (teste do próprio mecanismo).

## Condições para revisão

Se o custo dos runners dedicados for incomportável: correr só por release, mantendo o registo
de afirmações.
