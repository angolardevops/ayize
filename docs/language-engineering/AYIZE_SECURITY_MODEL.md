# Modelo de segurança da Ayize

> **Data:** 2026-12-21 · **Commit:** `bf392ab` · **Base:** [auditoria](AYIZE_CURRENT_STATE_AUDIT.md),
> [evidência: memória e segurança](evidence/audit-memory.md), [front-end](evidence/audit-frontend.md),
> [concorrência](evidence/audit-concurrency.md), [toolchain e stdlib](evidence/audit-toolchain.md)
> · **ADR:** [LE-013](adr/LE-013-seguranca.md) · **Estado:** Proposta.
>
> **Este documento não declara nenhuma garantia formal.** Cada garantia abaixo é *empírica*:
> código identificado e uma sonda executada. A §8 diz que evidência seria precisa para passar a
> uma garantia formal.

## 1. Três camadas de responsabilidade

Uma propriedade só conta como garantia quando se sabe **quem** a garante.

| Camada | Garante | Como se verifica |
|---|---|---|
| **Linguagem / compilador** (estático) | O que `ayize check` rejeita antes de correr. Como `ayize run` corre a análise completa e erros bloqueiam a execução (`ayize-driver/src/lib.rs:54-115`), estas garantias valem também para `run` | Programas inválidos em `conformance-neg/static/` (§5) |
| **Runtime** (dinâmico) | Verificações durante a execução que transformam uma operação inválida num erro com código, nunca em UB | Programas em `conformance-neg/runtime/` com o código esperado |
| **Programador** | Tudo o que nenhuma das camadas acima cobre hoje | Lista explícita (§1.3), a encolher ao longo do roadmap |

### 1.1 Garantias estáticas actuais

O typeck é gradual e trata identificadores e chamadas como `Ty::Dyn` (`ayize-typeck/src/program.rs:1-67`).
Por isso a camada estática é **fina**:

| Rejeitado por `check` | Código | Exemplo verificado |
|---|---|---|
| Tipos incompatíveis entre literais | E0510 | `1 + "a"` |
| `let` anotado com literal incompatível | E0510 | `let t: int = "hello"`, `let d: int = 2.5`, `let t: int = nil` |
| Retorno incompatível com a anotação | E0510 | `fn f() -> int { return "s" }` |
| Nome desconhecido | E0425 | `retrun` |
| Variável não usada / import não usado | E0431 / E0432 | |
| Método em falta num `impl Contrato for T` explícito | E0560 | |
| Variável sem inicialização | SyntaxError | `let x` |

**Não** é rejeitado estaticamente (falha só em runtime ou passa): `a + "x"` com `a` inteiro,
argumentos de tipo errado (E0554 em runtime), `let ys: list<int> = ["a"]` (aceite), `match` não
exaustivo (E0547 em runtime), variante inexistente (aceite), anotações desconhecidas (aceites) e
instruções de topo com `fn main` (**descartadas em silêncio**, B4).

### 1.2 Garantias de runtime actuais

| Verificação | Código | Interpretador | AOT |
|---|---|---|---|
| Índice fora dos limites | E0502 | ✅ | ✅ (mensagem genérica) |
| Overflow inteiro (incluindo `MIN / -1`) | E0521 | ✅ | ✅ (sem operandos) |
| Divisão inteira por zero | E0501 | ✅ | ✅ |
| Recursão excessiva | E0522 (limite 10 000, `eval.rs:1579`) | ✅ | ❌ **SIGSEGV ou pendura** (B3) |
| Send num canal fechado / duplo close | E0572 / E0565 | ✅ | n/a (sem canais no AOT) |
| Deadlock (todas as tarefas bloqueadas em canais) | E0576 | ✅ | n/a |
| Isolamento entre tarefas (valor não atravessável, captura mutada) | E0571 / E0558 | ✅ | n/a |
| Tipo de argumento e de campo anotado | E0554 / E0556 | ✅ | UNKNOWN |
| `match` sem ramo correspondente | E0547 | ✅ | o lowering verifica a exaustividade (`lower.rs:2262`) |
| Guarda SSRF no `http` (bloqueia 127.0.0.1 e 169.254.169.254) | erro `blocked host` | ✅ (testado) | via ponte rt-std (UNKNOWN) |
| Validação de certificados TLS (rustls) | erro `certificate expired` | ✅ (testado) | UNKNOWN |

### 1.3 Responsabilidade do programador (hoje)

1. **Fechar sockets** com `close()`. Não há fecho automático (B5; `net.rs:15-29`).
2. **Evitar ciclos de referências**, incluindo `let f = fn(x) => … i …` num laço, que cria o
   ciclo scope → closure → scope (B1; ≈ 1,1 KB por iteração).
3. **Não chamar `os.set_env` com workers `parallel.*` activos** (`os.rs:18`; risco não verificado).
4. **O `net` cru não passa pela guarda SSRF.** Só o `http` a aplica (documentado).
5. **Não confiar em `let` para imutabilidade do valor**: só a ligação é (tendencialmente) imutável (W0017).
6. **No AOT, evitar recursão profunda** (B3).

## 2. Ameaças, estado e proposta

| Ameaça | Estado actual | Evidência | Proposta | Prio |
|---|---|---|---|---|
| Memory safety (código `.az`) | Sem ponteiros nem aritmética de ponteiros; bounds verificados; RC sem use-after-free observado. Fugas por ciclos (não são UB) | [memória](evidence/audit-memory.md) §1, §6 | Colector de ciclos ([modelo de memória](AYIZE_MEMORY_MODEL.md)) | P0 |
| Memory safety (Rust) | 281 blocos `unsafe`, documentação desigual (§3) | idem §5 | `clippy::undocumented_unsafe_blocks` a `deny`; `#![forbid(unsafe_code)]` nos crates sem `unsafe` | P1 |
| Type safety | Gradual: o que não é rejeitado estaticamente é verificado em runtime (E0510/E0554/E0556). Nenhum caminho observado aceita silenciosamente uma operação mal tipada, excepto `list<int>` com strings | [front-end](evidence/audit-frontend.md) | Typeck com tipos de locais; anotações genéricas verificadas ([tipos](AYIZE_TYPE_SYSTEM_DESIGN.md)) | P1 |
| Thread safety | Não há estado mutável partilhado entre tarefas em `.az` (cópia `SendValue`/`OwnedValue`, `sched.rs:95-115`). O refcount do AOT é não atómico, mas o AOT é single-threaded | [concorrência](evidence/audit-concurrency.md) | Manter o isolamento quando o escalonador passar a M:N; verificação estática de "atravessável" | P1 |
| Null safety | `nil` é um valor livre; `nil + 1` → E0510 em runtime | [front-end](evidence/audit-frontend.md) | `nil` só em `?T` quando o tipo é conhecido | P2 |
| Integer overflow | Verificado sempre, nunca faz wrap (E0521) | idem | Manter. Diferencial positivo face a Rust (release) e Go | — |
| Bounds | Verificados (E0502); índices negativos contam do fim | idem | Manter; documentar os negativos na spec | — |
| Undefined behaviour | Nenhum caminho de UB conhecido em `.az`. **Excepção:** o stack overflow no AOT acaba em SIGSEGV | sonda `no5.az` | Guarda de profundidade ou guard page → E0522 | P0 |
| Pânicos | No interpretador, um `panic!` Rust vira `[E0500]` (fronteira por `thread::join`); no binário AOT aborta com SIGABRT | [memória](evidence/audit-memory.md) §6f | fronteira no AOT: hook de pânico → `[E0500]` + exit 1 (B6) | P0 |
| Fronteiras unsafe | A linguagem não expõe `unsafe`; o FFI só abre bibliotecas autorizadas, e o que o C faz fica fora de qualquer garantia | — | O FFI futuro como capacidade explícita, num módulo isolado ([LE-012](adr/LE-012-interoperabilidade-e-abi.md)) | P2 |
| Supply chain (Rust) | `deny.toml` (advisories, licenças, fontes) e job `cargo-deny`; 275 pacotes no `Cargo.lock` | [toolchain](evidence/audit-toolchain.md) | Manter; rever `bans` (múltiplas versões só avisam) | P2 |
| Supply chain (pacotes `.az`) | Lock com SHA de commit; validação de URL e ref (`git.rs:55,94`); sem hash de conteúdo nem assinatura | idem | Hash de conteúdo no lock, assinatura DEFER ([toolchain](AYIZE_TOOLCHAIN_PLAN.md#3-gestor-de-pacotes)) | P2 |
| Vulnerabilidades em dependências | Cobertas pelo `cargo-deny` | idem | — | — |
| Código criptográfico | **Feito** (LE-010): os hashes eram artesanais e o CSPRNG só Unix | `hash.rs`, `crypto.rs` | RustCrypto + `getrandom` ([stdlib](AYIZE_STANDARD_LIBRARY_PLAN.md#4-código-sensível-escrito-à-mão)) | P1 |
| Parsers de entrada não confiável | JSON, YAML, TOML, GGUF, ONNX, safetensors, tokenizers, HTTP, SQL wire, todos artesanais; fuzz-smoke LCG | idem | `cargo-fuzz` (§6) | P1 |
| Rede (SSRF) | Guarda no `http`, não no `net` cru | idem | Manter; documentar o `net` como "capacidade crua" | — |
| Sandboxing | Nenhum: um programa `.az` tem as permissões do processo | — | Ver a §7 (hipótese) | P3 |
| Segurança do compilador | O compilador processa só código local; o AOT invoca `cc` (`$CC` ou `cc`, `native_link.rs:35`) | [compilador](evidence/audit-compiler.md) | Documentar que `$CC` é confiável por definição; builds reprodutíveis (hoje não são) | P2 |
| Segurança do runtime | Exaustão de fds (B5) e de memória por ciclos (B1); escalonador O(n²) explorável como DoS num servidor (B2) | auditorias | S1 do [plano da stdlib](AYIZE_STANDARD_LIBRARY_PLAN.md); [concorrência](AYIZE_CONCURRENCY_MODEL.md); limite de memória (G27) | P0/P1 |

## 3. Inventário de `unsafe` (contagem heurística, só código de produção)

| Crate | Blocos `unsafe` | Com justificação | Categorias |
|---|---:|---:|---|
| `ayize-rt` | 133 | ≈ 129 | ABI C do runtime AOT |
| `ayize-stdlib` | 71 | ≈ 35 | dlopen IOReport/NVML (`energy.rs`), MPI, DLPack, `getrusage`, `set_var` |
| `ayize-hal` | 40 | ≈ 4 | CUDA (`cuda_device.rs`) |
| `ayize-rt-std` | 22 | ≈ 18 | ponte runtime ↔ interpretador |
| `ayize-compiler` | 14 | ≈ 7 | JIT, ponteiro cru para `MirProgram` (`eval_mir.rs:1362`) |
| `ayize-cli` | 1 | 0 | `isatty` |
| interp, parser, sema, typeck, lexer, lsp, driver | 0 | — | — |
| **Total** | **281** | ≈ 193 | |

Nenhum crate tem `#![forbid(unsafe_code)]`. Proposta: `forbid` nos sete crates com 0 blocos
(barato, protege contra regressões) e justificação obrigatória nos restantes, começando pelo
`ayize-hal` (≈ 10 % justificados).

## 4. Violações conhecidas

| ID | Violação | Invariante | Proposta |
|---|---|---|---|
| B1 | Fuga de memória com ciclos, incluindo closures ligadas por `let` | previsibilidade | Colector de ciclos síncrono ([memória](AYIZE_MEMORY_MODEL.md)) |
| B3 | AOT: recursão infinita → SIGSEGV (exit 139) ou processo pendurado | "sem pânico, sem silêncio" | Contador de profundidade no código gerado, ou guard page com handler → E0522 |
| B4 | Instruções de topo descartadas em silêncio quando há `fn main` | "sem falha silenciosa" | Erro de parse, ou aviso que bloqueia |
| B5 | Sockets não fechados automaticamente → `os error 24` | gestão de recursos | `Drop` no handle |
| B6 | Pânico Rust aborta o binário AOT (o interpretador já converte) | "erros como valores" | hook de pânico no `ayize-rt` |
| B7 | Erro numa filha `spawn` perde-se se a main sair (exit 0) | "sem falha silenciosa" | Concorrência estruturada: a main espera o scope ou reporta as falhas ([concorrência](AYIZE_CONCURRENCY_MODEL.md)) |

## 5. Plano de testes negativos

Proposta: um directório `ayize-lang/conformance-neg/` (a criar, não criado nesta fase) com o
mesmo formato `.az` + `.out` da conformance, mais um ficheiro `.code` com o código esperado e a
fase (`static` ou `runtime`). O runner afirma: rejeitado na fase certa, com o código certo e sem
pânico (exit 1, nunca 101 nem 139).

| Programa | Fase esperada | Código | Hoje |
|---|---|---|---|
| `let t: int = "x"` | static | E0510 | ✅ |
| `fn f() -> int { return "s" }` | static | E0510 | ✅ |
| `xs = [1,2,3]; xs[10]` | runtime | E0502 | ✅ |
| `9223372036854775807 + 1` | runtime | E0521 | ✅ (interp e AOT) |
| `(-9223372036854775807 - 1) / -1` | runtime | E0521 | ✅ |
| `1 / 0` (inteiros, não literal) | runtime | E0501 | ✅ |
| Send num canal fechado | runtime | E0572 | ✅ |
| Duplo `close` | runtime | E0565 | ✅ |
| Todas as tarefas bloqueadas | runtime | E0576 | ✅ |
| Recursão infinita | runtime | E0522 | ✅ interp / ❌ AOT |
| `match` sobre enum sem um ramo | **static** (alvo) | novo código | ❌ só runtime (E0547) |
| Variante inexistente num `match` | **static** (alvo) | novo código | ❌ aceite |
| `let ys: list<int> = ["a"]` | **static** (alvo) | E0510 | ❌ aceite |
| `@anotacao_inexistente` | **static** (alvo) | novo código | ❌ aceite |
| Instrução de topo com `fn main` | **static** (alvo) | novo código | ❌ descartada |
| `[workspace]` no `Ayize.toml` | manifest (alvo) | erro de manifesto | ❌ ignorado |

As linhas ❌ são o alvo do roadmap: cada uma passa a ✅ junto com a correcção correspondente.

## 6. Fuzzing

Hoje: 13 testes Rust `fn fuzz_*` artesanais (LCG mais prefixos truncados, com `catch_unwind`).
Proposta: `cargo-fuzz` (libFuzzer) com corpus versionado e execução curta na CI (60 s por alvo,
nightly), e longa fora da CI.

| Alvo | Porquê |
|---|---|
| `ayize-lexer` + `ayize-parser` (fonte arbitrária) | Nenhuma entrada deve dar pânico; toda a falha é SyntaxError/LexError |
| `json`, `yaml`, `toml`, `csv` | Dados não confiáveis |
| `gguf`, `safetensors`, `onnx` | Pesos descarregados da internet: a superfície mais exposta do domínio |
| `bpe`, `spm`, `tokenizer` (`tokenizer.json`) | idem |
| `http` (pedido do servidor, resposta do cliente) | Rede |
| `sql_wire` (respostas do servidor) | Rede (ou retirar do default, ver [stdlib](AYIZE_STANDARD_LIBRARY_PLAN.md#31-candidatos-a-sair-do-binário-por-defeito)) |
| `regex` | ReDoS e pânicos |
| Diferencial interp ↔ AOT (programas gerados no subset) | Alarga o contrato do AEP-5 para além dos casos escritos à mão |

## 7. Segurança baseada em capacidades — **Hipótese, DEFER**

Ideia, no espírito do Deno: permissões declaradas por programa ou pacote (`fs`, `net`, `exec`,
`env`), negadas por defeito e concedidas por flag ou manifesto. É atraente para agentes de IA
que executam código `.az` gerado (`agent`, `rag`). Riscos: fragmenta a experiência e exige que
toda a stdlib passe por um ponto de controlo único. **Não há protótipo nem evidência.** Fica
classificada como *Hipótese*. Pré-requisito: o FFI ([LE-012](adr/LE-012-interoperabilidade-e-abi.md))
tem de nascer já dentro desse modelo, ou o modelo deixa de ser verificável.

O FFI já segue esta forma (negado por omissão, concedido por manifesto ou flag, uma biblioteca de cada vez:
[AEP-0037](../aep/AEP-0037.md#regra-de-segurança)), mas é a única capacidade que existe. `exec`, `fs`, `net` e `env`
continuam abertos, por isso não há *sandbox*.

## 8. Que evidência seria precisa para uma garantia formal

| Garantia pretendida | Evidência necessária |
|---|---|
| "Programas `.az` seguros não têm UB" | Especificação formal da semântica ([spec](AYIZE_LANGUAGE_SPECIFICATION.md)); `unsafe` do runtime todo justificado e verificado com Miri e sanitizers; fuzzing diferencial contínuo; nenhum SIGSEGV em N horas de fuzz |
| "Sem data races em `.az`" | Prova (ou argumento mecanizado) de que só valores `SendValue` atravessam tarefas no escalonador M:N; testes de stress com ThreadSanitizer no runtime |
| "Sem fugas de memória" | Colector de ciclos com testes de propriedade (grafo aleatório → RSS estável); `ayize_rt_live_count == 0` no fim de cada teste de conformance |
| "Tipagem sólida" | Só aplicável a um subconjunto totalmente anotado; teorema de *soundness* para esse fragmento. Fora do âmbito até a [LE-002](adr/LE-002-sistema-de-tipos.md) definir o fragmento |

Até lá, a documentação deve dizer **"verificado por testes"**, nunca **"garantido"**.
