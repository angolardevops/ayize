# Contrato de reprodutibilidade & validação numérica

O Ayize trata a **reprodutibilidade** como uma propriedade verificável, não uma
aspiração. Este documento enuncia (1) o **contrato de determinismo** e os seus
limites honestos, e (2) a **suite de validação numérica** — as identidades que o
núcleo científico cumpre, com as tolerâncias a que nos comprometemos.

## 1. Contrato de determinismo

**Garantia.** Para o mesmo programa, a mesma versão do Ayize, a mesma plataforma e as
mesmas *seeds* explícitas, a saída é **bit-idêntica** entre execuções.

Isto decorre da semântica: o interpretador é uma função (ver [`SPEC.md`](SPEC.md) §4),
e toda a aleatoriedade é função pura de um *seed* explícito:

- **Inicialização de pesos** — `linalg.randn(rows, cols, seed)` e os modelos
  derivam de um *seed* dado; não há entropia implícita.
- **Amostragem** — `gpt.generate(..., seed)` e `random.Rng(seed)` são determinísticos.
- **Iteração** — a ordem de iteração de `map`/`set` é determinística.
- **Treino** — na *build* por omissão (CPU, `f64`), a curva de *loss* reproduz-se byte-a-byte
  e o nanoGPT gera a mesma sequência (verificado em CI). A *build* `gpu-resident` usa kernels
  `f32` e é reprodutível **por classe de device**, não byte-a-byte com a referência `f64` — ver
  os limites abaixo.

**Limites honestos (o que pode quebrar a bit-exactness):**

| Fonte | Efeito | Mitigação |
|---|---|---|
| **Plataforma / `libm`** | `exp`/`sin`/… podem diferir no último ULP entre SOs/CPUs | bit-exactness é garantida *por plataforma*; entre plataformas, igualdade até tolerância (§2) |
| **Redução paralela** | `matmul_parallel` soma por blocos → ordem de soma diferente do sequencial | o caminho **sequencial** é a referência canónica; o paralelo iguala até tolerância |
| **FMA / `-ffast-math`** | contração de mul-add altera o último bit | a *build* de referência não usa fast-math |
| **interop f32** | o `Tensor` de ML e o núcleo `sci` são `f64`; mas GGUF/ONNX leem `f32` do disco e os kernels GPU são `f32` | a leitura amplia para `f64` (sem perda); a precisão extra do `f32` de origem não é recuperável |
| **build `gpu-resident`** | os kernels GPU são `f32` e a rota é **size-gated** (`GPU_MATMUL_THRESHOLD`): o MESMO programa/seed/plataforma muda para `f32` acima do limiar → difere da referência CPU `f64` (e, em princípio, abaixo vs acima do limiar dentro de um modelo) | a garantia byte-a-byte **exclui** esta *build*; é reprodutível por **classe de device**. Para runs *citáveis*, usa a *build* por omissão (CPU/`sci`, `f64`) |
| **precisão mista f16/bf16** (`a.matmul_f16`/`matmul_bf16`, AEP-0024) | arredonda as entradas a f16/bf16; **acumula em `f64` no CPU mas em `f32` no kernel CUDA**, e o arredondamento f16 difere do bf16 → o resultado varia por **dtype E por classe de device** (CPU-fallback ≠ CUDA ≠ referência `f64`) | reprodutível por **(classe de device, dtype)**, não byte-a-byte; é *opt-in* explícito (o utilizador chama `matmul_f16`/`bf16`). Para runs *citáveis*, usa `matmul` (`f64`) |

> **Regra prática.** Para resultados *citáveis*, fixa a *seed*, regista a versão
> (`ayize --version`) e a plataforma, e usa o caminho sequencial / `sci` (f64) onde a
> precisão importa. Diferenças entre plataformas devem ficar dentro das tolerâncias §2.

## 2. Suite de validação numérica (núcleo `sci`, f64)

O módulo [`sci`](MODULES.md#sci) é validado contra **identidades analíticas** com
tolerâncias documentadas (erro relativo, norma de Frobenius `‖·‖_F`). Estas são
*testes de propriedade* na implementação de referência — falham o *build* se violadas.

| Identidade | O que valida | Tolerância (f64) |
|---|---|---|
| `‖A·A⁻¹ − I‖_F` | inversa / solve | `≤ 1e-9 · κ(A)` |
| `‖A·x − b‖ / ‖b‖` | `sci.solve(A, b)` | `≤ 1e-9` (A bem-condicionada) |
| `‖Qᵀ·Q − I‖_F` | ortogonalidade de Q (QR) | `≤ 1e-12` |
| `‖Q·R − A‖_F` | reconstrução QR | `≤ 1e-10 · ‖A‖_F` |
| `‖L·Lᵀ − A‖_F` | Cholesky (A SPD) | `≤ 1e-10 · ‖A‖_F` |
| `‖U·Σ·Vᵀ − A‖_F` | reconstrução SVD | `≤ 1e-9 · ‖A‖_F` |
| `‖A·vᵢ − λᵢ·vᵢ‖` | par próprio (eig simétrico) | `≤ 1e-9` |
| `‖ifft(fft(x)) − x‖` | *round-trip* da FFT | `≤ 1e-12` |
| `det(A)` vs produto de pivôs | determinante | `≤ 1e-9 · |det|` |

`κ(A)` é o número de condição; problemas mal-condicionados perdem precisão de forma
**previsível** (e o `sci` reporta-o), não silenciosa.

Estas identidades são **impostas sobre muitos casos aleatórios** (não só matrizes
escolhidas à mão) pela suite de validação
[`crates/ayize-stdlib/tests/sci_validation.rs`](../ayize-lang/crates/ayize-stdlib/tests/sci_validation.rs):
50 sistemas (solve/inv/det), 40 QR+SVD, 40 Cholesky+eig, FFT *round-trip* para
`n = 1..33`, e o **determinismo** (mesma *seed* → sequência idêntica). Qualquer
violação falha o *build*.

## 3. Como reproduzir

```bash
cd ayize-lang

# validação numérica (todas as identidades acima, sobre casos aleatórios)
cargo test -p ayize-stdlib --test sci_validation
cargo test -p ayize-stdlib sci        # + testes unitários do sci e da complex

# demo das identidades em .az
ayize run examples/stdlib/sci.az

# determinismo do treino (mesma seed → mesma loss/geração)
ayize run examples/stdlib/nanogpt.az  # corre 2x: saída idêntica
```

---

Ver também: [`SPEC.md`](SPEC.md) (semântica/determinismo), [`MODULES.md`](MODULES.md#sci)
(API do `sci`), [`PAPER.md`](PAPER.md) (validação no relatório técnico).
