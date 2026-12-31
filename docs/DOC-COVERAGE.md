# Cobertura da documentação

> Gerado por `AYIZE_DOC_BLESS=1 cargo test -p ayize-cli --test doc_coverage`. Não editar à mão.

A lista do que existe sai do código. **Documentado**: tem a sua entrada na documentação. **Executado**:
aparece num exemplo que `doc_examples` corre em cada `cargo test`. Verificado é ter as duas coisas; não diz
que a explicação é boa, nem que todos os casos limite estão cobertos.

| Componente | Implementado | Documentado | Executado | Verificado |
|---|---:|---:|---:|---:|
| Biblioteca padrão | 405 | 357 | 200 | 198 |
| Métodos dos tipos nativos | 165 | 160 | 104 | 104 |
| Códigos de erro | 148 | 148 | 35 | 35 |

## Biblioteca padrão

| Componente | Verificados | O que falta |
|---|---:|---|
| `agent` | 2/2 |  |
| `bpe` | 0/1 | **sem exemplo executado:** `bpe.from_file` |
| `bytes` | 2/4 | **sem exemplo executado:** `bytes.from`, `bytes.read` |
| `chat` | 0/1 | **por documentar:** `chat.render` |
| `checkpoint` | 5/5 |  |
| `collections` | 2/2 |  |
| `complex` | 3/6 | **por documentar:** `complex.dft`, `complex.idft`<br>**sem exemplo executado:** `complex.i` |
| `context` | 2/3 | **sem exemplo executado:** `context.with_signal` |
| `crypto` | 12/18 | **por documentar:** `crypto.rand_below`, `crypto.rand_u64`<br>**sem exemplo executado:** `crypto.kem_secret`, `crypto.rand_bytes`, `crypto.sign_secret`, `crypto.verify_key` |
| `csv` | 3/3 |  |
| `data` | 7/21 | **por documentar:** `data.column`, `data.frame`<br>**sem exemplo executado:** `data.csv`, `data.from_jsonl`, `data.json`, `data.parquet`, `data.read_csv`, `data.read_parquet`, `data.scan_csv`, `data.scan_ipc`, `data.scan_parquet`, `data.sink_csv`, `data.sink_parquet`, `data.stream` |
| `dataset` | 1/5 | **por documentar:** `dataset.shard`<br>**sem exemplo executado:** `dataset.jsonl`, `dataset.lines`, `dataset.text` |
| `deque` | 1/1 |  |
| `dist` | 3/6 | **por documentar:** `dist.tcp`, `dist.tcp_ring`<br>**sem exemplo executado:** `dist.mpi` |
| `dlpack` | 0/3 | **por documentar:** `dlpack.describe`<br>**sem exemplo executado:** `dlpack.capsule`, `dlpack.from_capsule` |
| `e2e` | 0/3 | **por documentar:** `e2e.shell`, `e2e.spawn`<br>**sem exemplo executado:** `e2e.it` |
| `encoding` | 2/6 | **sem exemplo executado:** `encoding.hex_decode`, `encoding.hex_encode`, `encoding.url_decode`, `encoding.url_encode` |
| `error` | 0/2 | **por documentar:** `error.new`, `error.wrap` |
| `ffi` | 2/2 |  |
| `flags` | 0/1 | **por documentar:** `flags.parse` |
| `fs` | 3/9 | **por documentar:** `fs.size`<br>**sem exemplo executado:** `fs.is_dir`, `fs.is_file`, `fs.remove_dir_all`, `fs.remove_file`, `fs.walk` |
| `func` | 2/2 |  |
| `fuzz` | 0/8 | **por documentar:** `fuzz.bool`, `fuzz.float`, `fuzz.int`, `fuzz.list`, `fuzz.one_of`, `fuzz.str`, `fuzz.tuple2`<br>**sem exemplo executado:** `fuzz.run` |
| `gguf` | 0/2 | **sem exemplo executado:** `gguf.info`, `gguf.load` |
| `gpt` | 3/7 | **sem exemplo executado:** `gpt.classifier`, `gpt.full`, `gpt.load`, `gpt.prompt` |
| `hash` | 2/12 | **por documentar:** `hash.hmac_sha256`<br>**sem exemplo executado:** `hash.blake3`, `hash.blake3_hex`, `hash.sha256`, `hash.sha3_256`, `hash.sha3_256_hex`, `hash.sha3_512`, `hash.sha3_512_hex`, `hash.sha512`, `hash.sha512_hex` |
| `heap` | 2/2 |  |
| `http` | 2/9 | **sem exemplo executado:** `http.delete`, `http.get`, `http.post`, `http.put`, `http.request`, `http.serve`, `http.stream` |
| `image` | 0/2 | **sem exemplo executado:** `image.from_ppm`, `image.new` |
| `io` | 4/7 | **sem exemplo executado:** `io.read_bytes`, `io.read_line`, `io.write_bytes` |
| `iter` | 3/5 | **sem exemplo executado:** `iter.range`, `iter.repeat` |
| `json` | 3/5 | **sem exemplo executado:** `json.jq`, `json.parse_list` |
| `kvcache` | 1/1 |  |
| `linalg` | 7/15 | **por documentar:** `linalg.arange`, `linalg.full`, `linalg.num_threads`<br>**sem exemplo executado:** `linalg.cat`, `linalg.stack`, `linalg.tril`, `linalg.triu`, `linalg.vector` |
| `llama` | 1/1 |  |
| `log` | 3/3 |  |
| `math` | 16/37 | **sem exemplo executado:** `math.abs`, `math.acos`, `math.asin`, `math.atan`, `math.atan2`, `math.cbrt`, `math.ceil`, `math.cos`, `math.e`, `math.floor`, `math.inf`, `math.lcm`, `math.ln`, `math.log`, `math.log10`, `math.log2`, `math.max`, `math.min`, `math.sin`, `math.tan`, `math.tau` |
| `metrics` | 4/6 | **sem exemplo executado:** `metrics.f1`, `metrics.perplexity` |
| `net` | 2/3 | **sem exemplo executado:** `net.udp_bind` |
| `nn` | 19/39 | **por documentar:** `nn.dpo_loss`, `nn.permute`, `nn.reshape`, `nn.seq_logprob`, `nn.transpose`<br>**sem exemplo executado:** `nn.attention_masked`, `nn.cat`, `nn.div`, `nn.gelu`, `nn.mul`, `nn.rms_norm`, `nn.rope`, `nn.scale`, `nn.silu`, `nn.slice`, `nn.softmax_rows`, `nn.stack`, `nn.sub`, `nn.sum`<br>**só em exemplo:** `nn.add_bias` |
| `objstore` | 0/5 | **sem exemplo executado:** `objstore.download`, `objstore.get`, `objstore.list`, `objstore.put`, `objstore.upload` |
| `onnx` | 0/3 | **sem exemplo executado:** `onnx.info`, `onnx.load`, `onnx.run` |
| `opt` | 3/3 |  |
| `os` | 5/8 | **por documentar:** `os.vars`<br>**sem exemplo executado:** `os.set_env`, `os.signal` |
| `parallel` | 1/2 | **sem exemplo executado:** `parallel.go` |
| `path` | 4/6 | **sem exemplo executado:** `path.basename`, `path.parent` |
| `plot` | 6/6 |  |
| `quant` | 3/6 | **sem exemplo executado:** `quant.dequantize_q4`, `quant.q4matmul`, `quant.qmatmul` |
| `queue` | 1/1 |  |
| `rag` | 3/3 |  |
| `random` | 1/1 |  |
| `regex` | 1/1 |  |
| `retry` | 1/1 |  |
| `runtime` | 2/3 | **sem exemplo executado:** `runtime.prometheus` |
| `sample` | 3/6 | **por documentar:** `sample.multinomial`<br>**sem exemplo executado:** `sample.repetition_penalty`, `sample.top_p` |
| `schedule` | 1/3 | **sem exemplo executado:** `schedule.constant`, `schedule.linear` |
| `sci` | 1/4 | **por documentar:** `sci.from_rows`<br>**sem exemplo executado:** `sci.identity`, `sci.zeros` |
| `spm` | 0/1 | **sem exemplo executado:** `spm.from_file` |
| `sql` | 3/7 | **por documentar:** `sql.sqlite_vacuum`<br>**sem exemplo executado:** `sql.mysql`, `sql.postgres`, `sql.sqlite_query` |
| `stats` | 4/12 | **por documentar:** `stats.mode`, `stats.normal_cdf`, `stats.normal_pdf`<br>**sem exemplo executado:** `stats.max`, `stats.median`, `stats.min`, `stats.quantile`, `stats.sum` |
| `task` | 2/2 |  |
| `test` | 3/7 | **por documentar:** `test.skip`, `test.todo`<br>**sem exemplo executado:** `test.after_each`, `test.before_each` |
| `text` | 4/7 | **sem exemplo executado:** `text.nfd`, `text.nfkc`, `text.nfkd` |
| `time` | 7/12 | **por documentar:** `time.Instant`, `time.timestamp`<br>**sem exemplo executado:** `time.civil`, `time.unix_millis`<br>**só em exemplo:** `time.Stopwatch` |
| `tokenizer` | 2/2 |  |
| `toml` | 2/4 | **sem exemplo executado:** `toml.read`, `toml.write` |
| `trace` | 1/1 |  |
| `uuid` | 3/6 | **por documentar:** `uuid.nil`, `uuid.version`<br>**sem exemplo executado:** `uuid.parse` |
| `vec` | 2/5 | **sem exemplo executado:** `vec.dot`, `vec.norm`, `vec.normalize` |
| `vllm` | 1/1 |  |
| `yaml` | 2/4 | **sem exemplo executado:** `yaml.read`, `yaml.write` |
| `zero` | 2/2 |  |

## Métodos dos tipos nativos

| Componente | Verificados | O que falta |
|---|---:|---|
| `decimal` | 10/10 |  |
| `iter` | 7/20 | **por documentar:** `iter.to_list()`<br>**sem exemplo executado:** `iter.all()`, `iter.any()`, `iter.chain()`, `iter.enumerate()`, `iter.first()`, `iter.flat_map()`, `iter.next()`, `iter.reduce()`, `iter.skip()`, `iter.take_while()`, `iter.try_map()`, `iter.zip()` |
| `list` | 37/43 | **sem exemplo executado:** `list.filter()`, `list.group_by()`, `list.partition()`, `list.try_map()`, `list.with()`, `list.without()` |
| `map` | 9/12 | **sem exemplo executado:** `map.with()`, `map.with_all()`, `map.without()` |
| `set` | 10/12 | **sem exemplo executado:** `set.with()`, `set.without()` |
| `string` | 28/28 |  |
| `tensor` | 3/40 | **por documentar:** `tensor.is_finite()`, `tensor.matmul_bf16()`, `tensor.matmul_f16()`, `tensor.matmul_parallel()`<br>**sem exemplo executado:** `tensor.abs()`, `tensor.add()`, `tensor.argmax()`, `tensor.bmm()`, `tensor.cos()`, `tensor.div()`, `tensor.dot()`, `tensor.dtype()`, `tensor.exp()`, `tensor.log()`, `tensor.matmul()`, `tensor.max()`, `tensor.mean()`, `tensor.min()`, `tensor.mul()`, `tensor.ndim()`, `tensor.neg()`, `tensor.permute()`, `tensor.pow()`, `tensor.relu()`, `tensor.reshape()`, `tensor.scale()`, `tensor.sin()`, `tensor.slice()`, `tensor.softmax()`, `tensor.sqrt()`, `tensor.std()`, `tensor.sub()`, `tensor.to_frame()`, `tensor.transpose()`, `tensor.tril()`, `tensor.triu()`, `tensor.var()` |

## Códigos de erro

| Componente | Verificados | O que falta |
|---|---:|---|
| `E03xx` | 0/1 | **sem exemplo executado:** `E0317` |
| `E04xx` | 4/11 | **sem exemplo executado:** `E0410`, `E0411`, `E0420`, `E0426`, `E0427`, `E0432`, `E0451` |
| `E05xx` | 21/83 | **sem exemplo executado:** `E0500`, `E0501`, `E0503`, `E0504`, `E0511`, `E0512`, `E0513`, `E0514`, `E0515`, `E0523`, `E0526`, `E0533`, `E0535`, `E0536`, `E0537`, `E0538`, `E0539`, `E0541`, `E0543`, `E0545`, `E0548`, `E0549`, `E0551`, `E0552`, `E0555`, `E0557`, `E0558`, `E0559`, `E0560`, `E0561`, `E0562`, `E0564`, `E0565`, `E0566`, `E0570`, `E0571`, `E0572`, `E0573`, `E0574`, `E0575`, `E0577`, `E0578`, `E0579`, `E0580`, `E0582`, `E0583`, `E0584`, `E0585`, `E0586`, `E0587`, `E0588`, `E0589`, `E0590`, `E0591`, `E0592`, `E0593`, `E0594`, `E0595`, `E0596`, `E0597`, `E0598`, `E0599` |
| `E06xx` | 3/28 | **sem exemplo executado:** `E0600`, `E0601`, `E0602`, `E0603`, `E0604`, `E0605`, `E0606`, `E0610`, `E0611`, `E0612`, `E0613`, `E0614`, `E0615`, `E0616`, `E0617`, `E0618`, `E0619`, `E0621`, `E0622`, `E0624`, `E0625`, `E0629`, `E0630`, `E0631`, `E0632` |
| `W0xxx` | 7/25 | **sem exemplo executado:** `W0001`, `W0002`, `W0005`, `W0006`, `W0008`, `W0009`, `W0010`, `W0011`, `W0012`, `W0013`, `W0014`, `W0015`, `W0016`, `W0017`, `W0024`, `W0026`, `W0027`, `W0028` |
