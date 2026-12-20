# Benchmarks de treino — linha de base (ADR-0010, portão G0)

Números medidos com `ayize bench train`. Regra do [ADR-0010](adr/0010-energia-medida.md): um
número de desempenho ou de energia só aparece na documentação com o JSON e o commit ao lado.

## Como reproduzir

```console
$ cd ayize-lang
$ cargo build --release -p ayize-cli
$ ./target/release/ayize bench train --preset small --out resultado.json
```

O JSON vai para o stdout (e para `--out`); o resumo legível vai para o stderr. Formato em
[docs/CLI.md](CLI.md#bench-train).

## 2026-12-20 — Apple M5 Pro, CPU

| | |
|---|---|
| Hardware | Apple M5 Pro, 18 núcleos, 24 GiB, macOS 26.5.1 |
| Commit | `761840dd0620` |
| Backend | CPU (build sem features GPU), núcleo `f64` |
| Energia | IOReport "Energy Model" (CPU + GPU + ANE + DRAM do SoC) |
| JSON | [`tiny`](benchmarks/2026-12-20-m5pro-tiny.json) · [`small`](benchmarks/2026-12-20-m5pro-small.json) |

| Preset | Parâmetros | Tokens/s | ms/passo p50 (p95) | GFLOP/s efectivos | Energia | Pico RSS |
|---|---:|---:|---:|---:|---:|---:|
| `tiny` | 137 216 | 10 287 | 24,2 (28,6) | 8,2 | 1,8 mJ/token | 47 MiB |
| `small` | 12 271 616 | 808–814 | 626–632 (639–643) | 58,3–58,7 | 40,5–43,7 mJ/token | 1,4 GiB |

`small` foi corrido 3 vezes (intervalo mostrado); `tiny` uma vez. Quase toda a energia é de CPU:
no `small`, cerca de 102–110 J de CPU, 1,4–1,5 J de DRAM e 0,1 J de GPU por corrida de 5 passos.

### Como ler estes números

- **Âmbito da energia:** os contadores do IOReport são do **SoC inteiro**, não do processo. O que
  mais estiver a correr na máquina entra na conta. Numa corrida anterior do mesmo preset, noutro
  momento, deu 53 mJ/token. Para comparar, repete e usa máquinas paradas.
- **MFU:** não reportado. O pico de FLOP/s `f64` deste CPU não está publicado, e o benchmark não
  inventa um. Com um pico conhecido: `--peak-tflops X`.
- **O que estes números medem:** o caminho actual (tensor `f64` no host, autograd `Rc/RefCell`).
  O matmul `f64` isolado chega a cerca de 90–100 GFLOP/s nesta máquina; um passo de treino fica em
  cerca de 58, o que inclui o custo do autograd e das operações fora do matmul. São esses os
  bloqueadores B1–B3 da [avaliação de prontidão](PRONTIDAO-2026-12.md), e esta tabela é a base contra
  a qual os ADR-0003 a 0006 têm de mostrar ganhos.
- **`small` tem só 5 passos:** chega para tokens/s estáveis (p50 e p95 próximos), mas a energia
  tem mais ruído.
- **Pico de RSS:** memória residente do processo no host, não memória do device.

### Na CI

Cada PR e cada push para `main` corre `ayize bench train --preset tiny` no job
`bench-train (tiny)`: verifica o contrato do JSON, escreve uma tabela no resumo do job e guarda o
JSON no log e como artefacto `bench-train-tiny` (7 dias; o upload não bloqueia o job). Os runners do GitHub são partilhados, por isso estes
números servem para ver tendências, não como resultado de benchmark nem como portão. A energia sai
`null` nesses runners (RAPL só para root, sem GPU NVIDIA), sempre com a razão.

### Ainda não medido

- GPU (wgpu e CUDA): build com `--features gpu` / `gpu-cuda`. Os matmuls grandes passam pela GPU;
  o resto do passo continua no CPU.
- Energia em GPU NVIDIA (NVML) e em Linux com RAPL: ambos implementados, nenhum ainda validado
  em hardware.
- Preset GPT-2 124M (portão G2).
