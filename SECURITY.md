# Política e postura de segurança da Ayize

> **Honestidade primeiro:** nenhum software pode *garantir* estar "à prova de
> exploits/malware". O que se garante é uma postura de **defesa em profundidade**,
> **auditável** e **testada** — e a redução contínua da superfície de ataque. Este
> documento descreve o estado real e como reportar problemas.

## Modelo de ameaça

A Ayize executa código `.az` e **lê input não-confiável**: ficheiros de modelos
(safetensors/GGUF/ONNX/SQLite), `tokenizer.json`/`tokenizer.model`, JSON/YAML/TOML/CSV,
respostas HTTP, e dados de rede. Cada um destes é uma superfície de ataque (ficheiro
malicioso → pânico/leitura fora-de-limites/DoS).

## Mitigações em vigor

- **Sem `unsafe`** em todo o interpretador e stdlib, exceto FFI deliberada e isolada
  (`dlpack`, uma chamada em `os`). Sem `unsafe` ⇒ sem classes inteiras de bugs de memória.
- **Sem dependências de terceiros** além do `rustls` (TLS), reduzindo o risco de
  *supply-chain*. Os parsers de formatos são todos próprios e *bounds-checked*.
- **Parsing defensivo:** todos os parsers de formato (binários e de texto) usam acessos
  verificados e devolvem `Err` — **nunca `panic`** com input corrompido. Cada um tem um
  teste de *fuzz* determinista (PRNG semeado, sem deps, sem entropia do sistema) que
  alimenta 4 famílias de input — bytes/strings aleatórios (comprimento incl. 0),
  truncagens, *bit-flips* e malformados-estruturais (magic/header válido mas
  contagens/offsets/shapes absurdos) — sob `catch_unwind`, exigindo **zero pânicos**:
  - **SQLite** (3000+ ficheiros corrompidos → zero pânicos).
  - **GGUF** (cabeçalho + leitura de tensores, incl. dequant dos quants/K-quants).
  - **ONNX** (protobuf + **execução** do grafo: a fuzzing cobre `parse` *e* `run`).
  - **safetensors** (header JSON + offsets dos tensores).
  - **SentencePiece** (`tokenizer.model`, protobuf) e **BPE byte-level**
    (`tokenizer.json`, HuggingFace) — corrompendo as *fixtures* reais.
  - **JSON** (parse + `repair` de saída de LLM).
  - **regex** (compilação + correspondência) e os tokenizers internos (minbpe/char).
- **Tetos de recurso (anti-DoS):** profundidade de recursão (`MAX_CALL_DEPTH`),
  profundidade de aninhamento em JSON/YAML/TOML, tamanho máximo de corpo HTTP, limites de
  *overflow* e ciclos em B-trees/cadeias. No **regex**: teto de profundidade de grupos
  aninhados (`MAX_REGEX_DEPTH`, contra *stack overflow* na compilação e no motor), teto de
  expansão dos quantificadores `{n,m}` (`MAX_REPEAT`, contra OOM ao desugar) e **orçamento
  de passos** no *backtracker* de capturas (anti-ReDoS — devolve `None`, não bloqueia).
- **Defesa SSRF:** o cliente `http` recusa, por omissão, alvos internos (loopback, redes
  privadas, link-local incl. o IP de metadata da cloud).
- **Aritmética verificada:** *overflows* inteiros são `checked_*` (no JIT, viram erro
  `E0521`; nos parsers, `Err`).
- **Cripto:** nunca *hand-rolled* — TLS via `rustls`; HMAC/SHA via implementações
  testadas contra vetores conhecidos (RFC).
- **Escrita SQLite durável e atómica:** o *writer* (`sqlite_write`) nunca muta a B-tree
  *in-place*; serializa um ficheiro válido novo e substitui o original com `atomic_write`
  — temporário de nome **único** (pid + contador) + `fsync` do ficheiro **antes** do
  `rename` + `fsync` do diretório. Uma falha de energia/crash deixa ou a versão antiga
  inteira ou a nova inteira (nunca uma BD truncada); escritores concorrentes não colidem.
- **Erros como valores, nunca silêncio:** um erro aponta a causa raiz (pilar); não há
  corrupção silenciosa de dados.

## O que ainda NÃO está coberto (honesto)

- **Fuzzing contínuo em CI / com cobertura guiada:** os testes de *fuzz* dos parsers são
  deterministas e **bounded** (poucos milhares de iterações, inputs pequenos, para o
  `cargo test` ficar rápido) — não substituem uma campanha contínua estilo
  cargo-fuzz/AFL com *coverage feedback* nem uma auditoria de segurança formal. É um
  esforço em curso (ver AEP de hardening planeado).
- **Regex e *hangs* (não-pânicos):** o motor principal de correspondência é baseado em
  conjuntos (estilo Thompson) — **sem** *backtracking* catastrófico — e a captura de
  grupos tem orçamento de passos; os caps de profundidade/repetição travam OOM e
  *stack overflow*. Mas: (a) `catch_unwind` **não apanha hangs**, por isso o *fuzz* de
  regex usa padrões e textos deliberadamente pequenos; (b) com padrão e texto ambos
  grandes, a simulação de conjuntos é polinomial (não exponencial) mas pode ainda ser
  pesada — não há, hoje, um limite de tempo/passos global no motor de conjuntos. Cabe ao
  chamador não compilar padrões não-confiáveis contra textos enormes.
- **Sandbox de capacidades:** `os.exec`/`fs`/`net` dão acesso ao sistema; um programa
  `.az` confiável tem o poder do utilizador que o corre. Não há ainda um modo *sandbox*
  que restrinja capacidades por política.
- **Isolamento entre tarefas:** o modelo de concorrência é cooperativo; não há
  isolamento de memória entre goroutines (partilham o interpretador).

## Roteiro de hardening (planeado)

1. *Fuzzing* sistemático de **todos** os parsers de formato (cargo-fuzz/AFL-style), em CI.
2. Auditoria de **cobertura de testes por builtin** (cada módulo: caminho feliz + erros +
   limites + segurança).
3. Painel `ayize-code-review` focado em segurança (perspetiva Graydon) a cada release.
4. Modo *sandbox* opcional (negar `os/fs/net` por política).

## Reportar uma vulnerabilidade

Abrir um *issue* privado / contactar os mantenedores (`angolardevops`). Não divulgar
publicamente antes de uma correção. Cada correção de segurança leva um teste de
regressão.
