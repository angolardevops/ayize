# LE-007 — Backend do compilador: LLVM, primeiro distribuível, depois mais largo

- **Estado:** Aceite (direcção), condicionado à Estratégia de validação (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** Hugunin (dono), Graydon, Pike
- **Relacionados:** [ADR-0002](../../adr/0002-modelo-de-execucao.md) (este ADR complementa-o), [AEP-5](../../aep/AEP-0005.md), [AEP-19](../../aep/AEP-0019.md), [AEP-22](../../aep/AEP-0022.md), [AEP-25](../../aep/AEP-0025.md), [LE-002](LE-002-sistema-de-tipos.md), [arquitectura do compilador](../AYIZE_COMPILER_ARCHITECTURE.md)

## Contexto

O pipeline nativo é AST → MIR tipada (`mir.rs`) → LLVM 18 via inkwell 0.5 → objecto → `cc`
(`llvm.rs:137, 2816`; `native_link.rs:35`). O ADR-0002 já decidiu: o interpretador é normativo e
o AOT serve a distribuição.

## Problema

O AOT funciona e tem paridade com o Rust em código escalar (0,99–1,30×, [resultados](../AYIZE_BENCHMARK_RESULTS.md)),
mas **não chega aos utilizadores** ([compilador](../evidence/audit-compiler.md)):

- o binário distribuído (0.51.0) não tem a feature `jit`;
- uma build com `jit` depende de `libzstd` e `libunwind` do Homebrew (53 MB);
- as staticlibs do runtime são procuradas no `target/` do checkout (`native_link.rs:255-267`);
- o link exige `cc` no PATH;
- não há DWARF, `--target` nem reprodutibilidade (dois builds dão hashes diferentes);
- o lowering refaz a inferência em vez de usar o typeck;
- o JIT esteve partido em release até `bf392ab`, e o CI não o apanhou: `jit-equiv` corre com
  `continue-on-error` e não há job em macOS.

## Alternativas

| Opção | Velocidade de compilação | Qualidade do código | Manutenção | Portabilidade | Avaliação |
|---|---|---|---|---|---|
| **LLVM (actual)** | Média (0,05–0,07 s num ficheiro pequeno) | Alta (paridade com Rust) | Média; versão fixa 18 | Ampla | **Manter** |
| Cranelift | Alta | Média | Pura Rust, sem C++ | Boa (sem todos os alvos) | DEFER (critério abaixo) |
| GCC (libgccjit) | Baixa | Alta | Fraca integração com Rust | Ampla | REJECT |
| Backend próprio | — | Baixa no início | Custo alto e permanente | Má | REJECT |
| WASM directo | — | — | Novo backend | — | DEFER: o interpretador para wasm32-wasip1 é o caminho barato ([LE-014](LE-014-portabilidade.md)) |

## Evidências

Ver o Problema; medições em [audit-compiler.md](../evidence/audit-compiler.md) §3.

## Trade-offs

Distribuir o LLVM aumenta o binário (de 11 para cerca de 53 MB). A alternativa é um segundo
binário opcional (`ayize-native`) instalado à parte. Exigir `cc` em build é aceitável se for
explícito e diagnosticado; embeber `lld` evita-o à custa de tamanho.

## Decisão

1. **Manter o LLVM** como backend do AOT e do JIT.
2. **Distribuibilidade antes de cobertura (P1):**
   - instalar as staticlibs do runtime em `~/.ayize/lib` e procurá-las aí primeiro;
   - LLVM e `zstd` ligados estaticamente, sem dylibs do Homebrew; ou um binário `ayize-native`
     separado;
   - `ayize doctor` verifica LLVM, `cc` e as staticlibs, e diz o que falta;
   - CI: job em macOS e `jit-equiv` + `aot_native` **bloqueantes**; os testes que saltam sem a
     feature passam a falhar em vez de saltar em silêncio.
3. **Builds reprodutíveis:** nome de objecto determinístico; sem UUID aleatório; teste de dois
   builds idênticos.
4. **DWARF** com linhas do `.az` (via `DIBuilder`) no perfil de debug.
5. **Typeck → MIR:** o lowering consome a side-table de tipos de [LE-002](LE-002-sistema-de-tipos.md).
6. **Sem HIR e sem passes próprios** de optimização na MIR, até haver evidência de que o LLVM não
   chega.
7. **Perfis:** `dev` (interpretador) e `release` (AOT `O2`) agora; `--opt=size` e `--target`
   ([LE-014](LE-014-portabilidade.md)) depois.
8. **Cranelift: DEFER.** Reabrir se o JIT LLVM custar mais de 100 ms fixos por execução em
   programas típicos (hoje ≈ 18–25 ms em `fib`, `loop` e `floats`).
9. **Mensagens de subset:** dizer o construto e a linha rejeitados, sem afirmações falsas (D5).

## Justificação

O LLVM já dá paridade com o Rust. O défice está na distribuição e na fidelidade, não na
qualidade do código. Cobrir mais linguagem sem distribuir seria trabalho que ninguém usa.

## Consequências

- O invariante 7 fica cumprido para o AOT, com `cc` como única exigência de build documentada,
  ou nenhuma, se se embeber `lld`.
- O AEP-19 deixa de ser Draft quando os critérios abaixo passarem.

## Riscos

- O tamanho do binário com LLVM. Mitigação: o binário `ayize-native` separado.
- A versão fixa do LLVM (18). Mitigação: actualizar uma vez por ano, com `jit-equiv` como gate.

## Estratégia de validação

- Numa máquina limpa sem Homebrew nem checkout: `ayize build --native fib.az` funciona ou o
  `ayize doctor` diz exactamente o que falta.
- `shasum` de dois builds seguidos idênticos.
- `dwarfdump` mostra linhas `.az`; `lldb` pára num breakpoint `fib.az:3`.
- CI: `aot_native` e `jit_equivalence` bloqueantes em Linux e macOS.
- A suite de benchmarks mantém `AOT/Rust` ≤ 1,3× em `fib`, `loop` e `floats`.

## Condições para revisão

- O critério do Cranelift (ponto 8).
- O LLVM deixar de suportar o alvo de uma plataforma Tier 1.
