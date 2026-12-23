# Plano de paridade de escala — o que falta para uma empresa escolher a Ayize em vez de Rust ou Go

> **Estado:** proposta (2026-12-22). Complementa o [roadmap de implementação](AYIZE_IMPLEMENTATION_ROADMAP.md)
> e a [GAP analysis](AYIZE_RUST_GO_GAP_ANALYSIS.md). Não substitui nenhuma decisão: liga cada lacuna
> à ADR que a decide, ao AEP que a especifica e ao trabalho que já está em curso.

## 0. A pergunta e a regra

Uma empresa escolhe Rust ou Go para processamento em grande escala por quatro razões: **custo por
pedido**, **concorrência barata**, **memória previsível** e **operação em produção** (observar,
distribuir, manter durante anos). A Ayize já tem o que eles não têm: isolamento entre tarefas sem
borrow checker, escalonador reprodutível, deadlock e overflow como erros-valor, ML nativo verificado
por gradcheck. Falta-lhe a base de execução.

**Regra contra o *over-engineering*** (aplica-se a todos os AEPs abaixo, por cima do filtro de
[LE-001](adr/LE-001-filosofia-e-proposito.md)):

1. **Medir antes de construir.** Cada AEP abre com o número que o motiva e fecha com o número que o
   dá por cumprido, medido com `ayize bench compare` ([LE-020](adr/LE-020-provas-publicas-de-desempenho.md)).
2. **Uma forma óbvia.** Nada entra se já se exprime com `spawn`, canais, `Result` ou um pacote git.
3. **Pacote antes de stdlib.** Um protocolo que não é preciso a quase todos os programas de dados
   (Kafka, gRPC) vive num pacote; a stdlib dá-lhe os blocos (`bytes`, `net`, FFI).
4. **Fases pequenas, cada uma útil sozinha.** Nenhum AEP depende de "terminar tudo" para entregar
   valor; cada fase tem PR, testes e doc próprios.
5. **Paridade onde importa, não em tudo.** O alvo é "a mesma ordem de grandeza do Go" nos números
   de §3, não igualar o Go linha a linha. Onde a Ayize escolhe outro caminho (sem ownership, sem
   async, sem mutex), diz-o.

## 1. Os 11 itens: decisão, especificação e estado

Legenda do estado: ✅ no `main` · 🔄 em curso noutra sessão (PR aberto) · 📝 decidido, por fazer ·
🆕 decidido neste plano.

| # | Lacuna | ADR (decisão) | AEP (especificação) | Estado hoje |
|---|---|---|---|---|
| 1 | Velocidade de execução (interp 31–174× o Rust; AOT só um subset) | [LE-016](adr/LE-016-engenharia-de-desempenho.md), [LE-007](adr/LE-007-backend-do-compilador.md) | [AEP-19](../aep/AEP-0019.md), [AEP-22](../aep/AEP-0022.md), [AEP-25](../aep/AEP-0025.md); interp sem AEP (não muda a superfície) | 🔄 passos 2 e 3 do LE-016 feitos (interp 2,7–3,1× mais rápido em `fib` e `loop`; o protótipo bytecode ganha mais 3,6–4,2×); pôr o bytecode no lugar do avaliador e AEP-25 f3 por fazer |
| 2 | Concorrência barata e paralela | [LE-005](adr/LE-005-modelo-de-concorrencia.md), [LE-006](adr/LE-006-runtime-e-scheduler.md), [LE-019](adr/LE-019-runtime-de-rede.md) | AEP-0029 (green threads, 1 P) · 🆕 [AEP-0030](../aep/AEP-0030.md) (scope, timers, handle) · 🆕 [AEP-0031](../aep/AEP-0031.md) (P > 1) | 🔄 #489 (AEP-0029), #493 (F1), #506 (F2); ✅ #495 acordar dirigido, #494 `http.serve` concorrente |
| 3 | Memória previsível (ciclos, `MEMLIMIT`, handles) | [LE-003](adr/LE-003-modelo-de-memoria.md), [LE-021](adr/LE-021-tipo-bytes.md) | 🆕 [AEP-0032](../aep/AEP-0032.md) | 📝 P-MEM-1 por fazer; `bytes` por fazer |
| 4 | Observabilidade (profile, trace, métricas) | 🆕 [LE-022](adr/LE-022-observabilidade.md) | 🆕 [AEP-0033](../aep/AEP-0033.md) | 🆕 nada existe (o módulo `metrics` é de ML: accuracy, f1) |
| 5 | Provas sob carga (P99, compilação, ARM/Windows) | [LE-020](adr/LE-020-provas-publicas-de-desempenho.md), [LE-014](adr/LE-014-portabilidade.md) | sem AEP (processo) | 🔄 #502 `bench compare` + `claims.toml` |
| 6 | Distribuição (binário nativo, `--target`) | [LE-007](adr/LE-007-backend-do-compilador.md), [LE-014](adr/LE-014-portabilidade.md) | 🆕 [AEP-0034](../aep/AEP-0034.md) | 🔄 F1 feita: `build --native` numa máquina limpa (macOS e Linux) e `ayize doctor`; falta o instalador levar `lib/<triple>/`, e as F2–F4 |
| 7 | Conectores e I/O em escala (streaming, objectos, Kafka/gRPC) | 🆕 [LE-023](adr/LE-023-io-de-dados-em-escala.md) | 🆕 [AEP-0035](../aep/AEP-0035.md) | 🔄 #508 corpos HTTP em bytes; Parquet lê o ficheiro inteiro para memória |
| 8 | Processamento distribuído (shuffle, particionamento) | [ADR-0009](../adr/0009-escala-multi-no.md), 🆕 [LE-024](adr/LE-024-processamento-distribuido-de-dados.md) | [AEP-21](../aep/AEP-0021.md), [AEP-23](../aep/AEP-0023.md) · 🆕 [AEP-0036](../aep/AEP-0036.md) | ✅ `shard` + `all_gather` por TCP; 📝 shuffle |
| 9 | FFI para C | [LE-012](adr/LE-012-interoperabilidade-e-abi.md) | 🆕 [AEP-0037](../aep/AEP-0037.md) | ✅ F1 a F4 feitas: escalares, `str`, `bytes` e ponteiros com destrutor, no interpretador, JIT e AOT, macOS e Linux, com autorização por biblioteca |
| 10 | Estabilidade (editions, workspaces, promessa) | [LE-015](adr/LE-015-compatibilidade-retroactiva.md), [LE-011](adr/LE-011-gestor-de-pacotes.md) | 🆕 [AEP-0038](../aep/AEP-0038.md) | 🔄 #499 `[workspace]` → W0023; ✅ #507 checksum + `vendor` |
| 11 | Tipos estáticos reais | [LE-002](adr/LE-002-sistema-de-tipos.md) | 🆕 [AEP-0039](../aep/AEP-0039.md) | ✅ genéricos (#503), `let` imutável E0434 (#497); 📝 propagação local, exaustividade |

Itens 1 e 5 não pedem AEP novo: o item 1 no interpretador não muda a superfície (LE-016 decide-o),
e o item 5 é processo (LE-020, já a ser implementado no #502).

## 2. Ordem e dependências

```
            ┌───────────── #499 (P0: pânico→erro, guarda de pilha AOT, W0023) ─────────────┐
            │                                                                              │
 AEP-0029 (green, 1 P) ──► AEP-0030 (scope, timers) ──► AEP-0031 (P > 1)                   │
     🔄 #493/#506             │                              │                             │
                              ▼                              ▼                             ▼
 AEP-0032 (memória) ──────► AEP-0033 (profile, trace) ──► AEP-0035 (I/O em escala) ──► AEP-0036 (shuffle)
  P-MEM-1 primeiro            (o trace do escalonador         (precisa de `bytes`,          (precisa de
                               precisa do AEP-0029)            LE-021)                       AEP-0035 + AEP-23)

 AEP-0039 (tipos) ──► AEP-0034 (AOT distribuível) ──► AEP-25 f3 / AEP-22 (cobertura AOT)
                       (o lowering consome a side-table)

 AEP-0038 (editions) — cedo: é o que permite partir coisas com aviso
 AEP-0037 (FFI) — por último: depois de #499 e do modelo de segurança
```

### Ondas

| Onda | O quê | Porquê agora | Quem |
|---|---|---|---|
| **0** (em curso) | AEP-0029 F1–F3; #499; #502; #508 | já começados | outras sessões — **não duplicar** |
| **1** | AEP-0038 (editions); AEP-0032 F1 (P-MEM-1); AEP-0039 F1 (propagação local) | fundações baratas; desbloqueiam tudo o resto sem tocar no escalonador | novo |
| **2** | AEP-0030 (scope, timers, handle); AEP-0033 F1 (`--profile`); AEP-0032 F2–F3 (handles, `MEMLIMIT`) | assentam no AEP-0029 | novo, depois de F2 do AEP-0029 na `main` |
| **3** | AEP-0034 (AOT distribuível); AEP-0035 F1–F2 (streaming, objectos); AEP-0033 F2 (`--trace`) | o que um serviço real precisa para ir para produção | novo |
| **4** | AEP-0031 (P > 1) — condicionado ao protótipo; AEP-0036 (shuffle); AEP-0037 (FFI) | os mais arriscados; só com as bases medidas | novo |

## 3. Critério de "ao nível do Go e do Rust"

Medido na mesma máquina, com o JSON versionado em `docs/language-engineering/benchmarks/results/`.
Os números de partida são os da [GAP analysis](AYIZE_RUST_GO_GAP_ANALYSIS.md) e do AEP-0029.

| Dimensão | Hoje | Alvo do plano | Referência | AEP |
|---|---|---|---|---|
| CPU escalar, programa distribuído | só via checkout + Homebrew | AOT ≤ 1,3× o Rust, a correr numa máquina limpa | Rust | 0034 |
| CPU escalar, interpretador | 6,0× o CPython em `fib`, 1,21× em `loop` (eram 15× e 3,6×) | paridade com CPython (LE-016) | CPython | — |
| Tarefas vivas | ~6 100 (tecto de threads, macOS) | 100 000 | Go: milhões | 0029 |
| Criar uma tarefa | ~39 µs (~19 µs com F2) | < 5 µs | Go: < 1 µs | 0029 |
| Núcleos usados por `spawn` | 1 | `AYIZE_PROCS` (omissão: núcleos) | Go: GOMAXPROCS | 0031 |
| Memória: ciclos | fogem | recolhidos; `ayize test --leaks` = 0 | Go/Rust: 0 | 0032 |
| Memória: limite | OOM do SO | `AYIZE_MEMLIMIT` → erro E05xx | GOMEMLIMIT | 0032 |
| Ler Parquet 10× maior que a RAM | impossível (lê tudo) | em lotes, RSS limitado | Polars/Arrow-rs | 0035 |
| HTTP P99 com 256 ligações | não medido | medido e publicado; ≤ 3× o Go | Go net/http | LE-019, #502 |
| Diagnosticar latência em produção | nada | `--profile` (pprof/folded) + `--trace` (Perfetto) | pprof, trace | 0033 |
| Compatibilidade | nenhuma promessa | editions efectivas; conformance por edição | Go 1, editions | 0038 |

## 4. O que fica de fora, de propósito

| Não fazemos | Porque | Em vez disso |
|---|---|---|
| Ownership, borrow checker, lifetimes | incompatível com tipagem gradual e REPL (LE-004) | isolamento por cópia + move-on-send |
| async/await | duas formas de concorrência (LE-005) | `spawn` M:N |
| Mutex, atomics na superfície | partilha mutável (LE-005) | canais |
| Tracing GC | RC já liberta de forma determinística (LE-003) | RC + colector de ciclos |
| Scheduler distribuído estilo Spark (DAG, retry, especulação) | sistema inteiro, não linguagem (LE-024) | shuffle por hash sobre `Transport`, um coordenador, falhas como erro |
| Kafka, gRPC, clientes cloud na stdlib | protocolos de nicho e pesados (LE-023) | pacotes git sobre `bytes` + `net` (+ FFI para o librdkafka) |
| Servidor de checksums central | serviço, não linguagem (LE-011) | `checksum` no lock + `vendor/` (#507) |
| Macros, `comptime` | legibilidade (R23) | reavaliar depois de `reflect` |
| Profiler próprio com UI | as ferramentas existem | exportar para pprof/folded e Perfetto |

## 5. Como cada AEP se fecha

Igual para todos (invariantes do `AGENTS.md`): conformance `.az` + `.out` onde a superfície muda;
`doc/index.html` na mesma PR, com exemplo executável; `cargo test --workspace`, conformance e
`gradcheck` com mais de 0 testes; `clippy -D warnings`; o número do §3 medido e anexado ao PR. Um
AEP só passa a `Final` com a implementação de referência na `main` (regra *spec-first* do AEP-1).
