# ADR-0003 — Núcleo tensorial: dtype, strides, armazenamento no device

- **Estado:** Proposto
- **Data:** 2026-12-20
- **Revisores:** Hugunin (dono), McKinney, Graydon
- **Portão:** G1 · **AEPs:** novo AEP *Standards Track* para a superfície `.az`; actualiza AEP-24

## Contexto

`crates/ayize-stdlib/src/linalg.rs`:

```rust
pub struct Tensor { pub shape: Vec<usize>, pub data: Vec<f64> }
```

- **f64 fixo:** 8 B/valor; 32 B/parâmetro com Adam (pesos+grad+m+v). 1 B parâmetros = 32 GB antes
  das activações.
- **Sem strides:** `transpose`/`permute`/`slice` copiam.
- **Só host:** os kernels GPU são f32; cada fronteira converte f64↔f32 (`dev_to_f64`/`host_to_f32`
  em `autograd.rs`). O `GpuTensor` residente vive *ao lado* do `Tensor`, não dentro dele.
- Campos públicos (`pub data`) espalhados pela stdlib impedem mudar a representação sem tocar em
  tudo.

## Decisão

Um único tipo de tensor com **dtype, layout e localização explícitos**:

```rust
pub struct Tensor {
    storage: Arc<Storage>,   // partilhado; cópia-na-escrita
    dtype: DType,            // F64 | F32 | BF16 | F16 | I8 | Q4 (blocos) | I64 | Bool
    shape: SmallVec<[usize; 4]>,
    strides: SmallVec<[isize; 4]>,
    offset: usize,
}
enum Storage { Host(AlignedBuf), Device(DeviceBuffer /* ADR-0006 */) }
```

1. **Campos privados**; acesso por `as_slice::<T>()`, `to_dtype`, `to_device`, `contiguous()`.
2. **Views sem cópia** para `transpose`, `permute`, `slice`, `reshape` (quando contíguo), `expand`
   (broadcast com stride 0).
3. **dtype por omissão em `.az`: f32.** f64 fica disponível (`sci`, `gradcheck`) — o `gradcheck`
   continua a correr em f64 para precisão do teste.
4. **Promoção explícita e documentada** (tabela tipo NumPy, sem promoção silenciosa para baixo):
   misturar `bf16` com `f32` dá `f32`; descer de precisão exige `to_dtype`.
5. **`Send + Sync`** (`Arc`, não `Rc`), pré-requisito do ADR-0004 e do paralelismo.
6. **Migração por fases:** (a) introduzir o tipo novo com `from_f64_vec` / `to_f64_vec`;
   (b) migrar `linalg` → `nn` → `autograd` → `gpt`/`model`; (c) remover o acesso a `pub data`.

Superfície `.az`: `t.dtype`, `t.to(dtype)`, `t.device`, `t.to_device(d)`, `linalg.zeros(shape, dtype:)`
— especificada num AEP próprio antes de entrar.

## Alternativas rejeitadas

- **Genéricos `Tensor<T>`**: multiplica o código por cada dtype e não modela dtypes quantizados
  em bloco (Q4 tem escala por bloco). Rejeitada a favor de dtype em runtime + kernels especializados.
- **Usar `ndarray`/`candle` como núcleo:** contra o invariante 7 e perde o controlo do determinismo;
  aceitável como referência de desenho.

## Consequências

- Desbloqueia ADR-0004, 0005, 0006. É o maior refactor do roteiro (toca `linalg`, `nn`, `autograd`,
  `gpt`, `model`, `quant`, `gguf`, `safetensors`, a ponte `modules.rs` e o `ayize-rt-std`).
- Mudança de dtype por omissão (f64→f32) altera o último dígito de saídas numéricas: os `.out` da
  conformance que imprimem floats têm de ser revistos **um a um**, com justificação.

## Critério de aceitação

- Testes `gradcheck_*` verdes (`cargo test -p ayize-stdlib -- gradcheck`, nº de testes > 0).
- Conformance sem regressões não justificadas.
- `transpose` de 4096×4096 é O(1) (sem alocação), verificado por teste.
- Pico de memória de um passo de treino do `gpt` de exemplo em f32 ≤ 55 % do actual (ADR-0010 mede).
