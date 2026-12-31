# Plano de implementação

> **Data:** 2026-12-31. **Base:** o ramo `develop`, que junta a `main` (435c2035) e todo o trabalho que estava em ramos.
> Este é o único plano em vigor. O [ROADMAP](ROADMAP.md) explica o backend nativo e a GPU, e o
> [roadmap de 2026-12-21](language-engineering/AYIZE_IMPLEMENTATION_ROADMAP.md) fica como histórico.
>
> **Estado de cada documento:** [AEPs](aep/README.md#o-que-está-fechado-e-o-que-falta-2026-12-31) ·
> [ADRs](adr/README.md) · [ADRs da linguagem](language-engineering/adr/README.md).

## Regras

- **Uma fase, uma aprovação.** Uma fase nova só começa quando o mantenedor a aprova. Estar neste plano não chega.
- **Fechada quer dizer:** especificação, código, testes positivos e negativos, documentação em português e inglês, e a
  suite toda a passar.
- **Dois trabalhos em paralelo não mexem nos mesmos ficheiros.** As faixas abaixo foram separadas por isso.
- **Um só ramo de integração.** O trabalho entra na `develop`, e a `main` segue-a por *fast-forward*.

## O que entrou agora na `develop`

| Trabalho | AEP | PR no GitHub |
|---|---|---|
| `ayize test --model`: verificar um modelo | 69 (3/3) | 673 |
| Asserções que mostram os valores | 73 (PR 1) | 670 |
| `Frame`: texto e janelas (`rolling`) | — | 671 |
| `plot` em SVG e HTML | 76 (F1) | — |
| Tipos de outros módulos (`lib.P`) e `ayize add` por URL | 75 (F1, F2) | — |
| Criptografia pós-quântica e o exemplo `chat-pq` | 63 | — |
| O tipo `decimal` | 74 (F1) | — |
| Structs entre tarefas | 66 (F2) | — |

## 0. Publicar o que está pronto

Só o mantenedor pode fazer os passos marcados com **M**.

1. **M** — `push` da `develop` e da `main`. As PRs 670, 671 e 673 ficam contidas nelas e podem fechar-se.
2. Ver a CI em Linux, Windows e macOS. Aqui só se testou em macOS arm64.
3. Refazer a versão 0.55.0 sobre a `main` nova: as notas do ramo `release/v0.55.0` são anteriores a tudo isto. Medir CPU e
   rede com o Mac parado.
4. **M** — criar o ambiente `release` no GitHub, com revisor e *tags* `v*`, e a chave `AYIZE_TOOLCHAIN_KEY`. Sem ela, o
   `ayize toolchain add` não tem o que descarregar (AEP-0034).
5. Instalar com JIT e GPU, e publicar a extensão 0.2.14.

## 1. A F4 da tipagem estática (AEP-0043): primeiro

**É o único trabalho escrito que não entrou na `develop`.** Está no ramo `feat/tipagem-estatica-f4`, completo e testado
contra a `main` de 2026-12-26. Desde então o verificador de tipos ganhou a pureza, os operadores entre colunas, o `decimal` e os
tipos entre módulos, e os dois lados mudaram o mesmo código de maneiras diferentes. São 45 ficheiros em conflito, com
cerca de 3000 linhas.

Vem primeiro porque muda a linguagem: cada exemplo escrito antes dela é mais um para migrar. O AEP-0075 F3 e o
AEP-0043 F5 esperam por ela.

| Passo | O que fazer | Pronto quando |
|---|---|---|
| 1.1 | `ty.rs`: juntar `Unknown`, `Obj` e `Chan` da F4 com `Decimal` e `map_named` | o crate compila |
| 1.2 | `check.rs` e `native.rs`: tirar o modo *soft* e `is_known_expr`; refazer por cima as colunas, o `decimal` e as chaves secretas | testes do `ayize-typeck` verdes |
| 1.3 | A pureza (`trusting`, `open`, `memo`) sobre os tipos novos: onde ela lia `dyn`, passa a ler `Unknown` | `pureza` verde |
| 1.4 | `program.rs`: as voltas de inferência com vários módulos (AEP-0075) | conformance `93` e `94` verdes |
| 1.5 | `ayize fix` por todo o corpus; anotar à mão o resto (cerca de 7300 linhas de exemplos novas desde o ramo) | conformance, exemplos, doc e tutor verdes, sem `dyn` implícito |
| 1.6 | JIT e AOT, doc em inglês, `CHANGELOG` | `jit_equivalence` e `aot_native` verdes |

## 2. Faixas em paralelo

### Linguagem (depois da fase 1)

1. AEP-0075 F3: o `check` verifica as chamadas a outros módulos.
2. AEP-0075 F4: LSP, `ayize doc` e o pacote `axum` anotado. Publicar o `axum`.
3. AEP-0043 F5: larguras fixas (`u8`, `i32`…) no JIT, no AOT e no `ffi`.
4. Escrever no [SPEC](SPEC.md) os AEPs 53, 54, 56 a 60 e 62. O código está feito, e só isto falta para os fechar.
5. AEP-0048 F4 a F6: parâmetros com omissão, strings de várias linhas, operadores por contrato.

### Testes (independente)

1. AEP-0073 PR 2: a gramática das anotações, com `@test`, `@ignore`, `@timeout`, `@tag` e `@fails`.
2. PR 3: `@cases`. PR 4: *snapshots*. PR 5: `@bench` e `ayize fix --test-annotations`.
3. Depois, cada uma com o seu AEP: resultados em JSON e JUnit, testes de carga, integração com a CI.

### Dados e notebook (independente)

1. AEP-0076 F2: `plot` em PNG. F3: o REPL verifica os tipos e aceita `spawn`.
2. AEP-0076 F4 e F5: o kernel de Jupyter, com tabelas, gráficos, *Tab* e interrupção.
3. Um notebook de exemplo em `examples/dados/`.

### `sql` e dinheiro (por esta ordem)

1. AEP-0066 F3: contratos, tipos, erros, pool e transacções no módulo `sql`.
2. AEP-0066 F5: a suite de conformidade. F4: os drivers saem para pacotes.
3. AEP-0074 F2: `Monetary`. F3: formatos por país.
4. AEP-0074 F4 (JSON e bases de dados), depois do `sql`. F5: colunas `decimal` no `Frame`.

### Rede e criptografia (independente)

1. AEP-0064 F1: TLS pós-quântico e mTLS. F2: DNS e sockets Unix, que fecha também o AEP-0061.
2. AEP-0064 F3 e F4: codificações e WebSocket.
3. AEP-0065: módulo `packet`, `ping`, sockets *raw* e TUN.
4. AEP-0063: revisão externa da API. **M** — escolher quem a faz.

### Treino e serviços (independente)

1. AEP-0046 F3 (ver o que o AEP-0069 já deu) e F4: o ciclo de treino à mão, no tutor.
2. AEP-0047 F2 e F3: `einsum`, `gather`, `nn.no_grad`.
3. AEP-0040: paragem limpa e TLS no servidor de vários núcleos.
4. AEP-0049 F1b a F4: fusos horários, compressão, `os.spawn`, `bigint`.

## 3. Por propor ou decidir

| O quê | Falta |
|---|---|
| AEP-0070 (pacote de modelo) e AEP-0071 (servir e fazer deploy) | escrever a proposta. Servir um modelo exige uma tarefa dona e um canal |
| [ADR-0013](adr/0013-linguagem-de-sistemas.md) e AEPs 77 a 82: linguagem de sistemas, `needs`, posse, nativo, tipos, concorrência, baixo nível | o mantenedor decidir o âmbito e a ordem. Nada começa antes da F4 do AEP-0043. O 77 pode avançar sozinho |
| AEPs 30, 33, 35, 41 e 45, entregues mas em `Draft` | o comité aceitar |
| LE-012, 017, 022, 023 e 024, com código mas em `Proposto` | o comité decidir |
| ADR-0001 a 0009: âmbito, tensores, autograd, precisão mista, GPU, NPU, vários nós | o comité decidir a ordem. O ADR-0003 vem antes dos outros |
| ADR-0012, fase 3: desempenho do estilo funcional | aprovação |
| Os pacotes `rpandas` e `numrs` | decidir o que lhes fazer |

## Ramos que ficam guardados

Não se apagou nenhum ramo.

- **Por usar:** `feat/tipagem-estatica-f4` (fase 1) e `release/v0.55.0` (notas da versão).
- **Já contidos na `develop`:** `feat/test-model`, `feat/test-assercoes`, `feat/frame-texto-rolling`, `fix/gc-cycles-estavel`,
  `feat/plot`, `feat/add-por-url`, `docs/aep-0075`, `feat/aep-0075-f2`, `feat/chat-pq`, `feat/cripto-*`,
  `feat/aep-0074-f1-decimal` e `feat/aep-0066-f2-linguagem`. Deste último ficou de fora a resolução de tipos de módulos, que
  o AEP-0075 já faz.
- **Substituídos por PRs já na `main`:** `feat/contrato-modelo`, `feat/modelos-builtin`, `docs/aep-0069`,
  `docs/aep-rede-cripto`, `fix/check-import-circular`, `feat/aep-0034-fase3`, `feat/test-fase0`,
  `feat/gc-geracoes-objectos`, `proto/p-sched-2`, `ensaio-f3-dataset`, `wip/rustcrypto-substituido` e
  `claude/gifted-kilby-d2e2b3`.
