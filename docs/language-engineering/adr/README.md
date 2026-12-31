# ADRs de engenharia de linguagem (LE-001 – LE-024)

Este conjunto regista as decisões **estruturais da linguagem**: tipos, memória, concorrência,
runtime, compilador, toolchain e especificação. Resultam da
[auditoria de 2026-12-21](../AYIZE_CURRENT_STATE_AUDIT.md) e da
[GAP analysis face a Rust e Go](../AYIZE_RUST_GO_GAP_ANALYSIS.md).

LE-022 a LE-024 vêm do [plano de paridade de escala](../AYIZE_SCALE_PARITY_PLAN.md) e estão em `Proposto`.

## Estado a 2026-12-31

**Estado** é a decisão do comité, pelo mesmo processo dos [ADRs do projecto](../../adr/README.md): `Proposto` → `Aceite`
→ (`Substituído` | `Rejeitado`). Mudanças de superfície exigem AEPs *Standards Track*. O que fazer a seguir está no
[PLANO](../../PLANO.md).

| Situação | ADRs |
|---|---|
| **Aceite** | LE-001, 004, 005, 008, 009, 010, 013, 014, 015, 018, 021; com ajuste ou nota: LE-011, 019, 020 |
| **Aceite (direcção), condicionado** | LE-003, 006, 007, 016 |
| **Substituído** | LE-002, pelo [AEP-0043](../../aep/AEP-0043.md) (tipagem estática) |
| **Proposto, mas já com código na `main`** — falta decidir | LE-012 (AEP-0037), LE-022 (AEP-0033), LE-023 (AEP-0035), LE-024 (AEP-0036), LE-017 (AEP-0034, 0067 e 0068; falta o LSP) |

**Por fazer nos aceites:** o DNS do LE-010 (AEP-0064), a paragem limpa e o TLS do reactor do LE-019 (AEP-0040), e o
colector de ciclos no runtime nativo do LE-003 (AEP-0032 F5).

## Relação com `docs/adr/` (0001–0011)

Os ADRs 0001–0011 tratam do rumo **ML/numérico**: âmbito, núcleo tensorial, autograd, HAL, NPU,
escala e energia. Os LE tratam da **linguagem**. Onde se tocam:

| LE | ADR do projecto | Relação |
|---|---|---|
| LE-001 | [0001](../../adr/0001-ambito-e-declaracao.md) | **complementa:** acrescenta o filtro de admissão de capacidades |
| LE-007 | [0002](../../adr/0002-modelo-de-execucao.md) | **complementa:** mantém "interpreta para iterar, compila para distribuir" e fixa como tornar o AOT distribuível |
| LE-016 | [0010](../../adr/0010-energia-medida.md) | **complementa:** estende a regra "número só com JSON" à suite de linguagem |
| LE-002, LE-017 | [0011](../../adr/0011-reducao-da-superficie.md) | **coordenados:** a redução de superfície e os erros novos seguem a política de LE-015 |
| LE-003 | [0004](../../adr/0004-autograd-v2.md) | as arenas ficam internas ao autograd, como o 0004 propõe |

Nenhum LE contradiz um ADR existente. Se um conflito surgir, prevalece o ADR com âmbito mais
específico até o Steering Committee decidir.

## Índice

| ADR | Título | Decisão (1 linha) | Prio | Depende de |
|---|---|---|---|---|
| [LE-001](LE-001-filosofia-e-proposito.md) | Filosofia e propósito **(Aceite)** | Rust/Go são referência, não alvo; filtro de admissão de 3 perguntas; sistemas/embedded fora | P0 | — |
| [LE-002](LE-002-sistema-de-tipos.md) | Sistema de tipos **(Substituído pelo AEP-0043)** | Gradual **real**: propagação local, exaustividade, anotação desconhecida = erro; genéricos DEFER | P1 | LE-015 |
| [LE-003](LE-003-modelo-de-memoria.md) | Modelo de memória **(Aceite, condicionado)** | RC + colector de ciclos síncrono + RAII de handles; **condicionado ao protótipo P-MEM-1** | P0 | — |
| [LE-004](LE-004-ownership-e-referencias.md) | Ownership e referências **(Aceite)** | REJECT do borrow checker; isolamento por cópia; move-on-send; "a ligação é imutável, o valor não" | P0 (doc) / P2 | LE-003 |
| [LE-005](LE-005-modelo-de-concorrencia.md) | Modelo de concorrência **(Aceite)** | Um só `spawn` M:N, estruturado (`scope`), timers, modo determinista; REJECT async e mutex | P1 | LE-006 |
| [LE-006](LE-006-runtime-e-scheduler.md) | Runtime e scheduler **(Aceite, condicionado)** | Acordar dirigido já; M:N stackful com reactor; pânico → erro; guarda de recursão no AOT; um só perfil | P0 / P1 | — |
| [LE-007](LE-007-backend-do-compilador.md) | Backend do compilador **(Aceite, condicionado)** | Manter LLVM; distribuível antes de mais largo; reprodutível; DWARF; Cranelift DEFER | P1 | LE-002 |
| [LE-008](LE-008-tratamento-de-erros.md) | Tratamento de erros **(Aceite)** | `Result` + `?`; catálogo único gerado; paridade de erros AOT | P1 | LE-006 |
| [LE-009](LE-009-interfaces-e-traits.md) | Interfaces e traits **(Aceite)** | Só contratos estruturais; `impl` opcional verificado; REJECT traits | — (manter) | LE-002 |
| [LE-010](LE-010-biblioteca-padrao.md) | Biblioteca padrão **(Aceite)** | Criptografia via RustCrypto; `getrandom`; timers/DNS/trace; fronteiras escritas | P1 | LE-003, LE-005 |
| [LE-011](LE-011-gestor-de-pacotes.md) | Gestor de pacotes **(Aceite com ajuste)** | Git descentralizado + MVS + hash de conteúdo; workspaces reais ou erro | P0 (workspaces) / P2 | — |
| [LE-012](LE-012-interoperabilidade-e-abi.md) | Interoperabilidade e ABI | FFI restrito sobre a C ABI como capacidade explícita; DEFER | P2 | LE-006, LE-013 |
| [LE-013](LE-013-seguranca.md) | Segurança **(Aceite)** | Garantias por camada; testes negativos; cargo-fuzz; `forbid(unsafe_code)` no front-end | P1 | — |
| [LE-014](LE-014-portabilidade.md) | Portabilidade **(Aceite)** | Tier 1 linux-x64 + linux-arm64 (musl) + macos-arm64; um alvo só se anuncia se a CI o executar | P1 | LE-007, LE-010 |
| [LE-015](LE-015-compatibilidade-retroactiva.md) | Compatibilidade retroactiva **(Aceite)** | Política v0.x escrita; `edition` efectiva; promessa estilo Go 1 na 1.0 | P1 | LE-018 |
| [LE-016](LE-016-engenharia-de-desempenho.md) | Engenharia de desempenho **(Aceite, condicionado, com ajuste)** | Perfilar; slots resolvidos; protótipo bytecode vs closures; alvo = paridade com CPython | P2 | — |
| [LE-017](LE-017-developer-experience.md) | Developer Experience | LSP (hover, goto-def, rename); `test` sem `main`; `doctor`/`remove`/`clean`; sem duplicados | P1 / P2 | LE-007 |
| [LE-018](LE-018-especificacao-da-linguagem.md) | Especificação da linguagem **(Aceite)** | SPEC v0.3 a partir do parser; EBNF testada; conformance normativa | P1 | — |
| [LE-019](LE-019-runtime-de-rede.md) | Runtime de rede **(Aceite com nota)** | Ligações como máquinas de estado em Rust, event loop por núcleo, keep-alive, handler `.az` por pedido num interpretador por worker | P1 | LE-021, LE-006 (RAII) |
| [LE-020](LE-020-provas-publicas-de-desempenho.md) | Provas públicas de desempenho **(Aceite com ajuste)** | `ayize bench compare` + hardware dedicado + painel + `claims.toml` verificado pela CI | P1 | LE-016 |
| [LE-021](LE-021-tipo-bytes.md) | Tipo `bytes` **(Aceite)** | `Rc<[u8]>` com fatias sem cópia; substitui `list<int>` (≈ 54 B/byte medido) | P1 | LE-015 |
| [LE-022](LE-022-observabilidade.md) | Observabilidade | Perfil por amostragem (folded/pprof), traço do escalonador (Perfetto), `runtime.stats()`; formatos abertos, sem UI própria | P2 | LE-006 |
| [LE-023](LE-023-io-de-dados-em-escala.md) | I/O de dados em escala | Leitura/escrita em lotes e S3 por HTTP na stdlib; Kafka e gRPC em pacotes | P2 | LE-021, LE-012 |
| [LE-024](LE-024-processamento-distribuido-de-dados.md) | Processamento distribuído de dados | Shuffle por hash fixo sobre `Transport` (SPMD); REJECT do motor estilo Spark | P3 | LE-023, ADR-0009 |

## Ordem sugerida de decisão

1. **LE-001** (critério)
2. **LE-006** acordar dirigido + **LE-003** protótipo P-MEM-1 (defeitos P0)
3. **LE-018** e **LE-015** (spec e política)
4. **LE-002** (tipos)
5. **LE-005** / **LE-006** M:N
6. **LE-007**
7. **LE-020** (provas) antes de qualquer afirmação comparativa; depois **LE-021** e **LE-019** ([plano de memória, I/O e rede](../AYIZE_MEMORY_IO_NETWORK_PLAN.md))
8. restantes
