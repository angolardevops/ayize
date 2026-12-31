# Concorrência na Ayize (CSP)

A Ayize tem concorrência **CSP** (*Communicating Sequential Processes*, estilo Go e
no espírito de Hoare/Pike): as tarefas comunicam **enviando dados por canais**, não
partilhando memória — *"share by communicating"*. Este guia cobre os dois backends
(`spawn` cooperativo vs. `spawn go` paralelo), os canais (`chan`), a `queue`, o
`select`, e os padrões clássicos (pipeline, fan-out/fan-in, worker-pool).

Para a referência condensada, ver
[LANGUAGE.md → Concorrência](LANGUAGE.md#concorrência). Todos os exemplos aqui
correm com `ayize run`.

> A concorrência precisa de um programa em execução — usa `ayize run` (não o REPL).
> Uma operação de canal fora de `ayize run` dá `E0570`.

- [Os primitivos](#os-primitivos)
- [`spawn`: concorrência cooperativa determinista](#spawn-concorrência-cooperativa-determinista)
- [`task.scope`: um grupo de tarefas que acaba junto](#taskscope-um-grupo-de-tarefas-que-acaba-junto)
- [`task.guard`: um erro que não acaba com a tarefa](#taskguard-um-erro-que-não-acaba-com-a-tarefa)
- [`select`: esperar pelo primeiro canal pronto](#select-esperar-pelo-primeiro-canal-pronto)
- [`spawn go`: paralelismo real M:N](#spawn-go-paralelismo-real-mn)
- [A `queue`: a mesma superfície, backend paralelo](#a-queue-a-mesma-superfície-backend-paralelo)
- [Uma superfície, dois backends (a fronteira honesta)](#uma-superfície-dois-backends-a-fronteira-honesta)
- [Padrão: pipeline](#padrão-pipeline)
- [Padrão: fan-out / fan-in (worker pool)](#padrão-fan-out--fan-in-worker-pool)
- [O que pode atravessar um canal](#o-que-pode-atravessar-um-canal)
- [Deadlocks](#deadlocks)

## Os primitivos

| Operação | Significado |
|---|---|
| `chan()` / `chan(n)` | cria um canal (sem buffer / com buffer `n`) |
| `spawn f(args)` | corre `f` numa tarefa concorrente (cooperativa) |
| `let t = spawn f(args)` | idem, e guarda a `Task`: `t.wait()` dá `Ok(valor)` ou `Err(erro)` |
| `spawn go f(args)` | corre `f` numa **OS-thread** real (paralela), devolve uma `Task` |
| `c <- v` | **envia** `v` para o canal `c` (bloqueia se cheio) |
| `<- c` | **recebe** de `c` (bloqueia até haver valor; `nil` se fechado) |
| `close(c)` | fecha o canal |
| `for v in c` | itera o canal como um **stream**, até fechar |
| `select { ... }` | espera pelo primeiro de vários canais prontos |

## `spawn`: concorrência cooperativa determinista

`spawn f(args)` corre `f` numa tarefa concorrente sob um escalonador
**cooperativo e determinista**: só uma tarefa corre de cada vez, e a ordem é
**reprodutível** (mesmo programa, mesma saída). É o modelo certo para estruturar um
programa em produtores/consumidores sem o não-determinismo das threads.

```ayize
fn producer(c: chan<int>, n: int) {
    for i in 0..n { c <- i * i }     // 0, 1, 4, 9, 16
    close(c)                         // sinaliza o fim do stream
}

fn main() {
    let c = chan(2)                  // canal com buffer 2
    spawn producer(c, 5)
    let mut sum = 0
    for v in c { sum += v }          // itera até o canal fechar
    print("sum of squares = ${sum}") // 30
}
```

```console
$ ayize run producer.az
sum of squares = 30
```

Para esperar por uma tarefa e receber o resultado, guarda o que o `spawn` devolve:

```ayize
fn busca(n: int) -> Result<int, string> {
    if n < 0 { return Err("negativo: ${n}") }
    return Ok(n * 10)
}

fn main() {
    let a = spawn busca(1)
    let b = spawn busca(-2)
    print(a.wait())                  // Ok(10)
    print(b.wait())                  // Err(negativo: -2)
}
```

`t.done()` diz se já acabou, sem esperar. Um erro que ninguém receba com `wait` aparece em stderr, como num
`spawn` sem handle. O `wait` de um `spawn go` é diferente: devolve o valor sem o `Ok` e propaga o erro.

## `task.scope`: um grupo de tarefas que acaba junto

`task.scope(fn(s) { ... })` só volta quando todas as tarefas de `s.spawn(f, x)` acabaram. A primeira que falhar,
ou o fim do prazo (`timeout:`, em segundos), manda parar as outras e o próprio bloco:

```ayize
import task
import time

fn busca(nome: string, secs: float) -> Result<string, string> {
    time.sleep(secs)
    return Ok("dados de ${nome}")
}
fn falha() -> Result<string, string> { return Err("sem rede") }

fn main() {
    // espera pelas duas
    print(task.scope(fn(s) {
        let a = s.spawn(busca, "a", 0.01)
        let b = s.spawn(busca, "b", 0.01)
        return [a.wait()?, b.wait()?]
    }))                                   // Ok([dados de a, dados de b])

    // a falha de uma pára a outra: não espera 60 s
    print(task.scope(fn(s) {
        s.spawn(busca, "lenta", 60.0)
        s.spawn(falha)
    }))                                   // Err(sem rede)

    // desiste ao fim de 50 ms
    print(task.scope(fn(s) => s.spawn(busca, "lenta", 60.0).wait()?, timeout: 0.05))
                                          // Err(E0587: deadline exceeded)
}
```

`t.cancel()` pára uma só tarefa. Parar é um pedido: a tarefa recebe um erro no próximo canal, `select`, `wait`,
`queue` ou `time.sleep`, e os `defer` correm. O I/O de rede e de ficheiros, o `os.exec` e uma computação nativa
longa não param a meio.

## `task.guard`: um erro que não acaba com a tarefa

Uma tarefa que guarda estado perde-o se tiver um erro de execução. `task.guard(fn() { ... })` corre a função
nessa mesma tarefa e devolve um `Err` em vez de a terminar:

```ayize
import task

fn dona(entrada: chan<int>, saida: chan<dyn>) {
    let estado = {"n": 0}
    for m in entrada {
        let r = task.guard(fn() {
            let n = estado["n"] + m
            let r = 10 / (n - 3)
            estado["n"] = n                 // só muda depois de tudo ter corrido bem
            return r
        })
        saida <- r.is_ok()
    }
    saida <- estado["n"]
}

fn main() {
    let entrada = chan(1)
    let saida: chan<dyn> = chan(1)
    spawn dona(entrada, saida)
    for m in [1, 2, 4] {
        entrada <- m
        print(<- saida)              // true, false (divisão por zero), true
    }
    close(entrada)
    print(<- saida)                  // 5
}
```

O resultado segue a regra do `t.wait()`, e o texto do erro é o mesmo. **Nada é desfeito:** o que a função
mudou antes do erro fica mudado, por isso calcula primeiro e escreve no fim. Uma paragem (`t.cancel()`, ou o
prazo de um `task.scope`) e um deadlock não são contidos.

Para um erro que esperas, usa `Result` e `?`. O `task.guard` é para isolar um *bug*: numa tarefa que tem de
continuar viva, ou numa biblioteca que corre código de quem a usa. Se a tarefa não tem estado, `spawn` +
`wait` chega.

## `select`: esperar pelo primeiro canal pronto

`select` espera pelo **primeiro** caso pronto. A escolha é determinista (pela ordem
dos casos na fonte). Com um braço `default`, não bloqueia — é uma **sondagem**.

```ayize
fn responde(c: chan<int>) { c <- 42 }

fn main() {
    let a = chan(1)
    let b: chan<int> = chan(1)
    spawn responde(a)
    select {
        case v = <- a: { print("a pronto: ${v}") }
        case v = <- b: { print("b pronto: ${v}") }
    }
    // sondagem não-bloqueante com default
    select {
        case v = <- b: { print("recebido: ${v}") }
        default:       { print("nada pronto") }
    }
}
```

```console
$ ayize run select.az
a pronto: 42
nada pronto
```

Os casos de `select` podem receber (`case v = <- c`) ou enviar (`case c <- x`).

## `spawn go`: paralelismo real M:N

`spawn f()` é cooperativo (um núcleo de cada vez). Para **paralelismo real**
(vários núcleos ao mesmo tempo), usa **`spawn go`**: corre `f` numa **OS-thread**
real (escalonamento M:N do SO) e devolve uma `Task`.

- `t.wait()` — bloqueia, junta a tarefa e devolve o seu resultado.
- `t.done()` — `true` se já terminou (não bloqueia).

A função num `spawn go` é **isolada**: as variáveis livres que captura são copiadas
por *snapshot* (não partilha memória mutável com a thread-mãe). A comunicação faz-se
por `queue`.

```ayize
fn fib(n: int) -> int {
    if n < 2 { return n }
    return fib(n - 1) + fib(n - 2)
}

fn main() {
    let a = spawn go fib(30)          // corre em paralelo...
    let b = spawn go fib(31)          // ...com esta
    print("fib(30)+fib(31) = ${a.wait() + b.wait()}")
}
```

```console
$ ayize run parallel.az
fib(30)+fib(31) = 2178309
```

`spawn go f()` é açúcar para `parallel.go(fn() => f())` (não precisa de `import`).

## A `queue`: a mesma superfície, backend paralelo

Para comunicar com tarefas M:N usa-se a `queue` (de `import queue`). Desde a v0.1.111,
a `queue` aceita **exatamente os mesmos operadores** de um canal — `q <- v`,
`<- q`, `close(q)`, `for v in q` — só muda o backend (paralelo real, *thread-safe*).

```ayize
import queue

fn produce(q: Queue, n: int) {
    for i in 0..n { q <- i * i }      // mesmos operadores de um canal
    close(q)
}

fn main() {
    let q = queue.new()
    let p = spawn go produce(q, 5)    // o produtor corre numa OS-thread REAL
    let mut total = 0
    for v in q { total += v }          // a main consome em stream
    p.wait()
    print("queue total = ${total}")    // 0+1+4+9+16 = 30
}
```

```console
$ ayize run queue.az
queue total = 30
```

Além dos operadores, a `queue` mantém `q.push(item, prio)` (com prioridade),
`q.try_pop()` (não-bloqueante), `q.peek()`, `q.len()`, `q.is_closed()`.

## Uma superfície, dois backends (a fronteira honesta)

Os operadores de comunicação (`<- `, `close`, `for v in c`) são **os mesmos** nos
dois backends. A diferença está só no backend e no determinismo:

| | `chan` (`spawn`) | `queue` (`spawn go`) |
|---|---|---|
| Backend | escalonador cooperativo | OS-threads (M:N) |
| Paralelismo | um de cada vez | real (vários núcleos) |
| Determinismo | **sim** (ordem reprodutível) | não (escalonamento do SO) |
| `select` | **sim** | não (usa `q.try_pop()`) |

**A diferença irredutível (intencional):** um `chan` **não** atravessa a fronteira
M:N. O determinismo do `chan` assenta em "uma tarefa de cada vez" (o token do
escalonador cooperativo); uma OS-thread corre verdadeiramente em paralelo, fora
desse token, e ficaria invisível à deteção de deadlock e à ordem reprodutível. Por
isso a comunicação com `spawn go` usa a `queue` (registo global *thread-safe*), e o
`select` é **exclusivo do `chan`** — para sondar uma `queue` sem bloquear usa-se
`q.try_pop()`.

## Padrão: pipeline

Cada etapa lê de um canal de entrada e escreve no de saída; ao terminar, fecha o seu
canal de saída. O `for v in c` propaga o fim do stream naturalmente.

```ayize
fn generate(out: chan<int>, n: int) {
    for i in 1..n + 1 { out <- i }
    close(out)
}

fn square(inp: chan<int>, out: chan<dyn>) {
    for v in inp { out <- v * v }    // lê até `inp` fechar, depois fecha `out`
    close(out)
}

fn main() {
    let nums = chan()
    let squares = chan()
    spawn generate(nums, 5)
    spawn square(nums, squares)
    let mut total = 0
    for v in squares { total += v }
    print("sum of squares = ${total}")     // 1+4+9+16+25 = 55
}
```

```console
$ ayize run pipeline.az
sum of squares = 55
```

## Padrão: fan-out / fan-in (worker pool)

Vários *workers* consomem do mesmo canal de trabalho (fan-out) e escrevem num canal
de resultados partilhado (fan-in). Fechar o canal de trabalho faz cada worker
terminar (recebe `nil`).

```ayize
fn worker(jobs: chan<int>, results: chan<int>) {
    loop {
        let j = <- jobs
        if j == nil { return }        // canal fechado → termina
        results <- j * j
    }
}

fn main() {
    let jobs = chan(10)
    let results = chan(10)
    for w in 0..3 { spawn worker(jobs, results) }   // 3 workers (fan-out)

    for j in 1..6 { jobs <- j }       // 5 trabalhos
    close(jobs)

    let mut sum = 0
    for k in 0..5 { sum += <- results }   // recolhe 5 resultados (fan-in)
    print("sum = ${sum}")             // 1+4+9+16+25 = 55
}
```

```console
$ ayize run pool.az
sum = 55
```

Para paralelismo **real** com este padrão, troca os `chan`/`spawn` por
`queue`/`spawn go` — o corpo dos workers fica idêntico, porque os operadores são os
mesmos.

## O que pode atravessar um canal

Vale para um `chan`, para os argumentos de `spawn` e para o resultado de `t.wait()`:

| Valor | Como atravessa |
|---|---|
| números, textos, `bytes`, listas, tuplos, mapas, conjuntos, enums, `Result` | cópia |
| `struct` só com dados | cópia, com os métodos do tipo |
| canal, `queue`, socket, `Context`, chave secreta do `crypto`, biblioteca do FFI | partilhado |
| `struct` com um socket ou um ponteiro do FFI dentro | **muda de dono** |
| função, `Task`, buffer, os outros objectos | não atravessa (`E0571`) |

Quem envia um struct que muda de dono deixa de o poder usar, seja por que nome for: é `E0571`, com o campo que
tem o recurso. O mesmo struct duas vezes num envio também. Um envio que não acontece (canal fechado, outro caso do
`select`) não muda nada. Só o primeiro `t.wait()` recebe um resultado que muda de dono.

Uma `queue`, o `spawn go` e o `parallel.*` copiam para outro interpretador, e aí um `struct` ainda não passa
(`E0571` ou `E0531`).

Enviar uma **closure** é um erro:

```ayize
fn worker(c: chan<fn(dyn) -> dyn>) {
    let f = fn(x) => x + 1     // closure
    c <- f                     // tentar enviar uma closure
}

fn main() {
    let c = chan(1)
    spawn worker(c)
    print("${<- c}")
}
```

```console
$ ayize run send-closure.az
error in spawned `worker`: [E0571] a value of type function cannot cross a channel (only data, structs, channels, queues, sockets, contexts and secret keys)
  traceback (most recent call last):
    worker (line 3)
error running 'send-closure.az': E0576: the main task is blocked with no progress
```

Esta é a disciplina "share by communicating": passa dados, não referências
mutáveis.

## Deadlocks

Se todas as tarefas ficarem bloqueadas sem progresso possível, a Ayize **deteta o
deadlock** e reporta `E0576` — nunca pendura para sempre.

```ayize
fn main() {
    let c: chan<int> = chan()
    let v = <- c          // ninguém envia: deadlock
    print("${v}")
}
```

```console
$ ayize run deadlock.az
error running 'deadlock.az': E0576: the main task is blocked with no progress
```

Erros de concorrência (`E057x`) estão catalogados em [ERRORS.md](ERRORS.md). Para
estratégias de diagnóstico, ver [DEBUGGING.md](DEBUGGING.md).
</content>
