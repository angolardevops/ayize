# LE-019 — Runtime de rede: ligações geridas pelo runtime, um event loop por núcleo

- **Estado:** Aceite com nota (2026-12-21, pelo mantenedor): ver [Passo intermédio](#passo-intermédio-opção-a-em-curso)
- **Data:** 2026-12-21
- **Revisores:** Pike (dono), Graydon, McKinney
- **Relacionados:** [LE-005](LE-005-modelo-de-concorrencia.md), [LE-006](LE-006-runtime-e-scheduler.md), [LE-021](LE-021-tipo-bytes.md), [LE-020](LE-020-provas-publicas-de-desempenho.md), [plano](../AYIZE_MEMORY_IO_NETWORK_PLAN.md)

## Contexto

`http.serve` (`ayize-interp/src/modules.rs:3065-3100`) aceita uma ligação de cada vez, sem
keep-alive, num único thread. O corpo do pedido é uma `String` lossy. As tarefas `spawn` custam
uma OS-thread cada, com 1 GiB de pilha virtual, e o escalonador é O(n²) com tarefas vivas
([concorrência](../evidence/audit-concurrency.md)).

## Problema

Servir modelos é parte da identidade (ADR-0001: *"escrever, treinar, afinar e **servir**"*).
Com keep-alive e 32–256 ligações, o servidor actual não serve. Uma tarefa `.az` por ligação, à
maneira do Go, não escala com o runtime actual nem com o proposto (alvo de ≤ 64 KiB por tarefa,
[LE-005](LE-005-modelo-de-concorrencia.md); o Go fica em poucos KiB).

## Alternativas

| Opção | Memória por ligação | Débito | Dependências | Avaliação |
|---|---|---|---|---|
| A. Tarefa `.az` por ligação sobre o M:N | ≥ pilha da tarefa | limitado pelo interpretador em cada read/write | M:N (Fase 3) | Rejeitada como caminho principal; fica para TCP genérico (N7) |
| B. Thread por ligação (como o servidor Rust std da linha de base) | pilha de OS-thread | bom até centenas de ligações | nenhuma | Rejeitada: não escala para 10k+ |
| **C. Ligações como máquinas de estado em Rust, um event loop por núcleo (`SO_REUSEPORT`), handler `.az` por pedido num interpretador por worker** | buffer + estado (KiB) | limitado pelo handler | um reactor (kqueue/epoll; `mio` ou equivalente, sujeito ao `cargo-deny`) | **Escolhida** |
| D. Embeber hyper + tokio | baixa | muito alto | tokio, hyper (grandes) | Alternativa a medir no protótipo: se o parser e o event loop próprios ficarem < 90 % do hyper, adoptar hyper |

## Evidências

- Com uma ligação nova por pedido, a Ayize empata com Go e Rust std: c=32, mediana 25,4k vs
  25,1k vs 26,5k req/s, intervalos sobrepostos, 3 rondas
  ([plano §1.3](../AYIZE_MEMORY_IO_NETWORK_PLAN.md)).
- Com keep-alive em c=256: Go 159,5k e Rust std 156,6k req/s; a Ayize (sem keep-alive) fica
  em 27,0k, com p99 de 69 ms contra 5,3 ms no Go.
- O `parallel.map` já cria um interpretador por worker com snapshot `SendValue`
  (`parallel.rs:149-178`): o mecanismo de isolamento por worker existe.

## Trade-offs

- **Ganha:** memória por ligação independente das tarefas; multi-core sem tocar no modelo de
  concorrência da linguagem; isolamento preservado (não há estado mutável partilhado entre
  workers).
- **Perde:** o handler não pode guardar estado mutável global partilhado entre pedidos de
  workers diferentes; esse estado passa por canais, `queue` ou stdlib (cache, sql). É preciso
  documentá-lo. A memória base cresce com o número de workers (interpretador por worker).

## Decisão

Adoptar C. Manter a assinatura `http.serve(addr, handler)`, com argumentos nomeados `workers:`
(por omissão o número de núcleos), `max_conns:` e `keep_alive:`. Manter os limites anti-abuso
actuais. Com `workers: 1`, o comportamento é determinista para testes.

## Passo intermédio: opção A em curso

Decidido pelo mantenedor ao aceitar. A branch `feat/http-serve-concorrente`, de outra sessão e
ainda por commitar na data desta decisão, implementa keep-alive com **uma tarefa do escalonador
por ligação**: a opção A, sobre OS-threads, com um limite de ligações (503 acima dele) e até 1000
pedidos por ligação.

- **Entra como passo intermédio.** Resolve já o défice medido de keep-alive e o bloqueio do
  servidor inteiro por um cliente lento.
- **A opção C substitui-a** quando o reactor existir, **sem mudar a API `.az`** (`http.serve`
  com opções) nem a regra de semântica: o estado partilhado entre pedidos passa por canais e
  não por globais. Esta regra é comum a A e C e é a que exige AEP e entrada na doc.
- **Antes do merge da branch:** medi-la com `benchmarks/net/run_net.sh` (keep-alive com c=32 e
  c=256, e RSS do servidor) e registar o resultado aqui. Fica assim conhecido até onde a opção A
  chega e a base contra a qual a C se compara.

**Medição (2026-12-22, depois do merge da #494).** Medido com `ayize bench compare --suite net`,
o runner do LE-020, que substitui o `run_net.sh`: 10 rondas e IC de 95 %, com a 0.52.0.
- **Débito:** com keep-alive, ≈ 62 000 req/s com c=32 e ≈ 58 000 req/s com c=256, contra
  ≈ 27 000 req/s antes, sem keep-alive. Com a máquina calma, chegou a ≈ 72 700 com c=32.
- **Contra as referências:** ≈ 0,4–0,6× do Go `net/http`, e ≈ 0,4× do Rust std.
- **Memória do servidor:** ≈ 18 MiB e ≈ 28 MiB, contra ≈ 25 MiB e ≈ 32 MiB no Go.
- **Variabilidade:** o IC com c=256 é largo. A causa são as duas trocas de token por pedido,
  sensíveis à carga da máquina; escrever sem largar o token deu +32–35 % numa experiência.

**Depois da #509** (escrever a resposta sem largar o token), com c=32: ≈ 96 000 req/s (0,87× do
Go), e um p99 menor do que o do Go. Com c=256: ≈ 69 000 req/s (0,47× do Go), ainda variável. A troca
de token na leitura é o que resta; só a opção C a remove. Na 0.53.0, com a máquina parada:
≈ 90 700 req/s com c=32 (0,81× do Go) e ≈ 83 600 com c=256 (0,57×), ≈ 7 % abaixo da #509 medida nas
mesmas condições. Na 0.54.0: ≈ 97 900 req/s com c=32 (0,87× do Go) e ≈ 89 900 com c=256 (0,62×).

**Opção C, medida na 0.54.0** (`workers: 4`, "hello", máquina parada): ≈ 157 900 req/s com c=32 (1,38× do Go)
e ≈ 168 000 com c=256 (1,15×), sem sobreposição dos IC. O p99 com c=256
foi 2,6 ms, contra 3,7 ms do Go. Cumpre nesta máquina os critérios de débito e de p99 com c=256.

É este o ponto onde a opção A fica e a base contra a qual a C se mede. Detalhe em
[resultados §8.1](../AYIZE_BENCHMARK_RESULTS.md).
- **Limite conhecido de A:** uma OS-thread por ligação, o que dá centenas de ligações e não
  10k+. Os critérios de validação deste ADR (RSS com 10k ligações inactivas < Go) aplicam-se só
  à opção C.

## Justificação

É a única opção que ataca o défice medido (keep-alive e multi-core) sem depender da Fase 3
(M:N) e sem introduzir memória partilhada na superfície. O handler AOT (Fase 2b) remove o custo
do interpretador do caminho quente.

## Consequências

- O `http.serve` deixa de ser single-thread: um handler com efeitos laterais em variáveis
  globais vê-os por worker. Isto é uma mudança de semântica e precisa de AEP, aviso e entrada
  na documentação.
- Nova dependência de reactor (análise de impacto obrigatória).

## Riscos

- Memória base × workers: mitigar com partilha do AST imutável (`Arc`) e medir.
- Parser HTTP próprio exposto à internet: `cargo-fuzz` obrigatório antes de ligar por omissão.

## Estratégia de validação

| Critério | Limiar |
|---|---|
| keep-alive, c=256, "hello" | mediana de req/s ≥ Go `net/http`, IC 95 % ([LE-020](LE-020-provas-publicas-de-desempenho.md)) |
| p99 com c=256 | ≤ Go |
| RSS do servidor com 10k ligações inactivas | < Go |
| Fuzz do parser | 24 h sem crash |
| Conformance + testes de `http` existentes | verdes |

## Condições para revisão

- O protótipo fica < 90 % do hyper → adoptar a opção D.
- O M:N (LE-005) atinge ≤ 4 KiB por tarefa → reconsiderar A, mais simples para o utilizador.
