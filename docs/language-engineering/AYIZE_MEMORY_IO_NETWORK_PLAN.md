# Plano de implementação: memória segura, uso de memória, I/O e rede — com provas ao vivo

> **Estado:** proposta para aprovação. **Data:** 2026-12-21. **Commit base:** `bf392ab`.
> **Pedido:** *"o melhor do Rust e do Go, principalmente a gestão de memória segura do Rust e
> optimização no uso de memória, I/O e rede, a performar melhor que Go e Rust, com provas ao
> vivo."*
> **Decisões formais:** [LE-003 (adenda)](adr/LE-003-modelo-de-memoria.md),
> [LE-019](adr/LE-019-runtime-de-rede.md), [LE-020](adr/LE-020-provas-publicas-de-desempenho.md),
> [LE-021](adr/LE-021-tipo-bytes.md). Integra-se no [roadmap](AYIZE_IMPLEMENTATION_ROADMAP.md),
> substituindo o detalhe das Fases 2a, 3 (parte de rede), 4 (rede) e 7 (provas).

## 0. Tradução do pedido em afirmações verificáveis

"Melhor do que Go e Rust" não é uma afirmação testável. Este plano persegue afirmações
**concretas por workload**. Cada uma só é publicada quando passar a regra estatística da §5
num registo de afirmações verificado pela CI ([LE-020](adr/LE-020-provas-publicas-de-desempenho.md)).

| # | Afirmação-alvo | Contra quem | Plausibilidade (honesta) |
|---|---|---|---|
| A1 | Mesmas garantias de memória que o *safe Rust* em código `.az`: sem use-after-free, double-free, acesso fora dos limites nem data races. **Mais** duas que o Rust não dá: sem fugas por ciclos e overflow verificado em release | Rust, Go | **Alta.** Já se cumpre em parte. Falta o colector de ciclos e o RAII de handles |
| A2 | Pico de RSS de um programa `.az` compilado (AOT) ≤ 1,2 × o do Rust e < o do Go no mesmo algoritmo | Rust, Go | **Alta** para o AOT (hoje 1,5 MiB = Rust). Para o interpretador, não: a base é 18 MiB |
| A3 | Servidor HTTP `.az` idiomático com mais req/s e menor p99 do que o `net/http` do Go, com keep-alive e 256 ligações | Go | **Média.** Exige ligações geridas pelo runtime em Rust, multi-core e um handler rápido (AOT). Plausível porque não há GC nem goroutine por ligação |
| A4 | Memória por ligação inactiva < Go | Go | **Média-alta.** Uma máquina de estados em Rust por ligação, contra pilha de goroutine + bufio do Go |
| A5 | Servidor HTTP `.az` ≥ 90 % do throughput de `hyper` + `tokio` | Rust | **Média.** O runtime da Ayize **é** Rust: pode igualar, dificilmente superar o melhor Rust de forma geral |
| A6 | Servidor HTTP `.az` melhor do que um servidor idiomático **só com a std** do Rust (thread por ligação) | Rust std | **Alta** a partir da Fase N1 |
| A7 | I/O de ficheiros em streaming com débito ≥ 95 % do `std::io` do Rust e ≥ ao `bufio`/`os` do Go | Rust, Go | **Alta.** O trabalho é feito em Rust; falta a API de streaming |

**O que este plano não promete:** que a Ayize supere o melhor Rust (tokio/hyper, io_uring
afinado) em geral. Seria fisicamente estranho: um runtime escrito em Rust que supera "Rust"
está, na verdade, a comparar arquitecturas, não linguagens. Quando uma prova da Ayize ganhar a
Rust, o relatório diz contra **que** Rust (std, tokio, hyper) e porquê.

## 1. Linha de base (medida hoje)

### 1.1 Memória

| Medição | Valor | Fonte |
|---|---|---|
| RSS base do interpretador | 17,8 MiB (Rust 1,6; Go 4,2) | [resultados](AYIZE_BENCHMARK_RESULTS.md) |
| RSS do AOT (`fib`, `loop`) | 1,5–1,6 MiB (= Rust) | idem |
| Fuga por closure `let` num laço | ≈ 1,1 KB/iteração | [memória](evidence/audit-memory.md) |
| **`bytes` de 8 MiB** (`s.bytes()`) | **RSS 484 MiB → ≈ 54 B de memória por byte**: cada byte é um `Value` numa `list` | medido nesta sessão: `/usr/bin/time -l ayize run b.az` (string de 2²³ bytes → `.bytes()`) |
| `collections` (200k mapa + sort) | 88,6 MiB (Rust 26,2; Go 26,4) | resultados |

### 1.2 I/O

API só de ficheiro inteiro: `read_to_string`, `read_bytes`, `write`, `append`, `read_lines`
(`ayize-stdlib/src/io.rs:10-135`). Não há handles, leitura por blocos, `seek` nem streaming.

### 1.3 Rede

O `http.serve` aceita **uma ligação de cada vez** num único thread, lê um pedido, chama o
handler `.az`, responde e fecha. Não há keep-alive. O corpo é `String` (conversão UTF-8 com
perda) (`ayize-interp/src/modules.rs:3065-3100`).

Medição de "hello": 3 rondas × 5 s por célula, ordem dos servidores rotativa e pausa de 35 s
entre servidores (para o `TIME_WAIT`), gerador de carga em Go
([`benchmarks/net/`](benchmarks/net/), JSON em
[`results/2026-12-21-m5pro-net-3rounds.jsonl`](benchmarks/results/2026-12-21-m5pro-net-3rounds.jsonl)).
Mediana de req/s, com [mín–máx] das rondas:

| Modo | Ayize `http.serve` | Go `net/http` | Rust std (thread/ligação) |
|---|---:|---:|---:|
| close, c=1 | 9 752 [8 359–14 374] | 8 362 [7 944–12 799] | 8 441 [7 847–14 261] |
| close, c=32 | 25 410 [25 221–29 413]; p99 1,8 ms | 25 148 [23 207–26 963]; p99 3,2 ms | 26 542 [26 512–28 862]; p99 2,6 ms |
| keep-alive, c=32 | 24 937¹ | 114 205 [97 193–115 630]; p99 1,1 ms | 142 238 [137 841–145 181]; p99 0,6 ms |
| keep-alive, c=256 | 26 998¹; p99 69 ms | 159 465 [153 041–164 292]; p99 5,3 ms | 156 614 [151 083–158 383]; p99 4,2 ms |
| RSS do servidor (pico) | 18,5 MiB | 19,0–32,5 MiB | 1,9–8,2 MiB |

¹ A Ayize não suporta keep-alive: fecha cada ligação e o cliente reconecta. As ≈ 390k
"falhas" registadas são essas reutilizações recusadas.

**Lição de método (registada no [LE-020](adr/LE-020-provas-publicas-de-desempenho.md)):** numa
primeira ronda única, sem pausa, a Ayize pareceu ter **2× o débito do Go** no modo `close`
(33k contra 17k req/s). Era um artefacto: o Go corria a seguir à Ayize e herdava milhares de
sockets em `TIME_WAIT` (16 384 portas efémeras, MSL de 15 s). Com ordem rotativa e pausa, os
três empatam. A ronda única está guardada em `results/2026-12-21-m5pro-net.jsonl` como exemplo
do erro.

**Leitura:** com uma ligação nova por pedido, a Ayize **empata** com Go e Rust std: os
intervalos sobrepõem-se e não há vantagem a afirmar. O caminho accept, parse e write já é Rust
e o handler é trivial. O défice real está no keep-alive com várias ligações, o caso dos
serviços: **4,6–6× menos débito** e um p99 13× pior em c=256. É exactamente o que a Fase N1
ataca. O RSS do servidor Ayize (18,5 MiB) já é ≤ ao do Go (19–32,5 MiB); o Rust std fica em
2–8 MiB.

## 2. Memória: segurança do Rust sem borrow checker, uso de memória do Rust

### 2.1 Garantias (A1)

| Garantia | Rust (safe) | Go | Ayize hoje | Ayize alvo | Mecanismo |
|---|---|---|---|---|---|
| Use-after-free | ✅ estático | ✅ GC | ✅ (sem ponteiros; RC) | ✅ | RC preciso |
| Double-free | ✅ | ✅ | ✅ | ✅ | idem + fuzz diferencial interp/AOT |
| Fora dos limites | ✅ (panic) | ✅ (panic) | ✅ **erro-valor** E0502 | ✅ | verificação; eliminação com tipos (opt.) |
| Data races | ✅ `Send`/`Sync` | ❌ (só detector) | ✅ isolamento por cópia | ✅ + verificação estática (T9) | [LE-004](adr/LE-004-ownership-e-referencias.md) |
| Fugas de memória | ❌ (`Rc` com ciclos e `mem::forget` são *safe*) | ✅ GC | ❌ ciclos | ✅ | colector de ciclos (backstop) |
| Recursos externos | ✅ `Drop` | ⚠️ `defer` manual | ❌ sockets | ✅ | RAII em handles + `defer` |
| Overflow inteiro | ⚠️ só em debug | ❌ wrap | ✅ sempre | ✅ | verificação (já existe) |
| Null | ✅ `Option` | ❌ `nil` | ⚠️ `nil` livre | ✅ com tipos (T5) | [tipos](AYIZE_TYPE_SYSTEM_DESIGN.md) |
| Stack overflow | ✅ guard page | ✅ pilha crescível | ⚠️ interp E0522 / ❌ AOT SIGSEGV | ✅ E0522 nos dois | guarda de profundidade |

### 2.2 Mecanismo: RC preciso com inferência de propriedade

Esta secção é a adenda ao [LE-003](adr/LE-003-modelo-de-memoria.md).

O Rust é eficiente em memória porque o compilador sabe quem é o dono e liberta no fim do
âmbito. A Ayize pode obter o mesmo efeito **sem o programador escrever propriedade**, com uma
família de técnicas publicada e já em produção noutras linguagens:

| Técnica | O que faz | Referência | Onde entra |
|---|---|---|---|
| **RC preciso (Perceus)** | O compilador insere `dup`/`drop` exactamente onde os valores morrem. Liberta **na última utilização**, não no fim do âmbito | Reinking, Xie, de Moura, Leijen, *Perceus*, PLDI 2021 (Koka) | AOT (MIR → LLVM) |
| **Inferência de borrowing** | Parâmetros só lidos são tratados como empréstimos: zero `retain`/`release` na chamada | Ullrich & de Moura, *Counting Immutable Beans*, IFL 2019 (Lean 4) | AOT |
| **Reuse analysis (FBIP)** | Quando um valor de refcount 1 morre e se aloca um do mesmo tamanho, a memória é reutilizada no lugar | Perceus / Lean 4 | AOT |
| **Mutação in-place por unicidade** | `xs.push`, `m[k] = v` sem cópia quando o refcount é 1 (é o caso comum) | idem | interp + AOT |
| **Move-on-send** | Enviar para um canal ou `spawn` um valor único **move-o** em vez de o copiar | [LE-004](adr/LE-004-ownership-e-referencias.md) | interp + AOT |
| **Escape analysis** | Valores que não escapam vão para a pilha | — (já existe para structs escalares) | AOT |
| **Colector de ciclos** | Backstop para o que o RC não apanha | Bacon & Rajan 2001 | interp + AOT |
| **Arenas por pedido (internas)** | Alocações temporárias de um pedido HTTP vivem numa arena libertada no fim do pedido | — | runtime de rede |

Porque é que isto aproxima a Ayize do Rust (hipóteses a medir, não factos):

- Libertação na última utilização significa que o pico de RSS fica ≤ ao do Rust com `drop` no
  fim do âmbito para o mesmo algoritmo.
- Não há heap de GC dimensionado com folga, ao contrário do Go com `GOGC=100`, que deixa o heap
  crescer até ≈ 2× o vivo antes de recolher. Daí a expectativa de RSS < Go (A2).
- A inferência de borrowing e o reuse eliminam a maior parte do custo do RC no caminho quente.

**Ownership explícito opcional:** não entra por agora. Se a medição (§5) mostrar que a inferência
deixa cópias evitáveis em buffers de I/O, a única extensão a considerar é `move x` num envio,
para tornar visível a transferência que a inferência já faz. Exigiria AEP.

### 2.3 Representação compacta dos dados (o maior ganho imediato)

| Item | Hoje | Proposta | Ganho esperado |
|---|---|---|---|
| **`bytes`** | `list` de `Value::Int`, ≈ 54 B/byte (medido) | tipo `bytes` próprio: `Rc<[u8]>` + intervalo (fatias sem cópia) ([LE-021](adr/LE-021-tipo-bytes.md)) | **≈ 50×** menos memória em I/O e rede |
| Listas homogéneas de números | `Vec<Value>` | representação especializada `Vec<i64>`/`Vec<f64>` transparente (o `list` mantém a semântica) | a medir (`collections` está a 3,4× do Rust em RSS) |
| `Value` | tamanho não medido | medir `size_of::<Value>()` e reduzir (boxing das variantes grandes) | a medir |
| Strings | `Rc<String>` (dupla indirecção) | `Rc<str>` | 1 alocação a menos por string |

## 3. I/O

| Passo | Conteúdo | Aceitação |
|---|---|---|
| IO1 | `fs.open(path, mode)` → handle com RAII; `read(n) -> bytes`, `write(bytes)`, `seek`, `lines()` em streaming, `copy(src, dst)` | um ficheiro de 10 GB lido com RSS constante; fecho automático testado com `ulimit -n` |
| IO2 | Buffering por omissão (64 KiB), `flush` explícito e no `Drop` | débito ≥ 95 % do `BufReader`/`BufWriter` do Rust (A7) |
| IO3 | Caminhos rápidos: `copy_file_range`/`sendfile` (Linux), `fcopyfile` (macOS) em `fs.copy` e no envio de ficheiros pela rede | cópia de 1 GB vs `cp` |
| IO4 | `mmap` só de leitura para pesos de modelos (safetensors, GGUF) | carregar 7 GB sem duplicar em RSS |
| IO5 | io_uring em Linux atrás de uma feature, com fallback, só se a medição mostrar ganho face ao epoll | A/B no mesmo hardware |

## 4. Rede

### 4.1 Arquitectura proposta ([LE-019](adr/LE-019-runtime-de-rede.md))

```
              SO_REUSEPORT: um listener por núcleo
 ┌──────────── worker 0 ────────────┐   ┌──── worker N ────┐
 │ event loop (kqueue/epoll)        │   │       …          │
 │  ligações = máquinas de estado   │   │                  │
 │  em Rust (sem tarefa por ligação)│   │                  │
 │  parser HTTP/1.1 sem cópia →     │   │                  │
 │  pedido (bytes) ─► handler .az   │   │                  │
 │  num interpretador por worker    │   │                  │
 │  (ou função AOT) ─► resposta     │   │                  │
 │  arena por pedido                │   │                  │
 └──────────────────────────────────┘   └──────────────────┘
```

- **As ligações não são tarefas `.az`.** O runtime (Rust) mantém o estado de cada ligação. O
  código `.az` só corre quando um pedido está completo. É isto que permite menos memória por
  ligação do que o Go (A4) e não depende do escalonador M:N geral.
- **Um interpretador por worker**, sem partilha: o mecanismo já existe no `parallel.map`, que
  cria um interpretador por worker com snapshot `SendValue`. O isolamento mantém-se: o handler
  não partilha estado mutável entre workers, e o estado partilhado passa por canais ou pela
  stdlib.
- **Handler AOT:** com o AOT distribuível (Fase 2b), `http.serve` aceita um handler compilado.
  É o caminho para competir com o `net/http` em lógica não trivial.
- **Keep-alive e pipelining** HTTP/1.1, limites (tamanho, *slow-loris*) mantidos do código
  actual, `Date` em cache, respostas escritas com `writev`.
- **TLS:** rustls (já em uso no cliente).
- **HTTP/2:** DEFER, com critério de procura.
- **API compatível:** `http.serve(addr, handler)` mantém a assinatura, com `workers:` e
  `max_conns:` como argumentos nomeados.

### 4.2 Passos

| Passo | Conteúdo | Depende de | Aceitação |
|---|---|---|---|
| N0 | Linha de base com 3+ rondas e ordem rotativa (feito nesta sessão, §1.3) | — | ✅ |
| N1 | Event loop por núcleo + keep-alive + interpretador por worker | RAII de handles (M2), `bytes` (M1) | keep-alive c=256 ≥ Go `net/http` no mesmo hardware (A3 parcial) |
| N2 | Parser sem cópia sobre `bytes`; arena por pedido | M1 | alocações por pedido medidas ≤ Go |
| N3 | Handler AOT | Fase 2b | handler com JSON: ≥ Go (A3) |
| N4 | TLS no servidor (rustls) | N1 | HTTPS c=256 vs Go `crypto/tls` |
| N5 | Cliente HTTP com pool de ligações e keep-alive | N1 | — |
| N6 | io_uring (Linux) atrás de feature | N1 | A/B contra epoll |
| N7 | TCP/UDP de baixo nível no mesmo event loop (`net.listen` assíncrono para tarefas `.az`) | Fase 3 (M:N) | eco TCP 10k ligações |

## 5. Provas ao vivo ([LE-020](adr/LE-020-provas-publicas-de-desempenho.md))

"Ao vivo" quer dizer três coisas, todas automáticas:

1. **Qualquer pessoa reproduz na sua máquina**, com um comando:
   ```console
   $ ayize bench compare --suite net,mem,cpu --against go,rust --out resultado.json
   ```
   O comando compila as referências Go e Rust a partir das fontes do repositório (versões e
   lockfiles fixados), corre a suite com as regras abaixo e imprime a tabela com os intervalos
   de confiança. Se faltar Go ou Rust, diz exactamente o que instalar (`ayize doctor`).
2. **Painel público por release.** Os JSON brutos, o commit, o hardware e as versões dos
   compiladores são publicados numa página estática gerada pela CI. Não há números sem dados
   brutos ao lado (regra do ADR-0010).
3. **Registo de afirmações verificado pela CI** (`docs/claims.toml`): cada afirmação pública
   (por exemplo "A3: HTTP keep-alive c=256 > Go net/http") aponta para um benchmark e um
   limiar. **Se a afirmação deixar de se verificar, a CI falha** e a afirmação tem de sair da
   documentação. No arranque, as medições são manuais no M5 Pro antes de cada release e a CI
   valida os JSON versionados ([ajuste aceite no LE-020](adr/LE-020-provas-publicas-de-desempenho.md#ajuste-aceite-runners-dedicados-adiados)). É o invariante 5 (doc honesta) aplicado
   ao desempenho.

**Regras estatísticas** (mínimas):

- ≥ 10 rondas;
- ordem rotativa;
- pausa para o `TIME_WAIT` (35 s no macOS, medido: MSL de 15 s);
- aquecimento;
- mediana + intervalo de confiança de 95 % por bootstrap;
- "X é melhor do que Y" só quando o limite inferior do IC de X está acima do limite superior
  do IC de Y.

**Hardware:** um runner Linux x86_64 dedicado e um macOS ARM64 dedicado, nunca os runners
partilhados do GitHub.

**Concorrentes fixados e honestos:**

| Workload | Go | Rust |
|---|---|---|
| HTTP | `net/http` (std) | std (thread por ligação) **e** `hyper` + `tokio` (o tecto) |
| TCP eco | `net` | std **e** `tokio` |
| Ficheiros | `bufio` + `os` | `std::io::Buf*` |
| Memória | o mesmo algoritmo | o mesmo algoritmo |

O gerador de carga é o mesmo para todos. O `wrk` ou o `oha` entram quando estiverem
disponíveis no runner, e o gerador em Go (já escrito) serve de verificação cruzada.

## 6. Sequência e esforço

Estimativas em semanas-pessoa (sp), ordem de grandeza.

| Ordem | Trilho | Conteúdo | sp | Prova associada |
|---|---|---|---|---|
| 1 | P1 | Runner de provas (`bench compare` + rondas + IC) e validação do `claims.toml` na CI; hardware dedicado adiado (LE-020) | 2–3 | todas |
| 2 | M0 | B1/B3/B5/B6 (Fase 0.5): guarda de pilha AOT, fronteira de pânico no AOT, fecho de sockets | 2–3 | A1 |
| 3 | M1 | Tipo `bytes` ([LE-021](adr/LE-021-tipo-bytes.md)) + `Rc<str>` + medição de `size_of::<Value>()` | 2–4 | A2, A7 |
| 4 | M2 | Colector de ciclos (P-MEM-1) + RAII de handles | 4–8 | A1 |
| 5 | IO1–IO2 | Handles de ficheiro em streaming | 2–3 | A7 |
| 6 | N1–N2 | Runtime de rede por núcleo, keep-alive, parser sem cópia | 5–9 | A3, A4, A6 |
| 7 | P2–P3 | Painel público + `claims.toml` na CI | 2–3 | — |
| 8 | M3 | RC preciso com inferência de borrowing e reuse no AOT | 6–10 | A2 |
| 9 | N3–N4 | Handler AOT + TLS no servidor | 3–6 | A3, A5 |
| 10 | M4 | Mutação in-place por unicidade + move-on-send | 3–5 | A2 |
| 11 | IO3–IO5, N5–N7 | Caminhos rápidos, cliente com pool, io_uring, TCP assíncrono | 6–10 | A5, A7 |
| | | **Total** | **37–65 sp** | |

As provas (P1) vêm **primeiro**. Sem elas, nenhuma das fases seguintes consegue demonstrar que
melhorou alguma coisa.

## 7. Riscos

| Risco | Mitigação |
|---|---|
| Um interpretador por worker multiplica a memória base (≈ 18 MiB × núcleos) | Medir; partilhar o AST imutável entre workers (`Arc`) e só duplicar o estado mutável; o handler AOT elimina o problema |
| O handler `.az` interpretado domina o custo e impede A3 | N3 (AOT) é a resposta; até lá, publicar só o modo "hello" com a ressalva |
| O RC preciso no AOT introduz bugs de memória | Fuzz diferencial interp ↔ AOT + `live_count` = 0 no fim de cada teste + ASan na CI para o `ayize-rt` |
| Afirmações A3/A5 não se verificarem | O registo de afirmações impede a sua publicação; o plano reporta o resultado tal como é |
| macOS e Linux com resultados diferentes | Afirmações por plataforma; nenhuma afirmação "geral" |
