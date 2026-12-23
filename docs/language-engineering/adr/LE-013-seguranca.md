# LE-013 — Segurança: garantias separadas por camada, verificadas por testes negativos

- **Estado:** Aceite (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** Graydon (dono), Raschka
- **Relacionados:** [LE-006](LE-006-runtime-e-scheduler.md), [LE-010](LE-010-biblioteca-padrao.md), [LE-012](LE-012-interoperabilidade-e-abi.md), [modelo de segurança](../AYIZE_SECURITY_MODEL.md)

## Contexto

O `.az` não tem ponteiros nem `unsafe`. Índices, overflow e divisão por zero são verificados nos
dois tiers ([memória](../evidence/audit-memory.md)).

No código Rust há 281 blocos `unsafe` em produção, com documentação desigual (contagem
heurística):

| Crate | `unsafe` | Justificados |
|---|---:|---:|
| rt | 133 | ≈ 129 |
| stdlib | 71 | ≈ 35 |
| hal | 40 | ≈ 4 |
| rt-std | 22 | ≈ 18 |
| compiler | 14 | ≈ 7 |
| cli | 1 | 0 |

Nenhum crate tem `#![forbid(unsafe_code)]`. A CI tem `cargo-deny`, mas não tem fuzzer real,
Miri nem sanitizers ([toolchain](../evidence/audit-toolchain.md)).

## Problema

Não há um modelo de segurança escrito que diga o que é garantido, por quem e como se verifica.
Sem ele, "segura como Rust" é uma afirmação não verificável.

## Alternativas

| Opção | Avaliação |
|---|---|
| A. Verificação formal da linguagem | Desproporcionada para v0.3; sem especificação estável ([LE-018](LE-018-especificacao-da-linguagem.md)) |
| B. Confiar nos testes existentes | Não cobre parsers hostis nem `unsafe` |
| **C. Garantias por camada + testes negativos + fuzzing + higiene de `unsafe`** | **Escolhida** |

## Evidências

Ver o Contexto.

## Trade-offs

Não se declara nenhuma garantia formal; declara-se o que os testes demonstram.

## Decisão

1. **Três camadas de garantia**, escritas no [modelo de segurança](../AYIZE_SECURITY_MODEL.md):
   - **compilador:** nomes, retornos e tipos conhecidos;
   - **runtime:** bounds, overflow, div0, isolamento entre tarefas, deadlock;
   - **programador:** lógica, ordem de mensagens, uso de FFI.
2. **Testes negativos** na conformance: programas que têm de ser rejeitados, com o código
   esperado.
3. **cargo-fuzz** com corpus para os parsers não confiáveis: json, yaml, toml, gguf, safetensors,
   onnx, cabeçalhos HTTP, tokenizers.
4. **Higiene de `unsafe`:**
   - `#![forbid(unsafe_code)]` em lexer, parser, sema, typeck, interp, driver e lsp (hoje têm 0);
   - `clippy::undocumented_unsafe_blocks` como erro nos restantes.
5. **Miri** nos testes de `ayize-rt` que não usam FFI; ASan num job de CI noturno.
6. **Supply chain:** `cargo-deny` mantém-se; acrescentar hash de conteúdo aos pacotes `.az`
   ([LE-011](LE-011-gestor-de-pacotes.md)).
7. **Nenhuma garantia formal** sem prova.
8. **FFI** *(aprovado pelo mantenedor a 2026-12-23)*: um programa só carrega as bibliotecas nativas que quem o
   corre autorizou, uma a uma, pelo nome. Uma dependência pede, não autoriza. As nove regras, e o que não
   protegem, estão no [AEP-0037](../../aep/AEP-0037.md#regra-de-segurança). Não é uma *sandbox*. O `unsafe` do FFI
   fica todo no crate `ayize-ffi`.

## Justificação

Separar por camada diz onde está a responsabilidade e torna cada garantia testável.

## Consequências

- Os 13 testes `fuzz_*` artesanais passam a ser seeds do corpus.
- `os.set_env` (`os.rs:18`, `unsafe` `set_var`) tem de ser revisto sob `parallel.*`.

## Riscos

- O fuzzing encontra muitos defeitos de uma vez. É o objectivo; triagem por gravidade.

## Estratégia de validação

- 1 hora de fuzzing por parser sem crash na CI noturna.
- Contagem de `unsafe` sem justificação = 0.
- Pelo menos 30 testes negativos na conformance.

## Condições para revisão

- A introdução do FFI ([LE-012](LE-012-interoperabilidade-e-abi.md)) ou de memória partilhada.
