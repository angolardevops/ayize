# AEP — Ayize Enhancement Proposals

Os **AEPs** são os documentos de desenho do Ayize: o mecanismo pelo qual mudanças
substanciais à linguagem, à biblioteca padrão e aos processos são propostas,
especificadas e adoptadas. É o equivalente do PEP (Python) / JEP (Java) / KEEP (Kotlin).

- **Como funciona o processo:** [AEP-1](AEP-0001.md).
- **Governação e o comité:** [GOVERNANCE.md](../../GOVERNANCE.md).
- **Escrever um AEP:** copia [`template.md`](template.md) e abre um PR para `docs/aep/`.

## Índice

| AEP | Título | Tipo | Estado |
|----:|---|---|---|
| [1](AEP-0001.md) | O processo AEP e a governação | Process | Active |
| [2](AEP-0002.md) | Suite de conformância executável | Process | Active |
| [3](AEP-0003.md) | Breadth numérica f64 (lstsq/pinv/rank/cond/normas) | Standards Track | Final |
| [4](AEP-0004.md) | Arquivo citável (DOI Zenodo) e relatório técnico | Process | Accepted |
| [5](AEP-0005.md) | Backend compilado (JIT LLVM) + contrato de equivalência | Standards Track | Accepted |
| [6](AEP-0006.md) | Carregar pesos de modelos reais (F16/BF16) | Standards Track | Final |
| [9](AEP-0009.md) | RMSNorm e RoPE (arquiteturas modernas) | Standards Track | Final |
| [7](AEP-0007.md) | Paralelismo multi-núcleo (`parallel.map`) | Standards Track | Aceite (parcial) |
| [8](AEP-0008.md) | K-quants do GGUF (Q2_K…Q6_K) | Standards Track | Final |
| [10](AEP-0010.md) | Execução de grafos ONNX (`onnx.run`, Fase-1) | Standards Track | Aceite (parcial) |
| [11](AEP-0011.md) | Correção de três falhas silenciosas (regex, os.exec) | Standards Track | Final |
| [12](AEP-0012.md) | Arquitetura Llama (RMSNorm+RoPE+SwiGLU) | Standards Track | Final |
| [13](AEP-0013.md) | Carregar checkpoints HuggingFace Llama (GQA, N camadas) | Standards Track | Final |
| [14](AEP-0014.md) | Tokenizer BPE byte-level (HuggingFace tokenizer.json) | Standards Track | Final |
| [15](AEP-0015.md) | Tokenizer SentencePiece (tokenizer.model — Llama-1/2, Mistral) | Standards Track | Final |
| [16](AEP-0016.md) | Builtins com foco LLM — auditoria e roadmap (uuid, sample, …) | Process | Ativo |
| [17](AEP-0017.md) | Filas nativas (queue) — prioridade, pop bloqueante, consumo paralelo | Standards Track | Final |
| [18](AEP-0018.md) | Bases de dados (sql) — SQLite (leitura); PostgreSQL faseado | Standards Track | Ativo |
| [19](AEP-0019.md) | Backend AOT LLVM nativo (do JIT-subset ao binário nativo) | Standards Track | Draft |
| [20](AEP-0020.md) | Kernels GPU de produção (tiling, fusão, quantização, treino residente) | Standards Track | Draft |
| [21](AEP-0021.md) | Transporte distribuído (trait `Transport`; in-process/MPI/NCCL) | Standards Track | Draft |
| [22](AEP-0022.md) | Stdlib no backend nativo (ponte C-ABI; caminho para cobertura AOT total) | Standards Track | Draft |
| [23](AEP-0023.md) | Frame distribuído (scatter/gather via Arrow IPC) + Frame no backend nativo | Standards Track | Draft |
| [24](AEP-0024.md) | Generalidade n-d na GPU (broadcasting) + f16/bf16 + máscara de padding | Standards Track | Draft |
| [25](AEP-0025.md) | Completude do backend nativo (captura mutável, mutação in-place, desboxagem por tipo) | Standards Track | Draft |

> *Standards Track* (mudanças de linguagem/stdlib) seguem a regra **spec-first**: a
> especificação, a implementação de referência e os testes têm de existir antes de o
> AEP passar a `Final`.

## Estados

`Draft` → `Review` → `Accepted` → `Final` · ou `Rejected` / `Withdrawn` / `Deferred` /
`Superseded`. AEPs de processo em vigor contínuo ficam `Active`.
