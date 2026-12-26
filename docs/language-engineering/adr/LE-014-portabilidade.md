# LE-014 — Portabilidade: tiers de plataforma com CI, `--target` só para o que se executa

- **Estado:** Aceite (2026-12-25, pelo mantenedor), com a [revisão](#revisão-de-2026-12-25) da mesma data
- **Data:** 2026-12-21
- **Revisores:** Graydon (dono), Pike
- **Relacionados:** [LE-007](LE-007-backend-do-compilador.md), [LE-010](LE-010-biblioteca-padrao.md), [AEP-0034](../../aep/AEP-0034.md)

## Contexto

([toolchain](../evidence/audit-toolchain.md), [compilador](../evidence/audit-compiler.md))

- A CI corre só em ubuntu x86_64.
- O macOS ARM64 é a máquina de desenvolvimento e não está na CI.
- Windows não é testado e o CSPRNG falha lá (`crypto.rs:18`).
- ARM Linux é UNKNOWN; RISC-V e WASM não existem.
- O AOT gera objectos para o CPU do host (`get_host_cpu_name`, `llvm.rs:2839`), sem `--target`.

## Problema

Sem tiers declarados, "multiplataforma" é uma promessa implícita que ninguém verifica.

## Alternativas

| Opção | Avaliação |
|---|---|
| A. Suportar todas as plataformas da matriz do pedido | Sem CI, é overclaim |
| B. Só Linux | Ignora a plataforma real de desenvolvimento (macOS) |
| **C. Tiers explícitos ligados a CI** | **Escolhida** |

## Evidências

Ver o Contexto.

## Trade-offs

Declarar Windows como Tier 2 adia utilizadores Windows; é honesto.

## Decisão

| Tier | Plataformas | Garantia |
|---|---|---|
| 1 | linux-x64 e linux-arm64 (musl estático), macos-arm64 | CI bloqueante: cada host Tier 1 gera para cada alvo Tier 1, e o binário é executado no alvo; a conformance passa com o mesmo stdout |
| 2 | windows-x64, macos-x64 | A mesma execução e a mesma conformance, sem bloquear o merge |
| 3 | wasm32-wasip1 (só o interpretador, sem `net` nem threads) | A conformance que não usa rede nem tarefas; best effort |

O desenvolvimento em Linux continua em glibc, com os testes, o `jit-equiv` e o `aot_native` bloqueantes.

1. **Um alvo só é anunciado quando a CI executa nele os binários gerados.** Compilar não chega. Vale para o
   README, para a documentação e para a lista de alvos do `ayize`.
2. **`--target`** só aceita alvos desta tabela: primeiro no bundle, depois no AOT ([AEP-0034](../../aep/AEP-0034.md)).
3. CPU base do alvo por omissão no AOT (`--cpu=native` opcional), para que o binário corra noutras
   máquinas da mesma arquitectura.
4. RISC-V, FreeBSD e embedded: fora até haver pedido e CI.

## Justificação

Cada tier corresponde a uma verificação concreta; nada é declarado sem ela.

## Consequências

- A CI cresce com runners macOS, Windows e Linux arm64, gratuitos enquanto o repositório for público.
- Os binários Linux do `--target` não têm FFI: um binário musl estático não tem `dlopen`.

## Riscos

- A duração da CI. Mitigação: a matriz completa só em `main`, nas releases e nos PRs que tocam no runtime, no
  empacotamento ou no compilador.
- Se o repositório passar a privado, os runners passam a ser pagos, e o macOS é o mais caro.

## Estratégia de validação

- Tabela de alvos no README, ligada ao estado da CI de cada um.
- Um binário AOT construído em macOS com `--cpu` genérico corre noutro Mac ARM.

## Condições para revisão

- Uma plataforma Tier 2 com utilizadores relevantes passa a Tier 1.

## Revisão de 2026-12-25

| | Antes | Agora | Porquê |
|---|---|---|---|
| linux-arm64 | Tier 2 | Tier 1 | servidores arm64 são um destino comum, e há runner gratuito |
| Linux | glibc | musl estático nos alvos do `--target` | o binário glibc não corre numa glibc mais antiga (AEP-0034, F1) |
| macos-x64 | fora | Tier 2 | há runner Intel |
| Critério | compila e passa testes | a CI executa o binário gerado | é a única prova de que corre |
| Âmbito do `--target` | só AOT | bundle primeiro, AOT depois | o bundle cobre a linguagem inteira |
| Custo dos runners macOS | pago | gratuito | o repositório é público |

O Contexto acima descreve o estado a 2026-12-21.
