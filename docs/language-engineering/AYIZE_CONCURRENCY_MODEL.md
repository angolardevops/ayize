# Modelo de concorrência da Ayize

> **Estado:** proposta (Fase 0). **Data:** 2026-12-21. **Commit:** `bf392ab`.
> **Evidência:** [audit-concurrency.md](evidence/audit-concurrency.md), [sondas](evidence/conc-probes/),
> [resultados](AYIZE_BENCHMARK_RESULTS.md). **Decisões formais:**
> [LE-005](adr/LE-005-modelo-de-concorrencia.md), [LE-006](adr/LE-006-runtime-e-scheduler.md).
>
> Nota: a branch `perf/sched-acordar-dirigido`, em trabalho noutra sessão, altera o
> `sched.rs`. **Não foi lida nem avaliada.** As medições abaixo são de `bf392ab`.

## 1. Estado actual: três superfícies, duas execuções

| Superfície | Execução real | Paralelismo | `select` | Erros da filha |
|---|---|---|---|---|
| `spawn f(x)` + `chan` + `select` | uma OS-thread por tarefa; token global (`Mutex<Sched>` + **um** `Condvar`) deixa correr uma de cada vez; yield a cada 1024 ticks (`sched.rs:1-7, 503-540`, `conc.rs:249-276`) | **não** | sim (+ `default`, sem timeout) | perdidos se a main sair antes (B7) |
| `spawn go f(x)` → `Task.wait()` | uma OS-thread por chamada, sem pool (`parallel.rs:529-574`) | sim (≈ 3,2× com 4 tarefas) | não | propagados no `wait()` (E0531) |
| `parallel.map`, `queue` | `thread::scope` com até `available_parallelism()` workers; `queue` com `Mutex` + `Condvar` | sim | não | — |
| AOT | **nada**: `Spawn`/`Send`/`Select` → `poison` (`lower.rs:1443-1446`) | — | — | — |

Medições-chave:

- 10k tarefas `spawn` vivas: **10,9 s** contra 12 ms no Go.
- 1000 tarefas vivas: 85 s de CPU de sistema.
- 3000 tarefas vivas: não termina em 110 s.

A causa é o `notify_all` num só `Condvar`, que acorda todas as threads a cada troca de token.
O custo é quadrático.

**Garantias verificadas que têm de sobreviver a qualquer redesenho:**

- **Isolamento:** os valores atravessam por cópia (`OwnedValue`/`SendValue`, `sched.rs:95-115`)
  e não há estado mutável partilhado, logo não há data races em código `.az`. Violações dão
  E0558/E0571.
- **Determinismo:** o mesmo hash de escalonamento em 3 execuções.
- **Deadlock global detectado:** E0576.
- **Erros explícitos:** send em canal fechado dá E0572; duplo close dá E0565.
- **I/O bloqueante não bloqueia as outras tarefas** (`conc::blocking`).

## 2. Problema de desenho

1. **Duas formas de lançar uma tarefa** (`spawn` e `spawn go`), com semânticas diferentes de
   paralelismo, de erros e de `select`. Isto é contra o princípio de Guido de uma forma óbvia.
2. **O custo por tarefa** (OS-thread, 1 GiB de pilha virtual, ≈ 22 µs) impede o idioma do Go
   de uma tarefa por ligação ou por pedido.
3. **Não há concorrência estruturada.** `spawn` não devolve handle, as filhas são abandonadas
   no fim da main, e os erros perdem-se.
4. **Cancelamento e deadlines** existem como `context`, mas só por polling, e não atravessam
   `spawn` (E0571).
5. **Paralelismo e determinismo** estão hoje separados por superfície: o `spawn` é determinista
   e serial, o `spawn go` é paralelo.

## 3. Alternativas avaliadas

| Modelo | Prós | Contras | Veredicto |
|---|---|---|---|
| **async/await** (Rust, Python) | Tarefas baratas sem runtime de pilhas | Funções coloridas; segunda forma de concorrência ao lado do CSP; pior legibilidade | **REJECT** |
| **Memória partilhada + mutex/atomics** (Rust std, Go `sync`) | Desempenho em estruturas partilhadas | Reintroduz data races lógicas e deadlocks de locks; contradiz o isolamento, que é a garantia mais forte que a Ayize tem | **REJECT** na superfície (a stdlib pode usá-los internamente) |
| **Actores** (Erlang) | Supervisão natural | Caixa de correio implícita, um conceito a mais do que canais | **ADAPT** só a ideia de supervisão, via scopes |
| **CSP + tarefas M:N + concorrência estruturada** | Mantém a superfície actual (`spawn`, `chan`, `select`); tarefas baratas; erros e cancelamento por scope | Exige um runtime novo (worker pool, pilhas de tarefa) | **ADOPT** |

## 4. Modelo proposto

**Um único primitivo de tarefa, CSP com isolamento, executado em M:N, com concorrência
estruturada e um modo determinista explícito.**

### 4.1 Superfície (mudanças mínimas)

```ayize
// 1. spawn devolve um handle (hoje devolve nada). O código existente que ignora o valor continua válido.
let t = spawn trabalho(x)
let r = t.wait()?            // Result: o erro da filha propaga-se, como hoje em `spawn go`

// 2. scope: as filhas não sobrevivem ao bloco; o primeiro erro cancela as irmãs e é devolvido
let total = task.scope(fn(s) {
    let a = s.spawn(parte(0))
    let b = s.spawn(parte(1))
    return a.wait()? + b.wait()?
})?

// 3. select com timeout (timers da stdlib)
select {
    v = <-c => print(v)
    <-time.after(500) => print("timeout")
}
```

- `spawn go` fica deprecado um ciclo (W00xx); `ayize fix` reescreve-o para `spawn`. O
  paralelismo passa a ser propriedade do runtime, não da sintaxe.
- **Cancelamento:** cada scope tem um contexto implícito. `s.cancel()` e os deadlines
  (`task.scope(timeout: 2000, …)`) cancelam as filhas. As operações bloqueantes (`<-`, `select`,
  I/O, `sleep`) devolvem `Err(cancelled)`. Não há cancelamento assíncrono a meio de uma
  computação: o cancelamento é observado nos pontos de yield, como hoje.
- **Sem mutex nem atomics** na superfície. A partilha faz-se por canais, como hoje.

### 4.2 Execução

| Componente | Proposta |
|---|---|
| Workers | pool fixo de `AYIZE_PROCS` OS-threads (por omissão, o número de núcleos) |
| Tarefas | *stackful* (cada uma com a sua pilha de interpretação). Um interpretador *tree-walking* recursivo não se converte facilmente para stackless. Ver [LE-006](adr/LE-006-runtime-e-scheduler.md) para pilhas pequenas e crescíveis vs guarda de profundidade |
| Escalonamento | filas locais por worker + work-stealing; yield nos pontos actuais (1024 ticks, canais, blocking) |
| Acordar | **dirigido** (por tarefa), nunca `notify_all` global. É também a correcção de curto prazo (§6, passo 1) |
| I/O | reactor (kqueue/epoll) para `net`; `conc::blocking` mantido para fs e exec, sobre um pool de blocking |
| Timers | roda de timers no runtime; `time.after(ms)` → canal |
| Valores | continuam não atómicos (`Rc`): uma tarefa pertence a um worker de cada vez, e a migração por work-stealing move a pilha inteira, sem partilha. **A validar no protótipo:** `Rc` não é `Send`, por isso migrar exige um invólucro `unsafe` justificado ou restringir o roubo a tarefas que ainda não começaram |

### 4.3 Determinismo (invariante 2) vs paralelismo

- `AYIZE_PROCS=1` ou `--deterministic`: um worker e round-robin determinista. É o comportamento
  de hoje, por defeito em `ayize test` e na conformance.
- Com `AYIZE_PROCS > 1`, o resultado de um programa sem corridas lógicas é o mesmo. A **ordem
  de intercalação** de canais com vários produtores pode variar, como no Go. A documentação tem
  de o dizer explicitamente: o isolamento impede data races, **não impede corridas lógicas nem
  deadlocks**.
- Uma seed de escalonamento (`AYIZE_SCHED_SEED`) para explorar intercalações em testes, à
  maneira de um teste de stress determinista.

### 4.4 Avaliação contra os riscos do pedido

| Risco | Hoje | Proposto |
|---|---|---|
| Starvation / fairness | ids altos em fome (`sched.rs:793-799`) | filas FIFO por worker + roubo; teste de fairness com N tarefas CPU a medir a dispersão do progresso |
| Deadlocks | global detectado (E0576) | manter a detecção global; deadlocks parciais (um subconjunto bloqueado) não detectados, documentado |
| Data races | impossíveis em `.az` | manter (isolamento) |
| Task leaks | filhas abandonadas no fim da main | scope obrigatório para obter erros; `spawn` solto continua possível, mas o runtime avisa se terminar com filhas que falharam |
| Priority inversion | não aplicável (sem prioridades nem locks) | idem |
| Cancelamento | polling | por scope, observado nos pontos de yield |
| Propagação de erros | só em `spawn go` | `wait()` e scope |
| Memória por tarefa | OS-thread, 1 GiB virtual | alvo ≤ 64 KiB residentes por tarefa inactiva (a medir) |
| Escalabilidade multi-núcleo | nenhuma no `spawn` | linear até ao número de núcleos em tarefas CPU independentes (a medir) |

## 5. Equivalências Rust / Go / Ayize

```rust
// Rust (std::thread::scope; sem tarefas leves na std)
let total = std::thread::scope(|s| {
    let a = s.spawn(|| parte(0));
    let b = s.spawn(|| parte(1));
    a.join().unwrap() + b.join().unwrap()
});
```

```go
// Go (errgroup, fora da std: golang.org/x/sync)
g, ctx := errgroup.WithContext(ctx)
var a, b int
g.Go(func() error { var err error; a, err = parte(ctx, 0); return err })
g.Go(func() error { var err error; b, err = parte(ctx, 1); return err })
if err := g.Wait(); err != nil { return err }
total := a + b
```

```ayize
// Ayize proposto: o mesmo conceito sem lifetimes nem pacote externo
let total = task.scope(fn(s) {
    let a = s.spawn(parte(0))
    let b = s.spawn(parte(1))
    return a.wait()? + b.wait()?
})?
```

## 6. Sequência de implementação

| Passo | Conteúdo | Critério de aceitação |
|---|---|---|
| 1 | Acordar dirigido no escalonador actual (possivelmente o que a branch `perf/sched-acordar-dirigido` faz) | `spawn` com 10k vivas < 1 s; 1000 vivas com sys < 1 s; conformance igual |
| 2 | `spawn` devolve handle + `wait()`; erro de filha nunca perdido | `childerr.az` dá exit ≠ 0 |
| 3 | Timers + `select` com timeout | novo caso de conformance |
| 4 | `task.scope` + cancelamento | casos de conformance de cancelamento e de primeiro erro |
| 5 | Runtime M:N (protótipo atrás de uma flag) | `cpu4` ≈ `cpu1` em wall; `spawn` 10k com mediana ≤ 10× o Go na mesma máquina (hoje 903×; [LE-005](adr/LE-005-modelo-de-concorrencia.md)); conformance igual com `AYIZE_PROCS=1` |
| 6 | Deprecar `spawn go` | `ayize fix` migra; W00xx |
| 7 | Concorrência no AOT | suite diferencial interp ↔ AOT com canais |
