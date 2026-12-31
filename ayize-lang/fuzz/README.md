# Fuzzing com cobertura guiada (cargo-fuzz / libFuzzer)

Um alvo por parser de input não-confiável. Complementa os testes `fuzz_*` deterministas da
stdlib (job `fuzz-smoke` do CI): aqui o libFuzzer muta o input guiado pela cobertura do código.

Este crate é só de dev/CI: não é membro do workspace e o binário `ayize` não depende dele.

| Alvo | O que exercita |
|---|---|
| `json` | `json.parse` + round-trip `to_string`→`parse` + `json.repair` (saída de LLM) |
| `toml` | `toml.parse` + `to_string` |
| `yaml` | `yaml.parse` + `to_string` |
| `csv` | `parse`, `parse_with_header` (estrita e tolerante) + round-trip `write`→`parse` |
| `gguf` | `read_header` + `read_tensor_f32` de cada tensor (F32/F16/quants/K-quants) |
| `onnx` | `onnx.parse` (protobuf) + `onnx.run` do grafo |
| `safetensors` | `safetensors.load` + round-trip `save`→`load` |
| `checkpoint` | `load_state`, `load_gpt2_hf`, `load_llama_hf` (geometria de cabeças vinda do 1.º byte) |
| `az_parse` | lexer + parser de `.az`, incl. a formatação do erro de parse |
| `spm` | SentencePiece `tokenizer.model` + encode/decode |
| `bpe` | HuggingFace `tokenizer.json` (BPE byte-level) + encode/decode |
| `sqlite` | leitor SQLite: `open`, `tables`, `columns`, `rows` |
| `seal` | `crypto.seal_key(b)` e `crypto.open` com bytes de fora + ida e volta `seal`→`open`, com um byte trocado |
| `kem` | `crypto.kem_public(b)`, `crypto.kem_secret(b)` e `decapsulate` com bytes de fora |
| `sign` | `crypto.verify_key(b)`, `crypto.sign_secret(b)` e `verify` com bytes de fora, nos três algoritmos |
| `password` | `crypto.password_verify` com um resumo (formato PHC) de fora |
| `bytes_reader` | a posição e os limites do `bytes.reader`, com tamanhos hostis |
| `http_request` | pedidos que o `http.serve` recebe (`RequestParser`): o mesmo resultado seja qual for o corte das leituras, e reescrever→reler |
| `http_response` | respostas que o cliente recebe, incluindo `chunked` e SSE: idem, e servidor→cliente |

Nos dois alvos HTTP, os 2 primeiros bytes do input são controlo (o modo e o tamanho de cada leitura) e o resto é
o que vem da rede.

## Correr

Precisa de nightly (o libFuzzer usa `-Zsanitizer=address`) e do `cargo-fuzz`:

```bash
rustup toolchain install nightly --profile minimal
cargo +nightly install cargo-fuzz --locked
```

```bash
cd ayize-lang/fuzz
./run.sh                     # todos os alvos, 60 s cada
SECS=600 ./run.sh gguf onnx  # só estes, 10 min cada
cargo +nightly fuzz run json corpus/json seeds/json -- -max_total_time=60
```

- `seeds/<alvo>/` — sementes pequenas e válidas, versionadas.
- `corpus/<alvo>/` — o corpus que o libFuzzer vai descobrindo (não versionado; no CI passa de
  uma noite para a seguinte via cache).
- `artifacts/<alvo>/` — inputs que deram crash/pânico/timeout/OOM.

## Quando aparece um crash

```bash
cargo +nightly fuzz run <alvo> artifacts/<alvo>/crash-…   # reproduz
cargo +nightly fuzz tmin <alvo> artifacts/<alvo>/crash-…  # minimiza
```

Corrige-o no parser como erro-valor (`Err`, nunca pânico) e acrescenta o input minimizado como
teste de regressão no módulo do parser (`#[test]` ao lado dos `fuzz_*`).

## CI

`.github/workflows/fuzz.yml`: cada alvo corre 15 min todas as noites (cron), 60 s num PR que
mexa nos parsers ou em `fuzz/`, e o tempo que se quiser via `workflow_dispatch`. Um crash
faz o job falhar e o input fica no artefacto `fuzz-crashes-<alvo>`.

Limites usados: `-timeout=10` (um input que demore mais de 10 s conta como *hang*),
`-rss_limit_mb=2048`, `-max_len=262144`.
