# Arquitectura do compilador da Ayize

> **Estado:** proposta (Fase 0). **Data:** 2026-12-21. **Commit:** `bf392ab`.
> **Evidência:** [audit-compiler.md](evidence/audit-compiler.md), [audit-frontend.md](evidence/audit-frontend.md).
> **Decisões formais:** [LE-007](adr/LE-007-backend-do-compilador.md), [LE-016](adr/LE-016-engenharia-de-desempenho.md).
> Complementa o [ADR-0002](../adr/0002-modelo-de-execucao.md) ("interpreta para iterar, compila
> para distribuir"), que se mantém.

## 1. Pipeline real (verificado)

```
                     ┌──────────── ayize check / run / LSP ────────────┐
 fonte .az ─► lexer (logos) ─► parser (Pratt + RD) ─► AST ─► sema ─► typeck (gradual) ─► diagnósticos
                                                     │                                   │
                                                     │                            (descartado no build)
                                                     ▼
                                          interpretador de bytecode  (tier normativo)

 build --native / run --jit:
 fonte .az ─► parse_program (outra vez) ─► lower_to_mir (inferência própria) ─► verify ─► LLVM IR
           ─► default<O2> ─► objecto (CPU do host) ─► cc + libayize_rt*.a ─► executável
```

| Etapa | Onde | Estado |
|---|---|---|
| Lexer | `ayize-lexer/src/token.rs` | IMPLEMENTED |
| Parser → AST | `ayize-parser/src/{expr,stmt,ast}.rs` | IMPLEMENTED; dois pontos de entrada (`parse_script` no `analyse`, `parse_program` no compilador) |
| Sema | `ayize-sema`, `ayize-driver/src/lib.rs:54-115` | IMPLEMENTED |
| Typeck | `ayize-typeck` | PARTIAL (`Dyn` nos identificadores); o resultado **não** chega ao compilador |
| HIR | — | MISSING (não é necessária hoje, ver §3) |
| MIR | `ayize-compiler/src/mir.rs` (CFG + SSA tipada; `Ty::Dynamic` para valores boxed) | IMPLEMENTED |
| `ir.rs` | demo aritmética | apresentada por engano como IR em `docs/ARCHITECTURE.md` (D3) |
| Optimização | LLVM `default<O2>` fixo (`llvm.rs:2724, 2852`) | sem passes próprios, sem flags |
| Codegen | inkwell 0.5 / LLVM 18 (`llvm.rs`, 4570 linhas) | IMPLEMENTED (subset) |
| Ligação | `cc` do sistema + staticlibs procuradas no `target/` (`native_link.rs:35, 255-267`) | frágil, não distribuível |
| Verificações em runtime | overflow (`llvm.sadd.with.overflow`…), div0, bounds | IMPLEMENTED; mensagens sem operandos |
| Debug info | — | MISSING |
| Reprodutibilidade | dois builds dão hashes diferentes | NÃO |

Subset nativo (testado): escalares, controlo de fluxo, structs, enums simples, strings
(concatenação), mapas, closures com captura imutável, `Result`/`?`, stdlib via ponte. Fora do
subset: canais, `spawn`, `queue`, tensores, `len(string)`, alguns enums com payload anotado.

Desempenho medido: AOT a 0,99–1,30× do Rust em `fib`, `loop` e `floats`; compilação de um
ficheiro em 0,05–0,07 s.

## 2. Problemas arquitecturais, por impacto

| # | Problema | Consequência | Proposta |
|---|---|---|---|
| C1 | O AOT **não chega aos utilizadores**: o binário distribuído não tem `jit`; a build com jit depende de `libzstd`/`libunwind` do Homebrew; as staticlibs do runtime vêm do `target/` do checkout; é preciso `cc` | Todo o investimento no AEP-19/22/25 fica invisível; contradiz o invariante 7 se distribuído assim | §4.1 |
| C2 | Duas inferências (typeck e `lower.rs`) e dois parsers de entrada | Divergência silenciosa entre o que `check` aceita e o que o AOT compila; trabalho duplicado | Side-table de tipos ([tipos](AYIZE_TYPE_SYSTEM_DESIGN.md), T2) |
| C3 | Mensagem de "fora do subset" genérica, sem construto nem linha, e com afirmações falsas | O utilizador não sabe o que mudar; doc desonesta (D5) | Diagnóstico com span por construto não suportado |
| C4 | Sem guarda de pilha no AOT | SIGSEGV / pendurado (B3) | Contador de profundidade e E0522, como no interpretador |
| C5 | Sem DWARF, sem `--target`, sem reprodutibilidade | Não há depuração nem distribuição multiplataforma; builds não verificáveis | §4.3 |
| C6 | Suites JIT/AOT saltam em silêncio sem a feature; `jit-equiv` não bloqueia na CI; sem CI em macOS | O segfault do JIT em release + thin-LTO só foi apanhado à mão (`bf392ab`) | §5 |

## 3. Camadas: o que acrescentar e o que não

O pipeline conceptual do pedido (… → HIR → Type Checking → MIR → Optimisation → …) é a
referência, não um alvo.

| Camada | Decisão | Justificação |
|---|---|---|
| HIR | **DEFER** | Hoje o desugaring é pequeno; o ADR-0011 (S4/S5) reduz o AST. Uma side-table de tipos sobre o AST resolve C2 sem uma terceira representação. Rever se o desugaring divergir entre o interpretador e o lowering |
| MIR | **IMPROVE** | Já é a IR certa; passa a receber tipos do typeck |
| Passes na MIR | **DEFER** (excepto o necessário à semântica) | O LLVM já faz fold, DCE e inlining. Passes próprios só para o que o LLVM não vê: eliminação de `retain`/`release` redundantes (RC), escape analysis (memória §4.6), eliminação de bounds checks com informação de tipos |
| Interpretador sobre MIR | Hipótese a avaliar | O `eval_mir.rs` já existe para a suite de equivalência; um avaliador de MIR poderia substituir o *tree-walking* como tier de iteração mais rápido (ver [LE-016](adr/LE-016-engenharia-de-desempenho.md)) |

## 4. Propostas

### 4.1 Tornar o AOT distribuível (P1)

1. Compilar o `ayize` distribuído com `jit`, ligando o LLVM, o zstd e o libunwind **estaticamente**,
   ou retirar as dependências que os puxam. Critério: `otool -L` / `ldd` só com bibliotecas do
   sistema.
2. Instalar `libayize_rt.a` e `libayize_rt_std.a` em `~/.ayize/lib/<versão>/`, validadas pelo
   `ABI_STAMP` que já existe; deixar de as procurar no `target/`.
3. Linker: manter o `cc` do sistema em tempo de build, documentado, com `ayize doctor` a
   verificar a toolchain C, o LLVM e as staticlibs. Avaliar embeber o `lld` (biblioteca) para
   remover a dependência de `cc`: elimina um requisito externo, à custa de ≈ dezenas de MB a
   mais no binário (não medido).
4. Tamanho do binário: o `ayize` com jit passa de 11 MB para 53 MB (medido). Decisão a tomar
   com dados: um binário único com jit, ou `ayize` + `ayize-native` (componente opcional
   instalado por `ayize install --native`).

### 4.2 Escolha de backend

| Backend | Velocidade de compilação | Qualidade do código | Manutenção | Portabilidade | Veredicto |
|---|---|---|---|---|---|
| **LLVM** (actual) | Média (0,05–0,07 s por ficheiro pequeno, medido) | Alta (paridade com Rust, medido) | Média: inkwell acompanha as versões do LLVM; LLVM grande | Muitos alvos | **Manter** para release |
| Cranelift | Rápida (projectada para JIT) | Inferior ao LLVM `-O2` (o rustc_codegen_cranelift posiciona-se para debug) | Boa: Rust puro, sem dependência C++ | x86_64, aarch64, s390x, riscv64 | **DEFER**: candidato a tier dev/JIT se o JIT LLVM (≈ 18–25 ms de arranque medido e 78 MiB de RSS) se tornar o gargalo da iteração |
| GCC (libgccjit) | Lenta | Alta | Fraca (bindings, licença GPL a ponderar) | Muitos alvos | **REJECT** |
| Backend próprio | — | Baixa por muito tempo | Muito alta | — | **REJECT** |
| WebAssembly (emitido) | — | — | — | — | **DEFER**: o `build --target wasm` leva o interpretador em `wasm32-wasip1`, sem um backend novo (AEP-0034, [LE-014](adr/LE-014-portabilidade.md)) |

### 4.3 Perfis de compilação

Do conjunto proposto (Development, Debug, Release, Performance, Size), **só dois têm hoje
diferença real**:

| Perfil | Comando | Conteúdo |
|---|---|---|
| dev | `ayize run` | interpretador, diagnósticos completos |
| release | `ayize build --native` | `O2`, verificações de runtime activas |

Acrescentar só com procura e benchmark:

- `--debug`: DWARF, depende de C5;
- `--opt=size`: `Oz` e `-dead_strip`, que já está no link do macOS.

Um perfil "performance" que desligue as verificações de overflow e bounds é **REJECT**: o
invariante 1 não tem modo de desligar.

### 4.4 Outros itens do pedido

| Item | Estado | Proposta | Prio |
|---|---|---|---|
| Incremental / paralela / cache | MISSING | DEFER: os programas ainda são pequenos (0,05 s); começar por um cache de objecto por hash da fonte + `ABI_STAMP` quando os projectos multi-ficheiro compilarem nativamente | P3 |
| Grafo de dependências | o resolver de pacotes tem um; o compilador compila um ficheiro | junto do cache | P3 |
| Escape analysis | parcial (structs escalares em `alloca`) | P2, ver memória §4.6 | P2 |
| Constant folding / DCE / inlining | via LLVM | manter | — |
| Bounds check elimination | não | P3, com tipos de T1 | P3 |
| SIMD / auto-vectorização | via LLVM; o objecto usa as features do CPU do host | trocar o CPU do host por um baseline por alvo (C5), com `--cpu=native` opcional | P2 |
| LTO / PGO | LTO só no build do próprio `ayize` | DEFER | P3 |
| Source maps / DWARF | MISSING | P2 | P2 |
| Cross-compilation | MISSING | P3, só para alvos com CI | P3 |
| Builds reprodutíveis | NÃO | P1: nome de objecto determinístico, `-Wl,-no_uuid` ou equivalente; teste de dois builds com o mesmo hash | P1 |

## 5. Qualidade do compilador (harness)

- `jit-equiv` e `aot_native` passam a jobs **bloqueantes**, incluindo um runner macOS (onde o
  bug do thin-LTO apareceu).
- Os testes que saltam sem a feature passam a falhar na CI se a feature não estiver activa
  (sem falso-verde).
- Testes diferenciais: cada caso da conformance que caiba no subset é corrido nos três tiers e
  comparado byte a byte. O mecanismo existe (AEP-5); falta alargar a cobertura.
- Fuzz diferencial: programas gerados dentro do subset (a gramática da MIR é pequena) → interp
  vs AOT.
- Os 121 testes `#[test]` de `llvm.rs` sob a feature `llvm` **não foram corridos nesta
  auditoria**. São a primeira verificação da Fase 1.
