# LE-014 — Portabilidade: tiers de plataforma com CI, `--target` só para o que se testa

- **Estado:** Proposto
- **Data:** 2026-12-21
- **Revisores:** Graydon (dono), Pike
- **Relacionados:** [LE-007](LE-007-backend-do-compilador.md), [LE-010](LE-010-biblioteca-padrao.md)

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
| 1 | linux-x86_64, macos-arm64 | CI bloqueante: testes, conformance, jit-equiv, aot_native |
| 2 | linux-arm64, windows-x86_64 | Compila e passa a conformance na CI (não bloqueante), depois de corrigir o CSPRNG |
| 3 | wasm32-wasip1 (só o interpretador, sem `net` nem threads) | Compila; best effort |

1. **`--target`** do AOT só para triples Tier 1 e 2.
2. CPU genérico por omissão (`--cpu=native` opcional), para que o binário corra noutras máquinas
   da mesma arquitectura.
3. RISC-V, FreeBSD e embedded: fora até haver pedido e CI.

## Justificação

Cada tier corresponde a uma verificação concreta; nada é declarado sem ela.

## Consequências

- A CI cresce com um runner macOS (pago) e jobs Tier 2.

## Riscos

- O custo dos runners macOS. Mitigação: só nos PRs que tocam em compiler/rt/hal e em `main`.

## Estratégia de validação

- Matriz de CI publicada no README com o estado de cada tier.
- Um binário AOT construído em macOS com `--cpu` genérico corre noutro Mac ARM.

## Condições para revisão

- Uma plataforma Tier 2 com utilizadores relevantes passa a Tier 1.
