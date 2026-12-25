# LE-010 — Biblioteca padrão: fronteiras claras, criptografia auditada

- **Estado:** Aceite (2026-12-25, pelo mantenedor, com o AEP-0061): ver
  [Estado da execução](#estado-da-execução)
- **Data:** 2026-12-21
- **Revisores:** McKinney (dono), Graydon, Raschka
- **Relacionados:** [AEP-16](../../aep/AEP-0016.md), [AEP-18](../../aep/AEP-0018.md), [LE-003](LE-003-modelo-de-memoria.md), [plano da stdlib](../AYIZE_STANDARD_LIBRARY_PLAN.md)

## Contexto

A stdlib tem 61 módulos registados (`modules.rs:18-27`, ≈ 48 kLOC). É muito forte em ML e
dados; o TLS usa rustls e há uma guarda SSRF no cliente HTTP
([toolchain](../evidence/audit-toolchain.md)).

## Problema

- **Criptografia escrita à mão:** SHA-1, SHA-256, SHA-512, HMAC, PBKDF2 e MD5 (`hash.rs`). Os
  vectores de teste passam, mas não há revisão de tempo constante.
- **CSPRNG só via `/dev/urandom`** (`crypto.rs:18`), que falha em Windows.
- **Sockets sem fecho automático** (`net.rs:15-29`): fuga de fds.
- **Faltam:** timers, DNS e tracing.
- **Parsers não confiáveis escritos à mão** (JSON, YAML, TOML, GGUF, ONNX, HTTP), cobertos só
  por smoke tests de fuzz.
- **Sem fronteira escrita** entre stdlib, runtime e ecossistema.

## Alternativas

| Opção | Avaliação |
|---|---|
| A. Manter tudo in-tree, incluindo a criptografia | Contra "não implementar criptografia própria quando existe implementação consolidada" |
| B. Stdlib mínima, ecossistema faz o resto (Rust) | Contra a identidade "baterias incluídas" |
| **C. Stdlib ampla com fronteiras e dependências auditadas onde a segurança o exige** | **Escolhida** |

## Evidências

Ver o Problema. Nota: o invariante 7 diz *"zero dependências externas para o utilizador final"*.
Um crate Rust de compile-time não viola o invariante, porque o binário continua self-contained.

## Trade-offs

Mais crates no `Cargo.lock` (hoje 275 pacotes) contra criptografia revista por terceiros. O
`cargo-deny` já faz a vigilância de advisories.

## Decisão

1. **Substituir** `hash.rs` pelos crates RustCrypto (`sha1`, `sha2`, `hmac`, `pbkdf2`, `md-5`),
   mantendo a API `.az`. MD5 e SHA-1 ficam documentados como não seguros.
2. **CSPRNG via `getrandom`** (todas as plataformas Tier 1 e 2).
3. **RAII de handles** ([LE-003](LE-003-modelo-de-memoria.md)).
4. **Acrescentar:** `time.after`/`time.tick` ([LE-005](LE-005-modelo-de-concorrencia.md)),
   `net.resolve` (DNS) e um módulo `trace` com spans.
5. **Fronteira escrita:**
   - **runtime:** escalonador, memória, timers, reactor;
   - **stdlib:** tudo o que um programa `.az` importa;
   - **ecossistema:** pacotes git.
   Um módulo novo da stdlib exige AEP.
6. **Sem crescer a superfície ML** sem AEP (o AEP-16 já audita os builtins LLM).

### Estado da execução

| Ponto | Estado |
|---|---|
| 1. RustCrypto no `hash.rs` | feito |
| 2. `getrandom` no `crypto.rs` | feito; em Windows só se confirmou que compila, porque a CI ainda não corre lá |
| 3. Fecho automático de *handles* | feito (AEP-0032) |
| 4. `time.after`, `time.tick` e `trace` | feitos |
| 4. DNS | por fazer (AEP-0064) |
| 5 e 6. Fronteira e superfície ML | regras em vigor |

| Crate | Versão | Licença | Auditoria |
|---|---|---|---|
| `sha2` | 0.11.3 | MIT ou Apache-2.0 | não declarada |
| `sha1`, `md-5` | 0.11.0 | MIT ou Apache-2.0 | não declarada |
| `hmac`, `pbkdf2` | 0.13.0 | MIT ou Apache-2.0 | não declarada |
| `getrandom` | 0.4.4 | MIT ou Apache-2.0 | não declarada |

Antes da troca, o código antigo e os crates deram os mesmos bytes em 7268 casos: todos os tamanhos de 0 a 1099
bytes, chaves de HMAC de 0 a 199 bytes e PBKDF2 com vários tamanhos e iterações. Num Mac com Apple Silicon, o
SHA-256 de 256 MiB passou de 833 ms para 92 ms.

## Justificação

Separa o que é diferencial (ML, dados) do que é infra-estrutura onde a correcção tem de vir de
implementações revistas.

## Consequências

- As APIs `.az` de `hash` e `crypto` não mudam; muda a implementação.
- O plano da stdlib passa a ter um dono por categoria.

## Riscos

- Diferenças subtis de comportamento ao trocar a implementação. Mitigação: os vectores de teste
  actuais passam a ser testes de regressão.

## Estratégia de validação

- Vectores FIPS e RFC 4231 (HMAC) passam com a implementação nova.
- `crypto.token_hex` funciona num build Windows (CI Tier 2).
- O teste `sock.az` (300 `listen` sem `close` com `ulimit -n 256`) passa.
- `cargo deny check` verde.

## Condições para revisão

- Se uma dependência de segurança ficar sem manutenção (advisory RustSec).
