# Evidência — toolchain, stdlib, DX, CI e plataformas

> Auditoria a 2026-12-21, commit `ac0fbf7`, binário instalado 0.51.0 (construído antes de 023c4a8).

## CLI (real, `ayize --help`)
new, add, run, check, fmt, fix, test, serve, completions, repl, build, install, update, tree, publish, bench, lint, doc.

| Desejado | Estado | Real / evidência |
|---|---|---|
| new | IMPLEMENTED | `new <n> [--lib]` → Ayize.toml (edition "2026"), src/main.az, .gitignore |
| init | MISSING | |
| build | PARTIAL | bundle self-contained (runtime + payload, `pkg/payload.rs`); `--native` exige `--features jit` (binário distribuído não tem) |
| run | IMPLEMENTED | `--jit` sem a feature avisa e interpreta |
| check | IMPLEMENTED | E0431/E0432 são erros; W0004 aviso |
| test | IMPLEMENTED | `fn test_*`, `test.describe/it`, `fuzz`, `e2e` (`main.rs:528`). **Também corre `main()`** |
| bench | PARTIAL | 1000 iterações fixas, sem aquecimento nem estatística (`main.rs:1598`); `bench train` → JSON |
| fuzz | PARTIAL | sem subcomando; módulo `.az` `fuzz` (`modules.rs:7806`), seed fixa, sem shrinking |
| fmt | IMPLEMENTED | idempotente, preserva comentários |
| lint/vet | IMPLEMENTED | `lint` = diagnósticos de `check` resumidos |
| doc | IMPLEMENTED | `doc --out` (md+html), `serve doc|dev` |
| add / update | IMPLEMENTED | path / git tag / rev |
| remove | MISSING | |
| publish | PARTIAL | tag git anotada (+`--push`); sem registo |
| audit, profile, trace, debug, clean, doctor | MISSING | |
| version | PARTIAL | só `--version` |
| extras | — | `fix`, `tree`, `install`, `repl`, `completions` |

## Gestor de pacotes (`ayize-cli/src/pkg/`, 1544 LOC)
| Função | Estado | Evidência |
|---|---|---|
| Manifesto `Ayize.toml` | IMPLEMENTED | `manifest.rs:1-28`, parser TOML próprio |
| Lockfile `Ayize.lock` | IMPLEMENTED | `lock.rs:1-40`, SHA de commit; sem hash de conteúdo |
| Registo | MISSING (por desenho, estilo Go) | git/path; cache `~/.ayize/cache/git` (`git.rs:24`); depende de `git` no sistema (`git.rs:44`) |
| Semver | PARTIAL | `semver.rs:60`: Latest, Exact, Caret; sem `~`/ranges; primeira resolução ganha (`resolve.rs:206`) — não é MVS |
| Workspaces | BROKEN/STUB | `[workspace] members` parseado (`manifest.rs:118`), nunca usado |
| Offline | PARTIAL | reutiliza SHA em cache (`git.rs:209-213`); sem `--offline` |
| Assinatura, audit, SBOM, checksums | MISSING | |
| Validação de input | IMPLEMENTED | `validate_url`/`validate_ref` (`git.rs:55,94`) |
| Editions | STUB | `edition` parseado (`manifest.rs:132`), nunca lido |

## Testes
- Sem proptest/quickcheck/cargo-fuzz. 13 testes Rust `fn fuzz_*` artesanais (LCG + prefixos truncados, `catch_unwind`) em json, gguf, yaml, toml, tokenizer, spm, safetensors, regex, onnx, bpe.
- `gradcheck_*`: 25 testes passam (medido nesta auditoria).
- criterion em hal, interp, lexer, parser.
- Diferenciais: `ayize-cli/tests/jit_equivalence.rs`, `aot_native.rs` (interp vs JIT/AOT; LLVM 18); `ayize-compiler/tests/mir_equivalence.rs`.
- Conformance: 44 pares `.az/.out` + `ayize_modules/`; numeração com lacunas e dois "46". `45-linalg-gpu-threshold` depende das features do binário.

## LSP e depurador
| Capacidade | Estado | Evidência |
|---|---|---|
| Diagnósticos | IMPLEMENTED | `ayize-lsp/src/main.rs:333,380-410`, sync completo |
| Completion | IMPLEMENTED | `main.rs:415` |
| Code actions | IMPLEMENTED | `main.rs:430` |
| Hover, goto-def, references, rename, formatting, signature help, semantic tokens, symbols | MISSING | só initialize/shutdown/exit/didOpen/didChange/didClose/completion/codeAction (`main.rs:371-449`) |
| DAP / depurador | MISSING | `docs/DEBUGGING.md` é honesto sobre isso |

## Stdlib (67 ficheiros; 61 nomes em `MODULE_NAMES`, `modules.rs:18-27`)
| Categoria | Módulos | Notas |
|---|---|---|
| Core/colecções | collections, vec, error, context, retry, queue, flags, text, regex, unicode | |
| IO/FS/OS | io, fs, path, os | |
| Encoding | json, csv, toml, yaml, encoding (base64/hex/url), uuid | parsers próprios |
| Net | net (TCP, UDP), netsec (SSRF guard) | `std::net`; sem API DNS; `net` cru não passa pelo guard (documentado) |
| HTTP | cliente + servidor HTTP/1.1 artesanal (`http.rs`, 702 LOC), serve | |
| TLS | rustls 0.23 (ring) + native-certs | não artesanal; certificado expirado rejeitado (testado) |
| Crypto | CSPRNG `/dev/urandom` (`crypto.rs:18`); SHA-1/256/512, HMAC, PBKDF2, MD5 **artesanais** (`hash.rs`) | vectores FIPS passam; sem revisão constant-time; sem AEAD/assinaturas |
| Random | xoshiro256** (seed) vs crypto | separados |
| Time/log/metrics | time, log, metrics (ML) | sem tracing/OTel |
| Dados/BD | frame, arrow_io (opt), sqlite, postgres, mysql, sql_wire | ~11 kLOC de clientes wire próprios |
| Math | math, linalg, sci, stats, complex | |
| ML | tensor, autograd, nn, optim, gpt, llama, bpe, spm, gguf, onnx, safetensors, quant, kvcache, lora, rag, agent, dist, mpi_transport, … | |
| FFI | sem FFI para o utilizador | `extern` removido |

## Dependências externas (275 pacotes no Cargo.lock)
cli: clap, rustyline · lexer: logos · stdlib: rustls, rustls-native-certs, opt. arrow/parquet 60 · hal: opt. wgpu 22 · compiler: opt. inkwell 0.5 (LLVM 18 no sistema) · dev: criterion. `deny.toml` + job `cargo-deny` na CI.

## CI
O GitHub só lê `.github/workflows/` na raiz: `ayize-lang/.github/workflows/ci.yml` **nunca corre** (e contém `-- gradient`, falso-verde).
Jobs activos (raiz): fmt (só aviso), clippy (3 variantes, `-D warnings`), clippy-jit, test, conformance, jit-equiv, fuzz-smoke, bench-smoke, bench-train (sem gate), cargo-deny, vsix-smoke. **Só ubuntu-latest x86_64.** Sem Miri, sanitizers, cobertura, fuzzer real, gate de regressão de performance.

## Plataformas
| Plataforma | Estado |
|---|---|
| Linux x86_64 | IMPLEMENTED, testado na CI |
| macOS ARM64 | funciona localmente, sem CI |
| Windows | PARTIAL/não testado — `crypto.rs:18` abre `/dev/urandom` incondicionalmente |
| ARM Linux | UNKNOWN |
| RISC-V / WASM | MISSING |
| Cross-compilation | MISSING — AOT usa só `get_default_triple()` (`llvm.rs:2710,2833`) |

## Compatibilidade
Sem promessa de estabilidade; `edition` sem efeito; `docs/SPEC.md:11` diz "spec 1.0 … série 0.1.x" (a linguagem é v0.3). `AEP-0028.md:197` tem uma secção pontual de compatibilidade. Deprecações via avisos (W0021) + `ayize fix`.
