# Plano da biblioteca padrão

> **Data:** 2026-12-21 · **Commit:** `bf392ab` · **Base:** [auditoria](AYIZE_CURRENT_STATE_AUDIT.md),
> [evidência: toolchain e stdlib](evidence/audit-toolchain.md), [evidência: memória](evidence/audit-memory.md),
> [GAP analysis](AYIZE_RUST_GO_GAP_ANALYSIS.md) · **ADR:** [LE-010](adr/LE-010-biblioteca-padrao.md)
> · **Estado:** Proposta, para o Steering Committee.

## 1. Ponto de partida

A stdlib tem 67 ficheiros em `ayize-stdlib/src` (≈ 48 kLOC, o maior crate do workspace). Desses,
61 nomes estão registados em `MODULE_NAMES` (`ayize-interp/src/modules.rs:18-27`). A ponte
stdlib→`Value` vive em `modules.rs`. A stdlib é **o produto**: é nela que o código quente da Ayize
corre, como mostram os benchmarks `tensor`, `collections` e `strings`
([resultados](AYIZE_BENCHMARK_RESULTS.md)). Este plano não procura alargá-la. Procura
**arrumar fronteiras, tirar código artesanal de segurança e fechar lacunas de sistema** que
bloqueiam o resto do roadmap.

## 2. Inventário por categoria

Estados como na [GAP analysis](AYIZE_RUST_GO_GAP_ANALYSIS.md#0-como-ler).

| Categoria | Módulos reais | Estado | Evidência / notas |
|---|---|---|---|
| Core | built-ins do interpretador (`print`, `len`, `str`, `reflect`, `Ok`/`Err`), `error`, `flags`, `text`, `unicode` | IMPLEMENTED | `reflect(int)` dá E0425 ([front-end](evidence/audit-frontend.md)) |
| Collections | listas, mapas e `set` built-in; `collections`, `vec`, `queue` | IMPLEMENTED | `queue` é thread-safe com prioridade (`queue.rs:1-57`) |
| Memory | nenhum módulo exposto | MISSING | Não há estatísticas nem limites ([memória](evidence/audit-memory.md) §7) |
| Concurrency | `chan`, `select`, `spawn` (linguagem); `parallel` (`map`, `go`), `queue` | PARTIAL | Ver o [modelo de concorrência](AYIZE_CONCURRENCY_MODEL.md) |
| Async | — | NOT_APPLICABLE | async/await rejeitado (R17) |
| IO | `io` | PARTIAL | Lê e escreve ficheiros inteiros; não há streams nem handles abertos |
| FS | `fs`, `path` | IMPLEMENTED | |
| Net | `net` (TCP dial/listen, UDP), `netsec` (guarda SSRF e limites) | PARTIAL | Sem API DNS. Sockets sem fecho automático (B5). O `net` cru não passa pela guarda SSRF (documentado) |
| HTTP | `http` (cliente get/post/request/stream SSE e servidor HTTP/1.1 artesanal, `http.rs` 702 LOC), `serve` (compatível com OpenAI) | PARTIAL | O servidor herda o défice do escalonador (B2) |
| TLS | `tls` (rustls 0.23 com ring, rustls-native-certs) | IMPLEMENTED | Certificado expirado rejeitado (testado) |
| Crypto | `crypto` (CSPRNG, `token_hex`), `hash` (SHA-1/256/512, HMAC-SHA256, PBKDF2, MD5) | PARTIAL | Os hashes são **artesanais** (`hash.rs`). O CSPRNG lê `/dev/urandom` incondicionalmente (`crypto.rs:18`) e por isso falha em Windows (B12). Sem AEAD nem assinaturas |
| Time | `time` | PARTIAL | Não há `after`/`tick`/timers utilizáveis em `select` ([concorrência](evidence/audit-concurrency.md)) |
| Context | `context` (`background`, `with_timeout`, `cancel`, `is_done`, `err`) | PARTIAL | Só por polling. Não atravessa `spawn` (E0571) (`modules.rs:1594-1616`) |
| Process | `os.exec` | PARTIAL | Sem pipes, sinais nem gestão de processos filhos. O nível de detalhe não foi auditado (UNKNOWN) |
| OS | `os` (env, args, exec, exit) | IMPLEMENTED | `os.set_env` usa `std::env::set_var` (`os.rs:18`): risco com workers `parallel.*` vivos, não verificado |
| Encoding | `json`, `csv`, `toml`, `yaml`, `encoding` (base64/hex/url), `uuid` (v4, v7) | IMPLEMENTED | Parsers próprios, cobertos só por fuzz-smoke |
| Testing | `test` (`describe`/`it`), `fuzz`, `e2e` (via `ayize test`) | PARTIAL | `fuzz` sem shrinking (`modules.rs:7806`) |
| Benchmark | `ayize bench` (`bench_*`), `trainbench` (`bench train`) | PARTIAL | 1000 iterações fixas, sem estatística (`main.rs:1598`) |
| Log | `log` | IMPLEMENTED | Níveis e formato estruturado não auditados (UNKNOWN) |
| Trace | — | MISSING | Não há tracing nem spans |
| Metrics | `metrics` | NOT_APPLICABLE ao pedido | Métricas de **ML** (accuracy, F1…), não observabilidade operacional |
| Math | `math`, `linalg`, `sci`, `stats`, `complex` | IMPLEMENTED | matmul f64 multi-núcleo |
| Random | `random` (xoshiro256**, com seed, documentado como não seguro) e `crypto` (seguro) | IMPLEMENTED | A separação seguro/não seguro está correcta |
| FFI | — | MISSING | `extern` removido. Ver [LE-012](adr/LE-012-interoperabilidade-e-abi.md) |

### 2.1 Domínio de identidade (ML e dados)

`tensor`, `autograd`, `nn`, `optim`, `gpt`, `llama`, `bpe`, `spm`, `tokenizer`, `gguf`, `onnx`,
`safetensors`, `quant`, `kvcache`, `lora`, `rag`, `agent`, `chat`, `vllm`, `dist`,
`mpi_transport`, `dlpack`, `image`, `checkpoint`, `model`, `trainbench`, `energy`, `frame`,
`arrow_io` (opcional), `sqlite`, `sqlite_write`, `postgres`, `mysql`, `sql_wire`.

O autograd é verificado por gradcheck (25 testes passam nesta auditoria), e os logits do GPT-2
batem com o HuggingFace ([VALIDACAO.md](../VALIDACAO.md)). É a parte mais madura e diferenciadora,
e **fica fora do âmbito deste plano**: a sua evolução segue os ADR-0003 a 0010.

## 3. Fronteiras: núcleo, runtime, stdlib e ecossistema

| Camada | Pertence aqui | Exemplos actuais | Regra |
|---|---|---|---|
| **Núcleo da linguagem** | Sintaxe e semântica que não se exprimem como função | `chan`, `<-`, `select`, `spawn`, `defer`, `match`, `?`, literais de colecção | Só muda via AEP *Standards Track* |
| **Runtime** | Serviços que a semântica exige em qualquer tier | escalonador (`sched.rs`, `conc.rs`), canais, refcount e futuro colector de ciclos, guardas de recursão e overflow, captura de pânicos | Tem de existir no interpretador **e** no AOT (contrato do AEP-5) |
| **Stdlib** | APIs estáveis, sem dependências externas em runtime, usadas pela maioria dos programas do domínio | `io`, `fs`, `json`, `http`, `tls`, `time`, `context`, `tensor`, `autograd`, `nn` | Entra com AEP; é coberta por conformance |
| **Ecossistema (pacotes)** | Clientes de protocolos específicos, integrações de nicho | Candidatos: `postgres`, `mysql`, `sql_wire`, `vllm`, `mpi_transport` | Pacotes git (`ayize add`); podem continuar a ser mantidos pelo projecto |

### 3.1 Candidatos a sair do binário por defeito

| Módulo | Razão | Proposta | Prio |
|---|---|---|---|
| `postgres`, `mysql`, `sql_wire` (≈ 11 kLOC de protocolos wire próprios, na feature `sql`, que está no default) | Superfície de ataque grande (parsers de rede artesanais) para um caso de uso secundário | Manter `sqlite` na stdlib. Os clientes de rede passam a feature opcional, depois a pacote. Deprecação de um ciclo com aviso | P2 |
| `arrow_io` (arrow e parquet 60, pesados) | Já é opcional | Manter opcional | — |
| `vllm`, `mpi_transport` | Dependem de infra externa | Mantêm-se atrás de feature; reavaliar com o ADR-0009 | P3 |

A [LE-010](adr/LE-010-biblioteca-padrao.md) é que decide. Retirar qualquer módulo do default exige
migração anunciada (ver a [LE-015](adr/LE-015-compatibilidade-retroactiva.md)).

## 4. Código sensível escrito à mão

| Código | Hoje | Decisão | Justificação |
|---|---|---|---|
| SHA-1, SHA-256, SHA-512, HMAC-SHA256, PBKDF2, MD5 (`hash.rs`) | Artesanais. Os vectores FIPS passam (`sha256("abc")` e o HMAC de referência), sem revisão de tempo constante | **REPLACE** por RustCrypto (`sha2`, `sha1`, `md-5`, `hmac`, `pbkdf2`) atrás da mesma API `.az` | Princípio do pedido: não implementar criptografia própria quando existem implementações consolidadas |
| CSPRNG (`crypto.rs:18`, lê `/dev/urandom`) | Só Unix | **REPLACE** por `getrandom` | Corrige o Windows (B12) e usa a syscall certa em cada SO |
| Servidor HTTP/1.1 (`http.rs`) | Artesanal | **KEEP + fuzz** | Não há alternativa pequena sem runtime async (hyper puxa tokio). Alvos de fuzz na [LE-013](adr/LE-013-seguranca.md) |
| Parsers JSON, YAML, TOML, GGUF, ONNX, safetensors, tokenizers | Artesanais, com fuzz-smoke LCG | **KEEP + cargo-fuzz** | São entrada não confiável (pesos descarregados); ver o [modelo de segurança](AYIZE_SECURITY_MODEL.md#6-fuzzing) |
| Clientes SQL wire | Artesanais | Ver §3.1 | |

### 4.1 Impacto das dependências novas

- **Só em tempo de compilação.** As crates RustCrypto e `getrandom` são Rust puro e ligam-se
  estaticamente. O binário continua self-contained, por isso o **invariante 7 mantém-se**.
- **Supply chain:** o `deny.toml` (advisories RustSec, lista de licenças, fontes) e o job
  `cargo-deny` da CI cobrem as novas crates sem configuração extra. Licenças MIT/Apache-2.0,
  compatíveis com o projecto.
- **Tamanho:** UNKNOWN. Medir o delta do binário release antes e depois. Critério de aceitação:
  ≤ 1 % de aumento, a confirmar.
- **API `.az`:** inalterada. A conformance e os vectores de teste actuais servem de prova de
  equivalência.

## 5. Lacunas e propostas

| ID | Lacuna | Proposta | Depende de | Prio |
|---|---|---|---|---|
| S1 | Sockets sem fecho automático (B5) | Handle refcontado com fecho no `Drop` (padrão `ChanRef` já existente); `close()` explícito continua válido e idempotente | — | **P0** |
| S2 | Não há timers para `select` | `time.after(ms) -> chan`, `time.tick(ms) -> chan`; `select` com timeout sem sintaxe nova | escalonador com timers ([concorrência](AYIZE_CONCURRENCY_MODEL.md)) | P1 |
| S3 | `context` não atravessa tarefas | Contexto ligado ao *scope* de tarefas: cancelar o scope cancela as filhas; `ctx.done()` como canal utilizável em `select` | S2, scopes estruturados | P1 |
| S4 | CSPRNG só Unix; hashes artesanais | §4 | — | P1 |
| S5 | Sem DNS | `net.lookup(host) -> Result(list<string>)`, bloqueante e envolvido em `conc::blocking` | — | P2 |
| S6 | Sem observabilidade operacional | `trace` mínimo (spans com nome, duração, atributos, export JSON lines); integração com `--trace` do runtime ([toolchain](AYIZE_TOOLCHAIN_PLAN.md)). Export compatível com OpenTelemetry: **DEFER** | runtime trace | P2 |
| S7 | `log` estruturado | Auditar níveis e formato (UNKNOWN); se faltar, `log.info(msg, campos: map)` com saída JSON opcional | — | P2 |
| S8 | `io` só de ficheiro inteiro | Streams com handle e leitura por linhas/blocos, com fecho no `Drop` (mesmo mecanismo do S1) | S1 | P2 |
| S9 | Processos | `os.spawn_process` com pipes stdin/stdout, `wait`, `kill`, código de saída como `Result` | S1 | P3 |
| S10 | `bench` sem estatística | Ver o [plano da toolchain](AYIZE_TOOLCHAIN_PLAN.md#5-testes-benchmarks-e-fuzzing) | — | P2 |
| S11 | `os.set_env` com workers vivos | Verificar o risco (UNKNOWN). Se confirmado, erro E05xx quando há workers `parallel.*` activos | — | P2 |
| S12 | `reflect(int)` falha | Tipos primitivos também com `TypeInfo` | — | P3 |

## 6. Regras de evolução

1. **Nenhum módulo novo de ML sem AEP.** O domínio já tem muitos módulos e a sobreposição é um
   risco de legibilidade (ADR-0011).
2. **Uma forma óbvia:** não acrescentar uma função que se compõe com `|>` mais as existentes.
3. **Níveis de estabilidade por módulo:** *estável* (coberto pela política de compatibilidade
   da [LE-015](adr/LE-015-compatibilidade-retroactiva.md)) ou *experimental* (pode mudar entre
   minors). Hoje a lista é mantida na doc (`doc/index.html`, secção stdlib). Um marcador
   `@experimental` só faz sentido **depois** de as anotações serem verificadas. Hoje são
   aceites e ignoradas (B11), e um marcador ignorado seria uma promessa silenciosa.
4. **Erros como valores em toda a API:** nenhuma função da stdlib usa `panic!`, `unwrap()` ou
   `expect()` em caminhos de produção. Hoje a contagem heurística dá 37/52/3 na stdlib
   ([memória](evidence/audit-memory.md) §6e), a rever caso a caso.
5. **Toda a mudança de API leva exemplo executável em `doc/index.html` na mesma PR**
   (invariante 6).

## 7. Critérios de aceitação

| Item | Critério verificável |
|---|---|
| S1 | Sonda `sock.az` (300× `net.listen` sem `close`, `ulimit -n 256`) termina sem `os error 24` |
| S2 | Conformance nova: `select` com `time.after(10)` escolhe o ramo do timeout de forma determinista |
| S3 | Conformance nova: cancelar o scope termina as filhas; `ctx` usado numa tarefa sem E0571 |
| S4 | `cargo tree` mostra RustCrypto e `getrandom`; os vectores FIPS e HMAC da auditoria passam; `crypto.token_hex` funciona num runner Windows |
| §3.1 | Com `--no-default-features --features sqlite` o binário constrói e a conformance passa; delta de tamanho publicado |
| Regra 4 | `clippy::unwrap_used`/`expect_used` a `deny` em `ayize-stdlib` (com as excepções justificadas por escrito) |
