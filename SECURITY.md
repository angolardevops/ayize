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

- **`unsafe` confinado:** o interpretador não tem `unsafe`; na stdlib só há FFI deliberada e
  isolada (`dlpack`, `mpi_transport`, uma chamada em `os`; em `signal`, o handler de sinais,
  que só faz `write` num pipe — async-signal-safe; em `net`, um `poll` para o `accept` com
  contexto). Os testes do interpretador levantam sinais com `raise` (só código de teste). O **backend nativo** (`ayize-rt`,
  `ayize-rt-std`, JIT/AOT LLVM) e o backend CUDA são `unsafe` por natureza: aí a segurança de
  memória depende de verificações explícitas (limites de listas no runtime, etc.), não do
  compilador Rust. O caminho por omissão (`ayize run`, interpretador) não usa esse código.
- **Poucas dependências de terceiros:** os parsers de formatos são todos próprios e
  *bounds-checked*; as dependências directas são `rustls` (TLS), `rustls-native-certs`, `clap`,
  `rustyline` e `logos` (~55 crates no grafo do binário por omissão; mais com `jit`/`gpu`/
  `parquet`). O `cargo-deny` corre no CI.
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
- **Fuzzing com cobertura guiada (cargo-fuzz), todas as noites no CI:** além destes testes
  deterministas, os parsers de ficheiro, os de HTTP/1.1 e o lexer+parser de `.az` têm alvos libFuzzer em
  `ayize-lang/fuzz/` (lista e limites em "O que ainda NÃO está coberto", abaixo).
- **Tetos de recurso (anti-DoS):** profundidade de recursão (`MAX_CALL_DEPTH`),
  profundidade de aninhamento em JSON/YAML/TOML, tamanho máximo de corpo HTTP, limites de
  *overflow* e ciclos em B-trees/cadeias. No **regex**: teto de profundidade de grupos
  aninhados (`MAX_REGEX_DEPTH`, contra *stack overflow* na compilação e no motor), teto de
  expansão dos quantificadores `{n,m}` (`MAX_REPEAT`, contra OOM ao desugar), teto do
  programa compilado (`MAX_PROG` = 100 000 instruções) e um **orçamento global de passos**
  por operação no motor de correspondência (Pike VM), que dá `E0588` em vez de bloquear.
- **Defesa SSRF:** o cliente `http` recusa, por omissão, alvos internos (loopback, redes
  privadas, link-local incl. o IP de metadata da cloud, CGNAT `100.64.0.0/10`, multicast,
  reservados), também quando o IPv4 vem embutido num IPv6 (`::ffff:`, NAT64, 6to4). Os
  sockets crus (`net`) e os drivers SQL **não** passam por esta guarda. A única excepção é
  explícita, por pedido e por host: `opts.allow_hosts`. Compara o host do URL (com a porta, se
  dada), não o IP resolvido, e recusa URLs, caminhos e wildcards — uma entrada nunca abre mais
  do que o host que nomeia. As ligações reutilizadas (keep-alive) guardam o IP do par e voltam a
  passar por esta regra a cada pedido: uma ligação interna aberta com `allow_hosts` não serve um
  pedido sem essa excepção.
- **HTTP sem injecção nem truncagem:** CR/LF/NUL em método, cabeçalhos ou URL são recusados
  antes de ligar; um corpo mais curto que o `Content-Length` é `Err`. O `http.serve` dá uma
  tarefa a cada ligação (um cliente lento não pára os outros), com tecto de ligações (`503`),
  timeouts de inactividade e por pedido (anti slow-loris), tectos de cabeçalho (64 KiB) e corpo
  (8 MiB), `Content-Length` contraditório e `Transfer-Encoding` no pedido recusados (anti
  request smuggling), cabeçalhos de resposta validados contra CR/LF, e os erros do handler
  vão para o stderr — nunca para o cliente. Com `opts.tls`, serve HTTPS (rustls, TLS 1.2/1.3):
  o certificado e a chave são validados antes de abrir a porta (incluindo que a chave corresponde
  ao certificado), e o handshake tem prazo (anti slow-loris). Sem mTLS nem rotação a quente.
- **Dependências git:** URLs e refs (incluindo de dependências transitivas e tags do remoto)
  são validados antes de chegar ao `git` (nada começado por `-`, sem `..`, só esquemas
  conhecidos), com `--` antes do URL e os transportes `ext::`/`fd::` desligados.
- **Aritmética verificada:** *overflows* inteiros são `checked_*` (no JIT, viram erro
  `E0521`; nos parsers, `Err`).
- **Cripto:** nunca *hand-rolled* — TLS via `rustls`; HMAC/SHA via implementações
  testadas contra vetores conhecidos (RFC).
- **Escrita SQLite serializada e com constraints** (ver a doc do módulo `sql`): lock em
  `<db>-ayize.lock` entre escritores Ayize (não interopera com o `sqlite3`), recusa WAL/journal
  activo, aplica PRIMARY KEY/UNIQUE/NOT NULL/DEFAULT e devolve `Err` para o que não consegue
  reproduzir (triggers, índices DESC/parciais, CHECK, ...). Temporário criado com `O_EXCL`,
  nome aleatório e modo 0600; modo original, alvo de symlink e cabeçalho preservados.
- **Escrita SQLite durável e atómica:** o *writer* (`sqlite_write`) nunca muta a B-tree
  *in-place*; serializa um ficheiro válido novo e substitui o original com `atomic_write`
  — temporário de nome **único** (pid + contador) + `fsync` do ficheiro **antes** do
  `rename` + `fsync` do diretório. Uma falha de energia/crash deixa ou a versão antiga
  inteira ou a nova inteira (nunca uma BD truncada); escritores concorrentes não colidem.
- **Erros como valores, nunca silêncio:** um erro aponta a causa raiz (pilar); não há
  corrupção silenciosa de dados.

## O que ainda NÃO está coberto (honesto)

- **Auditoria de 2026-12 — limites que ficam** (todos os bugs encontrados foram corrigidos):
  - a computação nativa longa liberta o escalonador acima de 2^21 elementos/MACs: matmul, o
    treino (`gpt.train*`, `llama.train`, `gpt.train_distributed`), `nn.backward`, os operadores
    `+ - * /`, os métodos elemento-a-elemento e reduções de `Tensor`, as funções `nn.*` e o
    `step()` dos optimizers, os métodos de `Frame`/`Column`/`Lazy` e as funções `stats.*`.
    As callbacks `.az` (`Column.map(fn)`, `map`/`filter`/`reduce`/`sort_by`) correm no token
    mas cedem a vez a cada 1024 chamadas, como os laços (conformance 51). Para o resto há uma
    regra geral (`conc::native`, conformance 52): toda a função de módulo, método O(n) de
    lista/string/conjunto/mapa ou método de um objecto de dados sobre ≥ 2^21 elementos/bytes
    sai do token, desde que nada nos argumentos possa chamar `.az` ou o escalonador (funções,
    canais, `struct`s, módulos, objectos que não sejam só dados). Fora do token, ceder é no-op e
    uma operação de canal dá E0500 explícito em vez de partir o protocolo. O que ainda segura o
    token: uma operação nativa LONGA com argumentos PEQUENOS fora dos casos tratados (o
    `generate`/`chat` dos modelos já está), e as que recebem um objecto que não seja só dados;
  - a verificação de tipos em runtime percorre os elementos de `[T]`/`set<T>` e verifica os tipos
    da stdlib, mas `map`, tuplos e `Result<…>` só a forma exterior (o parser descarta os
    argumentos genéricos), e `chan<T>` só que é um canal;
  - a privacidade entre módulos é por nome, como as maiúsculas do Go: `m._x` de fora dá E0557;
    não há palavra-chave `pub`, por desenho;
  - CUDA: com `AYIZE_REQUIRE_CUDA` definido, uma GPU que não inicializa ainda pára o processo no
    arranque (o modo estrito pede-o); o contexto primário não é libertado nesse caminho;
  - o escritor SQLite reescreve a BD em cada chamada a `sqlite_exec` (usa `sqlite_exec_many`
    para cargas em massa), e não interopera com os locks do `sqlite3`;
  - reatribuir um `let` sem `mut` é o erro E0434 da análise estática (era o aviso W0017), mas
    essa análise ainda não corre no REPL, em `ayize test` nem em módulos importados: aí a
    atribuição continua a correr. O interpretador não guarda a mutabilidade das ligações.

- **GPU (auditoria 2026-12):** os erros do device (forma inválida, memória da GPU esgotada,
  kernel, driver, device perdido) são `Err` (E0562/E0589), nunca pânico, em CUDA e wgpu. Um erro
  fatal do driver envenena o device: daí em diante toda a operação falha com um E0589 que cita a
  causa original, sem voltar a tocar no driver. Os caminhos CUDA só correm no job self-hosted.
- **Canais:** o handle tem contagem de referências; um id só é reutilizado quando já não existe
  nenhum handle para ele, por isso nenhum handle antigo fala com um canal novo.

- **Backend nativo (auditoria 2026-12):** um overflow, divisão por zero ou índice inválido
  PÁRA o código compilado no ponto do erro, como o interpretador: o binário AOT aborta logo
  (exit 1, com o mesmo código E0501/E0502/E0521 do interpretador) e, no JIT, cada função
  regressa até `main`, que re-executa no interpretador (sem
  efeitos prévios) ou reporta. Nada do que viria depois corre — nem um `print`. As verificações custam ~6% num ciclo aritmético
  com índices (medido em Apple M5 Pro). As contagens das colectivas MPI são verificadas (um
  buffer acima de 2^31 elementos é erro, não truncagem). O AOT só liga uma biblioteca de runtime com o
  carimbo de ABI da versão compilada; o objecto intermédio é um temporário privado (0700,
  `O_EXCL`); em Linux o binário é PIE com `relro`, `now` e `noexecstack`; o linker é `$CC` ou
  `cc`, sem cadeia de alternativas.

- **Fuzzing com cobertura guiada — o que cobre e o que não cobre:** há alvos cargo-fuzz
  (libFuzzer + AddressSanitizer, em `ayize-lang/fuzz/`) para JSON (incl. `repair`), TOML,
  YAML, CSV, GGUF, ONNX (`parse` + `run`), safetensors, checkpoints (`load_state` e os
  conversores HF Llama/GPT-2), o lexer+parser de `.az`, SentencePiece, BPE (`tokenizer.json`),
  o leitor SQLite, o `bytes.reader` e o HTTP/1.1 (pedidos no servidor; respostas, `chunked` e SSE no cliente). O
  workflow `fuzz.yml` corre cada alvo **15 min por noite** (e 60 s num
  PR que mexa nos parsers), com o corpus guardado entre noites. Isto é fuzzing **periódico e
  com tempo limitado**, não uma campanha contínua (sem OSS-Fuzz/ClusterFuzz, sem
  máquinas dedicadas): erros raros que precisam de muitas horas de CPU podem ainda não ter
  aparecido. A montagem (2026-12, ~6 min por alvo) encontrou dois bugs que os testes
  deterministas não apanhavam, ambos corrigidos com teste de regressão: (1) o leitor SQLite
  alocava o tamanho de payload declarado no ficheiro (≈5×10¹⁸ bytes → *abort*, que o
  `catch_unwind` não apanha); (2) o conversor HF Llama indexava fora dos limites quando a
  largura do `q_proj`/`k_proj` não era `n_heads·head_dim` (pânico), e com `head_dim` ímpar
  deixava colunas a zero em silêncio. Os alvos HTTP apanharam outros dois, em segundos: um evento
  SSE de várias linhas partia-se se a leitura acabasse a meio dele, e um pedido com o cabeçalho no
  limite era aceite ou recusado conforme o corte das leituras. **Fora** dos alvos:
  o resto do pipeline de `.az` (sema, typeck, interpretador — só lexer e parser são
  fuzzados), os outros protocolos de rede (TLS, Postgres/MySQL), regex, imagem, Arrow/Parquet.
  O fuzzer só detecta pânico, *abort*, erro de memória, *timeout* (>10 s) e OOM (>2 GiB);
  um resultado errado mas sem crash só é apanhado nas propriedades de *round-trip*
  verificadas (JSON, CSV, safetensors, HTTP). Também não há auditoria de segurança formal.
- **Regex e *hangs* (não-pânicos):** o motor é uma Pike VM (simulação de Thompson numa
  só passagem, a que `find`, `captures`, `find_all`, `replace_all` e `split` partilham) —
  **sem** *backtracking*, por isso sem ReDoS exponencial; os caps de profundidade,
  repetição e tamanho do programa travam OOM e *stack overflow* na compilação. Cada
  operação tem ainda um **orçamento global de passos**: `16 × (len(texto) + 1) ×
  len(programa)`, com um piso de 10⁷ passos. Uma só passagem nunca o esgota; o que ele
  trava é o caso **quadrático** das operações que repetem a procura (`find_all`,
  `replace_all`, `split` com, p.ex., `.*b|a` sobre `"aaaa…"`, em que cada procura varre o
  texto até ao fim). Esgotado, a operação falha com o erro de runtime `E0588` — nunca um
  resultado truncado em silêncio. Limites que ficam: (a) o orçamento é **proporcional**,
  não absoluto: garante trabalho linear no texto por operação, mas `texto × padrão`
  continua a ser o custo de uma passagem, e um padrão perto do teto de 100 000
  instruções sobre um texto de vários MiB ainda demora; não há limite de **tempo** de
  relógio. Para padrões não-confiáveis num servidor, limite também o tamanho do texto.
  (b) `E0588` é um erro de runtime (termina a tarefa), não um `Result` que o programa
  `.az` possa tratar. (c) `catch_unwind` **não apanha hangs**, por isso o *fuzz* de regex
  usa padrões e textos deliberadamente pequenos.
- **Sandbox de capacidades:** `os.exec`/`fs`/`net` dão acesso ao sistema; um programa
  `.az` confiável tem o poder do utilizador que o corre. Não há ainda um modo *sandbox*
  que restrinja capacidades por política.
- **Isolamento entre tarefas:** o modelo de concorrência é cooperativo; não há
  isolamento de memória entre goroutines (partilham o interpretador).

## Roteiro de hardening (planeado)

1. *Fuzzing* com cobertura guiada: **feito** para os parsers de ficheiro, o HTTP/1.1 e o lexer+parser
   de `.az` (cargo-fuzz, nightly no CI — ver acima). Falta: alvos para os outros protocolos de
   rede (Postgres/MySQL), regex, sema/typeck/interpretador de `.az`, e uma campanha
   contínua de verdade (p.ex. OSS-Fuzz) em vez de 15 min por alvo e por noite.
2. Auditoria de **cobertura de testes por builtin** (cada módulo: caminho feliz + erros +
   limites + segurança).
3. Painel `ayize-code-review` focado em segurança (perspetiva Graydon) a cada release.
4. Modo *sandbox* opcional (negar `os/fs/net` por política).

## Reportar uma vulnerabilidade

Abrir um *issue* privado / contactar os mantenedores (`angolardevops`). Não divulgar
publicamente antes de uma correção. Cada correção de segurança leva um teste de
regressão.
