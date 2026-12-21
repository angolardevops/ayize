# Validação contra implementações de referência

Cada linha aqui é uma comparação reproduzível entre a Ayize e uma implementação de referência
pública, com o commit, as versões e o comando. Uma comparação só entra com o resultado medido.

## G2, parte 1: logits do GPT-2 124M (2026-12-21)

**Resultado: passa.** Os logits do `Gpt` da Ayize, carregado com os pesos publicados do GPT-2,
coincidem com os do HuggingFace transformers.

| | |
|---|---|
| Commit | `8ffa5189b183` |
| Pesos | `openai-community/gpt2`, `model.safetensors` (548 105 171 bytes, F32) |
| Referência | transformers 4.57.6, torch 2.8.0 (CPU), `GPT2LMHeadModel` |
| Entrada | 16 tokens: "The Ayize language trains and serves models on the hardware you already have, and" |
| Modelo da Ayize | `Gpt::from_gpt2_hf`: 124 439 808 parâmetros, cabeça partilhada, tensores `f64` |

| Comparação | max \|Δ\| | média \|Δ\| | Mesmo token mais provável nas 16 posições |
|---|---:|---:|:---:|
| contra a referência em float64 | 3,8·10⁻¹³ | 9,2·10⁻¹⁴ | sim |
| contra a referência em float32 (critério: ±1e-3) | 3,6·10⁻⁴ | 5,6·10⁻⁵ | sim |

Como ler:

- **A equivalência é exacta.** Contra a referência em float64, a diferença está no limite da
  precisão numérica. Os 3,6·10⁻⁴ contra a float32 são o erro de arredondamento da própria
  referência em f32, não da Ayize.
- **Encontrou e corrigiu um erro.** A constante √(2/π) da GELU estava truncada (0,7978846) e dava
  4,4·10⁻⁶ de diferença. Com o valor exacto, a diferença desceu para 3,8·10⁻¹³.
- **"Em f32" ainda não se aplica à Ayize.** O núcleo de tensores da Ayize é só `f64` (ADR-0003). O
  critério ±1e-3 foi aplicado aos logits `f64` da Ayize contra a referência f32.
- **Âmbito:** uma frase de 16 tokens, não o contexto inteiro de 1024. Os ids vieram do tokenizer
  do HuggingFace.

Os ids desta comparação vieram do tokenizer do HuggingFace. O BPE da Ayize foi validado à parte;
ver a secção seguinte.

O portão G2 completo também exige treinar numa GPU até à loss de referência publicada, com MFU
≥30 %. Essa parte **não foi feita**.

### Reproduzir

Os pesos e o ambiente Python ficam fora do repositório. O `torch` só serve para gerar a
referência; não é uma dependência da Ayize.

```console
$ python3 -m venv ref && ref/bin/pip install torch transformers
$ # descarregar config.json, model.safetensors, vocab.json e merges.txt de
$ # https://huggingface.co/openai-community/gpt2 para gpt2/
$ ref/bin/python ayize-lang/tools/g2/gpt2_reference.py gpt2 r
$ cd ayize-lang && cargo run --release -p ayize-stdlib --example gpt2_hf_check -- ../gpt2 ../r
```

Saída desta corrida:

```text
loaded: 124439808 params, vocab 50257, d 768, ctx 1024, layers 12 (0.6 s)
forward: 16 tokens in 0.15 s
vs reference f64: max |Δ| = 3.837e-13 (token 7, id 27571), mean |Δ| = 9.170e-14, argmax equal at every position: true
vs reference f32: max |Δ| = 3.559e-4 (token 11, id 25038), mean |Δ| = 5.592e-5, argmax equal at every position: true, tolerance 1e-3
argmax of the last position: id 340
G2 logits: PASS
```

## Tokenizer BPE do GPT-2 (2026-12-21)

**Resultado: passa.** O `bpe` da Ayize, com o vocabulário do GPT-2, dá os mesmos ids que o
`tokenizers` do HuggingFace em todos os casos. Em todos eles, `decode` dos ids de referência
devolve o texto original.

| | |
|---|---|
| Referência | transformers 4.57.6, tokenizers 0.22.2 (`GPT2TokenizerFast`) |
| Tokenizer | `vocab.json` + `merges.txt` do `openai-community/gpt2`. O `tokenizer.json` foi gerado localmente com `save_pretrained` |
| Corpus | 2104 textos, 207 559 tokens: 31 casos difíceis escritos à mão e cada parágrafo de 136 blocos de Rust, 142 de `.az` (conformance) e 1795 de Markdown (docs, ADRs, README) |
| Resultado | 2104 idênticos, 0 diferentes; `decode(ids) ≠ texto` em 0 casos |

Os casos difíceis cobrem:
- contrações em minúsculas e maiúsculas;
- espaços, tabs e quebras de linha múltiplos, no início e no fim;
- números, datas, pontuação e URLs;
- português acentuado e caracteres compostos (NFD);
- CJK, grego, cirílico, árabe, hebraico e devanágari;
- emoji com ZWJ e bandeiras;
- espaços de largura zero e não separáveis;
- código, e `<|endoftext|>` sozinho e no meio de texto.

**Encontrou e corrigiu um erro.** O `<|endoftext|>` era partido em 7 ids de texto, em vez do
id 50256. Agora os `added_tokens` do `tokenizer.json` são reconhecidos por `encode`, como no
HuggingFace. O novo `encode_ordinary` trata-os como texto comum, para texto não confiável. As
flags `lstrip`/`rstrip`/`single_word` não são aplicadas: um ficheiro que as active é recusado
no carregamento, em vez de dar ids diferentes sem aviso.

**Âmbito:** só o vocabulário do GPT-2, com este corpus (sobretudo português e inglês técnico).
O Llama-3 e um corpus maior, com todo o Unicode, estão na secção seguinte.

### Reproduzir

```console
$ ref/bin/python ayize-lang/tools/g2/bpe_reference.py gpt2 bpe_ref.json docs/*.md ayize-lang/conformance/*.az
$ cd ayize-lang && cargo run --release -p ayize-stdlib --example bpe_hf_check -- ../gpt2 ../bpe_ref.json
```

Saída desta corrida:

```text
2104 cases, 207559 reference tokens: 2104 identical, 0 different; decode(hf ids) != text in 0 (0.11 s)
BPE vs HF: PASS
```

## Tokenizer BPE do Llama-3 (2026-12-21)

**Resultado: passa.** Com o `tokenizer.json` do Llama-3, o `bpe` da Ayize dá os mesmos ids que o
`tokenizers` do HuggingFace em todos os casos. O texto é cortado nos mesmos pedaços (as *pieces*
do pré-tokenizador) e `decode` dos ids de referência devolve sempre o texto original. A mesma
bateria passa também com o GPT-2.

| | |
|---|---|
| Referência | tokenizers 0.22.2 (`Tokenizer.from_file`, `encode(text, add_special_tokens=False)` e `pre_tokenize_str`) |
| Tokenizer | `tokenizer.json` do Llama-3 8B: 128 000 entradas de vocabulário e 256 tokens especiais. Descarregado de `NousResearch/Meta-Llama-3-8B`, uma cópia aberta do ficheiro do repositório `meta-llama`, que exige aceitar a licença. SHA-256 `e134af98…2d06cc7`. Não está no repositório (licença Llama 3) |
| Corpus | 132 620 textos, 3 663 460 tokens (ver abaixo) |
| Resultado Llama-3 | 132 620 idênticos em ids e em *pieces*, 0 diferentes; `decode(ids) ≠ texto` em 0 casos |
| Resultado GPT-2 | 55 886 textos (o vocabulário é menor), 3 977 442 tokens: todos idênticos em ids e em *pieces* |

O corpus junta:
- os 31 casos difíceis do GPT-2 e 16 próprios do Llama-3 (`\r\n`, números de 1 a 7 dígitos,
  contrações em maiúsculas, tokens especiais do formato de chat);
- uma varredura Unicode: cada ponto de código atribuído até U+2FFFF, rodeado de letras, números,
  espaços, quebras de linha e pontuação;
- cada token do vocabulário, descodificado;
- cada parágrafo da documentação do projecto.

**O que foi preciso mudar:**
- **A regex de pré-tokenização.** O `bpe` aplicava a do GPT-2 a qualquer `tokenizer.json`. O
  Llama-3 usa outra: agrupa números de 3 em 3, as contrações não distinguem maiúsculas e as
  quebras de linha separam-se do resto. Agora o `bpe` lê o `pre_tokenizer` do ficheiro e
  reconhece as duas regexes, ambas reproduzidas por scanners dedicados.
- **O `ignore_merges` do Llama-3.** Um pedaço que já está inteiro no vocabulário passa a dar esse
  id directamente, sem passar pelas *merges*. Sem isto, 588 tokens do vocabulário saíam partidos.
- **As classes Unicode.** O `is_alphabetic`/`is_numeric` do Rust não coincidem com o `\p{L}`/
  `\p{N}` do Oniguruma, o motor de regex do `tokenizers`. Diferem, por exemplo, nas vogais
  combinantes do devanágari e nos numerais romanos. As tabelas estão em `unicode_tables.rs`,
  geradas perguntando ao próprio Oniguruma, que segue o Unicode 16. Com o GPT-2 os ids já
  coincidiam antes desta correcção; os pedaços não eram comparados.
- **Recusa do que não é suportado.** Outro `pre_tokenizer`, um `normalizer`, ou
  `continuing_subword_prefix`, `end_of_word_suffix` e `dropout` dão erro ao carregar o ficheiro,
  em vez de ids errados sem aviso. Ficam de fora, por exemplo, o Qwen2, que usa outra regex e o
  normalizador NFC.

**Âmbito:**
- **Sem BOS.** `encode` não acrescenta o `<|begin_of_text|>` (id 128000) que o `post_processor`
  do Llama-3 põe no início. A comparação usa `add_special_tokens=False`. Para o modelo, junta-se
  esse id à mão.
- **Versões.** Foram testados o Llama-3 8B, o Llama-3.1 8B e o Llama-3.2 1B (secções seguintes).
  O ficheiro do Llama-3.3 70B Instruct tem o mesmo hash que os do 3.1 e do 3.2.

### Reproduzir

```console
$ ref/bin/python ayize-lang/tools/g2/tokenizer_reference.py llama3/tokenizer.json llama3/ref.json docs/*.md README.md
$ cd ayize-lang && cargo run --release -p ayize-stdlib --example bpe_hf_check -- ../llama3 ../llama3/ref.json
```

Saída desta corrida:

```text
pre-tokenizer: Llama3
132620 cases, 3663460 reference tokens: 132620 identical, 0 different; decode(hf ids) != text in 0 (4.39 s)
pre-tokenizer pieces: 132620 cases, 0 different
BPE vs HF: PASS
```

### Llama-3.1 (2026-12-21)

**Resultado: passa.** O `tokenizer.json` do Llama-3.1 8B dá, também aqui, os mesmos ids e os mesmos
pedaços que o HuggingFace em todos os casos.

| | |
|---|---|
| Tokenizer | `tokenizer.json` do Llama-3.1 8B, descarregado de `unsloth/Meta-Llama-3.1-8B`, uma cópia aberta do repositório `meta-llama`, que exige aceitar a licença. SHA-256 `6b9e4e7f…bbe39537b`. Não está no repositório (licença Llama 3.1) |
| Corpus | o da secção anterior, mais 2 casos com os tokens novos do 3.1: 132 633 textos, 3 664 815 tokens |
| Resultado | 132 633 idênticos em ids e em *pieces*, 0 diferentes; `decode(ids) ≠ texto` em 0 casos |

Em relação ao Llama-3, o ficheiro tem o mesmo vocabulário, as mesmas *merges* (guardadas no
formato `["a", "b"]` em vez de `"a b"`), a mesma regex e as mesmas flags. Mudam os nomes de
alguns dos 256 tokens especiais: por exemplo, o id 128010 passa a `<|python_tag|>` e o 128008 a
`<|eom_id|>`, usados nas chamadas de ferramentas. Ficam reconhecidos como unidades atómicas por
`encode`: `<|python_tag|>print(1)<|eom_id|>` dá 6 ids no 3.1 e 16 no 3.

### Llama-3.2 (2026-12-21)

**Resultado: passa.** O `tokenizer.json` do Llama-3.2 1B dá os mesmos ids e os mesmos pedaços que o
HuggingFace nos 132 638 casos do corpus (3 665 221 tokens). O corpus cresceu 5 casos desde a
corrida do 3.1 porque entretanto a documentação mudou. `decode(ids) ≠ texto` em 0 casos.

O ficheiro veio de `unsloth/Llama-3.2-1B` e é **byte a byte igual** ao do Llama-3.1 da mesma
fonte: os dois têm o SHA-256 `6b9e4e7f…bbe39537b`. A validação do 3.2 não acrescenta, portanto,
nenhum caso novo ao tokenizer. O que acrescenta é confirmar que o 3.2 usa o mesmo tokenizer do 3.1.

**Limite:** não foi comparado com o ficheiro do repositório `meta-llama`, porque esse repositório
exige aceitar a licença e a API do HuggingFace não mostra os metadados dele. As duas validações,
3.1 e 3.2, dependem por isso de as cópias da `unsloth` serem fiéis ao original.

### Llama-3.3 (2026-12-21)

**Resultado: o mesmo ficheiro já validado.** O `tokenizer.json` de
`unsloth/Llama-3.3-70B-Instruct` tem, segundo a API do HuggingFace (`paths-info`), o SHA-256
`6b9e4e7f…bbe39537b` e 17 209 920 bytes. São exactamente os do ficheiro do 3.1 e do 3.2 validado
acima, por isso não foi descarregado nem corrido de novo. O `unsloth/Llama-3.1-8B-Instruct` tem
também o mesmo hash: as versões Instruct não mudam o tokenizer.

**Limite:** é o mesmo das secções anteriores. Não foi comparado com o ficheiro do repositório
`meta-llama`, que exige aceitar a licença.

As tabelas Unicode regeneram-se com
`ref/bin/python ayize-lang/tools/g2/unicode_tables.py > ayize-lang/crates/ayize-stdlib/src/unicode_tables.rs`.

## Tokenizer SentencePiece do Llama-2 (2026-12-21)

**Resultado: passa.** Com o `tokenizer.model` do Llama-2, o `spm` da Ayize dá os mesmos ids que a
biblioteca `sentencepiece` da Google em todos os casos. O `decode` dos ids de referência também
dá o mesmo texto que o `decode` dela.

| | |
|---|---|
| Referência | sentencepiece 0.2.2 (`encode`, sem BOS/EOS) e, para comparar, tokenizers 0.22.2 com o `tokenizer.json` do mesmo repositório (`add_special_tokens=False`) |
| Tokenizer | `tokenizer.model` do Llama-2 7B: 32 000 *pieces*, BPE com `byte_fallback`. Descarregado de `NousResearch/Llama-2-7b-hf`, uma cópia aberta do repositório `meta-llama`, que exige aceitar a licença. SHA-256 `9e556afd…1818d347`. Não está no repositório (licença Llama 2) |
| Corpus | 37 753 textos, 4 096 039 tokens: os casos difíceis do BPE, 7 próprios do SentencePiece, a varredura Unicode até U+2FFFF, cada *piece* do vocabulário descodificada e cada parágrafo da documentação |
| Resultado vs `sentencepiece` | 37 753 idênticos, 0 diferentes; `decode` diferente em 0 casos |
| Resultado vs HF | 37 751 idênticos; os 2 restantes estão explicados abaixo |

A varredura Unicode põe à prova sobretudo o `byte_fallback`: a maior parte dos pontos de código
não tem *piece* própria e é codificada pelos seus bytes UTF-8, `<0xXX>`.

**Encontrou e corrigiu um erro.** Com o texto vazio, a Ayize devolvia `[29871]`, o `▁` do
prefixo-fantasma sozinho. A `sentencepiece` devolve `[]`, e agora a Ayize também.

**As 2 diferenças face ao HF** são `<s>not a control token</s>` e `<unk>`. O `tokenizers` do HF
converte `<s>`, `</s>` e `<unk>` escritos no texto nos tokens de controlo 1, 2 e 0. A
`sentencepiece` e a Ayize tratam-nos como texto comum. A Ayize segue a referência do formato, e
este comportamento é também o mais seguro para texto de utilizadores.

**O `decode` não é sempre o inverso do `encode`.** Um `▁` (U+2581) escrito no texto volta como
espaço, porque o formato usa esse carácter para representar os espaços. É o que faz a
`sentencepiece`, por isso a comparação é com o `decode` dela e não com o texto original.

**Âmbito:**
- **Sem BOS.** `encode` não acrescenta o `<s>` (id 1); junta-se à mão para o modelo.
- **Versões.** Foram testados o tokenizer do Llama-2 e os do Mistral v0.1 e v0.3. O do
  Llama-1 é o mesmo ficheiro do Llama-2 (ver as secções seguintes). O SHA-256 do ficheiro do
  Llama-2 é o que se conhece do original da Meta, mas não foi comparado com o repositório
  `meta-llama`.

### Reproduzir

```console
$ ref/bin/pip install sentencepiece tokenizers
$ ref/bin/python ayize-lang/tools/g2/spm_reference.py llama2 llama2/ref.json docs/*.md README.md
$ cd ayize-lang && cargo run --release -p ayize-stdlib --example spm_hf_check -- ../llama2 ../llama2/ref.json
```

Saída desta corrida:

```text
37753 cases, 4096039 reference tokens: 37753 identical to sentencepiece, 0 different; decode(ref ids) != sentencepiece decode in 0 (5.28 s)
vs HF tokenizers: 37753 cases, 2 different
SPM vs sentencepiece: PASS
```

### Llama-1 (2026-12-21)

**Resultado: o mesmo ficheiro já validado.** Segundo a API do HuggingFace (`paths-info`), o
`tokenizer.model` de `huggyllama/llama-7b`, `huggyllama/llama-13b` e `huggyllama/llama-65b` tem o
SHA-256 `9e556afd…1818d347` e 499 723 bytes, os mesmos do ficheiro do Llama-2 validado acima.
Uma quarta cópia, `baffo32/decapoda-research-llama-7B-hf`, também tem o mesmo hash. O ficheiro
não foi descarregado nem corrido de novo: os bytes são os mesmos, por isso o resultado também
é.

**Limite:** são cópias de terceiros. A Meta distribuiu os pesos do Llama-1 só a pedido e não há
um repositório oficial com que comparar.

### Mistral v0.1 e v0.3 (2026-12-21)

**Resultado: passa.** Com os `tokenizer.model` do Mistral-7B v0.1 e v0.3, o `spm` da Ayize dá os
mesmos ids e o mesmo `decode` que a `sentencepiece` em todos os casos. Não foi preciso mudar
código.

| | v0.1 | v0.3 |
|---|---|---|
| *Pieces* | 32 000 | 32 768 (acrescenta `[INST]`, `[TOOL_CALLS]`, … como tokens de controlo) |
| SHA-256 do `tokenizer.model` | `dadfd56d…5e134055` | `37f00374…c6ca1f89` |
| Casos (tokens) | 37 768 (4 087 497) | 37 768 (4 087 497) |
| Iguais à `sentencepiece` | todos; `decode` igual em todos | todos; `decode` igual em todos |
| Iguais ao HF | 37 676 (92 diferentes) | 37 674 (94 diferentes) |

Os ficheiros vêm dos repositórios oficiais `mistralai/Mistral-7B-v0.1` e `mistralai/Mistral-7B-v0.3`,
que são abertos e têm licença Apache-2.0. Os SHA-256 coincidem com os que a API do HuggingFace
mostra para esses repositórios. O corpus é o do Llama-2, mais 2 casos com os tokens de controlo
da v0.3.

**As diferenças face ao HF são do `tokenizer.json`, não da Ayize.** O pré-tokenizador dele é um
`Metaspace` com `prepend_scheme: "first"`, que não põe o `▁` inicial quando o texto já começa
por espaço ou por `▁`. A `sentencepiece` põe-no sempre, e a Ayize segue-a. Por exemplo, `" "`
dá `[259]` (`▁▁`) na `sentencepiece` e `[28705]` (`▁`) no HF. Isto explica 87 casos em cada
versão. Os restantes (5 na v0.1, 7 na v0.3) são, como no Llama-2, tokens de controlo escritos no
texto, que o HF reconhece e a `sentencepiece` não. O `tokenizer.json` do Llama-2 junta o prefixo
com um `normalizer`, e por isso não tem esta diferença.

### Reproduzir (Mistral)

```console
$ ref/bin/python ayize-lang/tools/g2/spm_reference.py mistral-v0.3 mistral-v0.3/ref.json docs/*.md README.md
$ cd ayize-lang && cargo run --release -p ayize-stdlib --example spm_hf_check -- ../mistral-v0.3 ../mistral-v0.3/ref.json
```

Saída desta corrida (v0.3; a v0.1 é igual, com 92 diferenças face ao HF):

```text
37768 cases, 4087497 reference tokens: 37768 identical to sentencepiece, 0 different; decode(ref ids) != sentencepiece decode in 0 (5.51 s)
vs HF tokenizers: 37768 cases, 94 different
SPM vs sentencepiece: PASS
```
