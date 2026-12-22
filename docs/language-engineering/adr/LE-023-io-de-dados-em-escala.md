# LE-023 — I/O de dados em escala: leitura em lotes na stdlib, protocolos de nicho em pacotes

- **Estado:** Proposto
- **Data:** 2026-12-22
- **Revisores:** McKinney (dono), Graydon, Pike
- **Relacionados:** [LE-010](LE-010-biblioteca-padrao.md), [LE-012](LE-012-interoperabilidade-e-abi.md), [LE-021](LE-021-tipo-bytes.md), [LE-024](LE-024-processamento-distribuido-de-dados.md), [plano de paridade](../AYIZE_SCALE_PARITY_PLAN.md), [AEP-0035](../../aep/AEP-0035.md)

## Contexto

A Ayize lê CSV, JSON, Parquet e Arrow IPC, e fala SQLite e PostgreSQL. Mas lê sempre **o ficheiro
inteiro** para um `Frame` em memória: `arrow_io::read_parquet` (`ayize-stdlib/src/arrow_io.rs:224`)
percorre todos os *record batches* e empilha-os em `Vec<Vec<Cell>>`. Um `Cell` é um enum por
valor, por isso um Parquet de 1 GB comprimido pode precisar de dezenas de GB. Não há leitura de
armazenamento de objectos (S3, GCS, Azure), nem `mmap`, nem clientes Kafka ou gRPC.

## Problema

"Grande escala" quer dizer dados maiores do que a RAM e dados que não estão no disco local. Uma
equipa que processa logs do Kafka ou Parquet no S3 em Go ou Rust tem bibliotecas maduras para os
dois. Sem leitura em lotes, a Ayize só serve para dados que cabem em memória várias vezes.

## Alternativas

| Opção | Avaliação |
|---|---|
| A. Tudo na stdlib: Kafka, gRPC, S3, GCS, Azure | REJECT: protocolos grandes, de nicho e em evolução; contra o LE-010 ("módulo novo exige AEP") e o tamanho do binário |
| B. **Blocos na stdlib, protocolos em pacotes** | **ADOPT** |
| C. Nada: deixar para FFI | insuficiente: ler em lotes é o mínimo de qualquer programa de dados |

## Decisão

1. **Leitura em lotes é da stdlib.** `data.scan_parquet`, `data.scan_csv` e `data.scan_ipc`
   devolvem um **iterador preguiçoso de `Frame`s** (o `iter` do #498), com `batch_rows`,
   projecção de colunas (`columns: [...]`) e, no Parquet, *predicate pushdown* só por
   estatísticas de *row group* (min/max). Compõe com `iter.map`/`filter`/`take` e com
   `parallel.map`.
2. **Escrita em lotes** simétrica (`data.sink_parquet(it, path)`), para que um pipeline de ponta a
   ponta não materialize o total.
3. **Armazenamento de objectos por HTTP, na stdlib:** S3 (e os compatíveis: MinIO, R2, GCS em modo
   interoperável) com assinatura SigV4, leitura por *range* (`GET` com `Range`), listagem e escrita
   simples. Só isto: sem multipart nem IAM avançado. Os `scan_*` aceitam `s3://`. Credenciais do
   ambiente (`AWS_*`), nunca na URL.
4. **`mmap` de ficheiros só interno** (Arrow IPC e leitura de pesos), nunca na superfície.
5. **Kafka e gRPC são pacotes.** Não há módulo `protobuf` para o utilizador (só um descodificador
   interno, usado pelo ONNX e pelo SentencePiece); o gRPC é um pacote com a sua codificação
   protobuf, sobre o HTTP/2 do runtime de rede ([LE-019](LE-019-runtime-de-rede.md)) quando existir; o Kafka por FFI ao `librdkafka`
   ([LE-012](LE-012-interoperabilidade-e-abi.md)) ou nativo em `.az` sobre `net` + `bytes`. A
   stdlib garante que esses pacotes são possíveis (bytes sem perdas, `net` não bloqueante, FFI).
6. **Bytes, não listas.** Todos os caminhos novos usam o tipo `bytes` do [LE-021](LE-021-tipo-bytes.md).

## Justificação

A leitura em lotes é o que separa "cabe em memória" de "grande escala", e é pouco código: o
`parquet`/`arrow` já devolvem *record batches*; o trabalho é não os juntar. O S3 por HTTP evita o
SDK da AWS e cobre a maioria dos casos de dados na cloud. Kafka e gRPC são precisos a muitos
serviços, mas não a quase todos os programas de dados — o critério de pacote do [plano](../AYIZE_SCALE_PARITY_PLAN.md#0-a-pergunta-e-a-regra).

## Consequências

- `Frame` continua em memória; o que muda é que um pipeline vê um `Frame` de cada vez.
- O conjunto S3 tem de ser testado contra um servidor local (MinIO em CI, ou um servidor de
  teste em Rust no próprio teste).
- Sem `aws-sdk`; a assinatura SigV4 usa o HMAC-SHA256 do RustCrypto (LE-010).

## Riscos

- O `Cell` por valor torna cada lote caro; a coluna tipada é um trabalho à parte (fora deste ADR).
- Compatibilidades S3 parciais (GCS, R2): documentar o que foi testado, mais nada.

## Estratégia de validação

- Ler um Parquet 10× maior do que um limite de RSS imposto (`ulimit -v` ou `AYIZE_MEMLIMIT`),
  agregar e obter o mesmo resultado que o Polars.
- S3: ler e escrever contra MinIO local; *range reads* verificados por byte.

## Condições para revisão

- Se a coluna tipada chegar antes, reavaliar o tamanho por omissão do lote.
- Mover o S3 para pacote se o código passar ~1 500 linhas ou exigir dependências novas.
