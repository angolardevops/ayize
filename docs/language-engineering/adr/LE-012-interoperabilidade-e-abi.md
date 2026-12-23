# LE-012 — Interoperabilidade e ABI: FFI restrito sobre a C ABI, mais tarde

- **Estado:** Proposto
- **Data:** 2026-12-21
- **Revisores:** Graydon (dono), Hugunin, McKinney
- **Relacionados:** [AEP-22](../../aep/AEP-0022.md), [LE-004](LE-004-ownership-e-referencias.md), [LE-013](LE-013-seguranca.md)

## Contexto

- Não há FFI para o utilizador: a keyword `extern` foi removida e a doc aponta "v0.5+".
- O `ayize-rt` exporta 133 funções `extern "C"` como ABI **interna**, versionada por
  `ABI_STAMP` (`ayize-rt/src/lib.rs:93`), sem cabeçalho `.h` nem garantia de estabilidade.
- A interop real de hoje é por **formatos**: safetensors, GGUF, ONNX, Arrow/Parquet, DLPack
  ([compilador](../evidence/audit-compiler.md), [toolchain](../evidence/audit-toolchain.md)).

## Problema

Sem FFI, bibliotecas C (BLAS, drivers) só entram reescrevendo-as na stdlib. Um FFI mal desenhado,
por outro lado, abre a porta a UB e a memória partilhada, contra o isolamento de [LE-004](LE-004-ownership-e-referencias.md).

## Alternativas

| Opção | Avaliação |
|---|---|
| A. FFI completo estilo Rust (`extern`, ponteiros, `unsafe`) | Traz UB para o `.az`; contra Graydon |
| B. Interop com a ABI do Rust ou do Go | Essas ABIs não são estáveis; REJECT |
| **C. Módulo `ffi` sobre a C ABI com tipos restritos, como capacidade explícita** | **Escolhida, DEFER** |

## Evidências

Ver o Contexto.

## Trade-offs

Tipos restritos não cobrem APIs C com callbacks ou structs complexas; aceita-se na primeira
versão.

## Decisão

1. **DEFER** até [LE-006](LE-006-runtime-e-scheduler.md) (fronteira de pânico) e [LE-013](LE-013-seguranca.md)
   (modelo de segurança) estarem implementados.
2. Depois, **ADAPT**:
   - `ffi.open(lib)` e `lib.fn(nome, [tipos], tipo_ret)`;
   - tipos: `int`, `float`, `bytes`, e ponteiros só como **handles opacos**;
   - erros como valores;
   - capacidade explícita, por biblioteca: `[ffi] allow = ["z"]` no `Ayize.toml` do projecto, ou
     `ayize run --allow-ffi=z`. *(Revisto a 2026-12-23: previa um `--allow-ffi` geral, que não deixava
     notar uma dependência a usar mais uma biblioteca. A regra está no
     [LE-013](LE-013-seguranca.md), ponto 8.)*
3. **Nunca a ABI do Rust ou do Go.** Só a C ABI.
4. **API de embedding** (C chamar Ayize) mais tarde, com `.h` publicado e `ABI_STAMP` em semver.
5. A interop por formatos continua a ser o caminho preferido para dados.

## Justificação

Cobre o caso real (chamar uma biblioteca C), sem trazer ponteiros para a linguagem.

## Consequências

- O FFI é a única via de partilha de memória; fica fora do modo determinista por omissão.

## Riscos

- Bibliotecas C que guardam ponteiros para buffers Ayize. Mitigação: só `bytes` copiados ou
  handles opacos; nunca ponteiros para valores geridos.

## Estratégia de validação

- Chamar `strlen` e `cblas_ddot` (se disponível) via `ffi` com resultado correcto.
- Um teste negativo: sem `--allow-ffi`, erro com código.
- Fuzz da fronteira de conversão de tipos.

## Condições para revisão

- Pedido recorrente de callbacks C → Ayize.
