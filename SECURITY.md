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
  isolada (`dlpack`, `mpi_transport`, uma chamada em `os`). O **backend nativo** (`ayize-rt`,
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
- **Tetos de recurso (anti-DoS):** profundidade de recursão (`MAX_CALL_DEPTH`),
  profundidade de aninhamento em JSON/YAML/TOML, tamanho máximo de corpo HTTP, limites de
  *overflow* e ciclos em B-trees/cadeias. No **regex**: teto de profundidade de grupos
  aninhados (`MAX_REGEX_DEPTH`, contra *stack overflow* na compilação e no motor), teto de
  expansão dos quantificadores `{n,m}` (`MAX_REPEAT`, contra OOM ao desugar) e **orçamento
  de passos** no *backtracker* de capturas (anti-ReDoS — devolve `None`, não bloqueia).
- **Defesa SSRF:** o cliente `http` recusa, por omissão, alvos internos (loopback, redes
  privadas, link-local incl. o IP de metadata da cloud, CGNAT `100.64.0.0/10`, multicast,
  reservados), também quando o IPv4 vem embutido num IPv6 (`::ffff:`, NAT64, 6to4). Os
  sockets crus (`net`) e os drivers SQL **não** passam por esta guarda.
- **HTTP sem injecção nem truncagem:** CR/LF/NUL em método, cabeçalhos ou URL são recusados
  antes de ligar; um corpo mais curto que o `Content-Length` é `Err`. O `http.serve` tem
  timeouts por leitura/pedido e tecto de 8 MiB (é single-thread: não serve tráfego público).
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

- **Auditoria de 2026-12 — itens ainda abertos** (os críticos foram corrigidos):
  - o scheduler `spawn` não é preemptivo: um ciclo sem operações de canal ou uma chamada
    bloqueante (ficheiro/rede/`sleep`) parada numa tarefa pára TODAS as tarefas `spawn`;
    cada `spawn` retém ~24 KB até `main` terminar (servidores de longa duração esgotam memória);
  - anotações de tipo (`fn f(a: int)`, campos de struct) não são verificadas, nem pelo
    `check` nem em runtime;
  - o parser não limita a profundidade de aninhamento (um ficheiro hostil aborta o processo
    por *stack overflow*; o `fmt` e o LSP com bastante menos);
  - não há visibilidade (`pub`) entre módulos, e um tipo homónimo no chamador pode sequestrar
    os métodos de um tipo importado;
  - regex: tempo quadrático em padrões simples e padrões que compilam para GB de memória;
  - JSON aceita chaves duplicadas (a primeira ganha — o contrário do Go/serde) e emite
    caracteres de controlo sem escape; o CSV→Frame converte identificadores (`007`, `+244…`);
  - no AOT, um overflow/divisão por zero/índice inválido não termina o programa no ponto do
    erro: a execução continua até ao fim de `main` (os efeitos de stdlib ficam bloqueados);
  - as correcções no gerador LLVM (`llvm.rs`) não foram compiladas sem LLVM 18; o CI corre
    `clippy-jit`/`jit-equiv` com `continue-on-error`.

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
