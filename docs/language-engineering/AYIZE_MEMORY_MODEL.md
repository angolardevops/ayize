# Modelo de memória da Ayize

> **Estado:** proposta (Fase 0). **Data:** 2026-12-21. **Commit:** `bf392ab`.
> **Evidência:** [audit-memory.md](evidence/audit-memory.md). **Decisão formal:**
> [LE-003](adr/LE-003-modelo-de-memoria.md) e [LE-004](adr/LE-004-ownership-e-referencias.md).
>
> O pedido exige seleccionar o modelo **só depois de protótipos e benchmarks comparáveis**. Este
> documento faz a análise, recomenda uma arquitectura e define o protótipo que a confirma ou
> refuta. **Nenhuma decisão é final antes do protótipo P-MEM-1.**

## 1. Estado actual (medido)

| Aspecto | Interpretador | AOT nativo |
|---|---|---|
| Representação | `enum Value` com `Rc<RefCell<…>>` para listas, mapas, sets e structs; `Rc<String>`; o ambiente é `Rc<RefCell<Scope>>` (`value.rs:337`, `env.rs:8`) | `AyHeader { refcount: i64, kind }` com malloc; `retain`/`release` inseridos pelo codegen (`ayize-rt/src/lib.rs:8-83`) |
| Libertação | Determinística quando o refcount chega a 0 | Determinística; release iterativo (`:3060`), sem recursão profunda |
| Ciclos | **Fogem.** ≈ 0,5 KB/iteração numa lista ou struct auto-referente; ≈ 1,1 KB/iteração com `let f = fn(x) => x + i` (ciclo scope → closure → scope) | Fogem por desenho (comentário no código); não testável hoje (fora do subset) |
| Atomicidade | `Rc` não atómico; nunca partilhado entre threads (cópia `SendValue`) | `i64` não atómico (single-threaded) |
| Semântica | Referência partilhada (como Python) | Igual (`nal2.az`) |
| Escape analysis | — | Não há. Structs só com escalares e tuplos vão para `alloca` (`llvm.rs:668-670, 761`) |
| Recursos externos | Sockets num registo global `static`, fechados só por `close()` explícito (`net.rs:15-29`); `defer` existe | — |
| Limites e observabilidade | Nenhum | Nenhum (só `ayize_rt_live_count` nos testes) |
| RSS base | 17,8–18,7 MiB | 1,5–1,6 MiB |

**O ponto de partida já é um modelo "managed" determinístico**: contagem de referências, sem
pausas, com libertação imediata. Falta-lhe a peça que todo o RC precisa, a recolha de ciclos, e
o fecho de recursos ligado à vida do valor.

## 2. Requisitos (do pedido) e situação

| Requisito | Hoje | Como se cumpre |
|---|---|---|
| Sem use-after-free em código seguro | ✅ (não há ponteiros no `.az`; RC) | manter |
| Sem double-free | ✅ por desenho no interp; o AOT depende do `retain`/`release` do codegen (testes de `live_count`) | manter + fuzz diferencial interp/AOT |
| Sem acessos fora dos limites | ✅ E0502 no interp e no AOT | manter |
| Regras claras de inicialização | ✅ `let` exige `=` (`safe3.az`) | manter |
| Libertação previsível de recursos externos | ❌ sockets (B5) | RAII em handles (§4.3) |
| Detecção de fugas em testes | ⚠️ só `live_count` no AOT | `ayize test --leaks` (§4.5) |
| Evitar retenção desnecessária | ❌ ciclos (B1) | colector de ciclos (§4.2) |
| Devolver memória ao SO | UNKNOWN (depende do alocador do sistema) | medir antes de decidir |
| Limites de memória | ❌ | `AYIZE_MEMLIMIT` (§4.4) |
| Observabilidade das alocações | ❌ | contadores por tipo (§4.5) |
| Respeitar cgroups | ❌ | ler `memory.max` em Linux como limite por omissão (§4.4) |

Terminologia usada nas medições futuras, para não as confundir:

- **virtual:** espaço de endereços reservado; cada OS-thread de `spawn` reserva 1 GiB.
- **residente (RSS):** páginas físicas.
- **activa:** objectos vivos alcançáveis.
- **reutilizável:** livre no alocador mas não devolvida ao SO.

## 3. Arquitecturas candidatas

### A — Ownership-first

Propriedade afim com inferência de lifetimes e referências (`&`/`&mut`) inferidas pelo compilador.

| Critério | Avaliação | Base |
|---|---|---|
| Segurança | Muito alta, estática | Rust |
| Previsibilidade / P99 | Excelente (sem runtime) | — |
| Aprendizagem | **Baixa.** A inferência de lifetimes sem anotações não é decidível em geral; os erros do borrow checker são o maior custo de adopção do Rust | Rust Book cap. 4, 10; experiência com Polonius |
| Tipagem gradual | **Incompatível.** Precisa de tipos e de fluxo totalmente conhecidos; um `Dyn` invalida a análise | §5 da GAP analysis |
| Compilador | Muito complexo (o borrow checker do rustc é um subprojecto) | rustc-dev-guide |
| Migração | Partiria todo o código existente (semântica de referência partilhada) | conformance |
| Viabilidade | Baixa | — |

### B — Managed-first (tracing GC)

GC de rastreio (mark-sweep ou geracional) com escape analysis e `defer`/finalizers para recursos.

| Critério | Avaliação | Base |
|---|---|---|
| Segurança | Alta (ciclos recolhidos) | Go |
| Previsibilidade | Pausas (o GC concorrente do Go fica em sub-ms mas exige barreiras de escrita) | Go GC guide |
| Aprendizagem | Muito fácil | — |
| Libertação de recursos | **Não determinística** sem `defer`/`close` explícitos | Go (finalizers não garantidos) |
| Compilador e runtime | Precisa de stack maps ou de varrimento conservador no AOT, barreiras de escrita e raízes precisas; o interpretador teria de deixar o `Rc` | — |
| Migração | Reescrever `Value`, o `ayize-rt` e a ponte `rt-std` | — |
| Viabilidade | Média, com custo alto | — |

### C — Híbrido com regiões

Regiões/arenas com ciclo de vida léxico (por exemplo, por passo de treino) + referências geridas
fora delas.

| Critério | Avaliação |
|---|---|
| Segurança | Alta se as regiões forem verificadas (precisa de análise de escape para impedir referências que saiam da região) |
| Eficiência | Excelente em workloads em fases, como um passo de treino ou um pedido HTTP |
| Aprendizagem | Média: um conceito novo na superfície (`region { … }`) |
| Risco | Dois modelos de memória na mesma linguagem; erros "valor escapou da região" difíceis de explicar com tipos graduais |
| Viabilidade | Média |

### B′ — RC + colector de ciclos + RAII (recomendada para protótipo)

Mantém o que já funciona e acrescenta o que falta:

1. **Contagem de referências** como mecanismo primário (já existe nos dois tiers).
2. **Colector de ciclos síncrono** por *trial deletion*. É o algoritmo de Bacon e Rajan (2001)
   e, na mesma família, o que o CPython usa desde 2.0. Só objectos contentores (listas, mapas,
   sets, structs, closures e scopes) são candidatos. Dispara por limiar de alocações e
   explicitamente com `gc.collect()`.
3. **RAII para handles do SO.** O fecho fica ligado ao `Drop` do valor. `defer` continua a ser a
   forma explícita e legível.
4. **Arenas internas** (não expostas) onde o padrão de vida é conhecido: a tape do autograd
   (já proposta no [ADR-0004](../adr/0004-autograd-v2.md)) e buffers temporários de kernels.
5. **Escape analysis no AOT** como optimização, não como semântica (fase posterior).

| Critério | B′ |
|---|---|
| Segurança | Igual a B quanto a fugas; mantém a ausência de UB |
| Previsibilidade | A libertação de acíclicos é imediata; as pausas do colector são proporcionais aos **candidatos**, não ao heap; o colector pode ser desligado (`gc.disable()`) em secções críticas |
| P99 / P99.9 | Hipótese: melhor do que B para heaps grandes e acíclicos (tensores), pior do que A. **A medir no P-MEM-1** |
| Throughput | O RC custa incrementos e decrementos (já pagos hoje); o colector acrescenta um *buffer* de candidatos |
| CPU / memória | +1 palavra por contentor (cor/flag do colector) |
| Fragmentação | Igual à actual (alocador do sistema) |
| Ciclos | Recolhidos |
| Compilador | Baixo impacto: o AOT já emite `retain`/`release`; o colector vive no `ayize-rt` |
| Runtime | Médio: travessia de filhos por `kind` (já existe para o release iterativo) |
| Interoperabilidade | Boa: o RC é o modelo natural numa fronteira C (o FFI futuro passa handles com retain/release explícitos) |
| Concorrência | Sem impacto. Os valores não atravessam threads (cópia ou move, ver [LE-004](adr/LE-004-ownership-e-referencias.md)), logo o RC continua não atómico e o colector corre por tarefa ou thread, sem *stop-the-world* global |
| Aprendizagem | Nenhuma mudança para o programador |
| Viabilidade | Alta |
| Manutenção | Baixa a média |

## 4. Detalhe da proposta B′

### 4.1 Porque não A, B ou C (síntese)

- **A** é incompatível com a tipagem gradual e com o REPL, que fazem parte da identidade.
- **B** resolveria os ciclos mas trocaria libertação determinística, que a Ayize já tem e que
  importa para tensores de GB, por pausas e por um runtime mais complexo nos dois tiers.
- **C** obriga a expor regiões. O ganho que traz consegue-se com arenas internas, sem conceito
  novo na superfície.

### 4.2 Colector de ciclos

- **Candidatos:** quando o refcount de um contentor desce sem chegar a 0, é marcado roxo e
  entra no *buffer*.
- **Recolha:** *mark-gray*, *scan*, *collect-white* sobre os candidatos (Bacon–Rajan síncrono).
- **Disparo:** quando o buffer passa um limiar (inicial 10 000 candidatos, a calibrar), no fim
  de cada tarefa (substitui o `teardown_env` de `conc.rs:588`) e com `gc.collect()`.
- **Interpretador:** o `Value` contentor passa a ter um cabeçalho com cor e flag de *buffered*.
  É preciso enumerar os filhos de cada variante (`List`, `Map`, `Set`, `Struct.fields`,
  `Closure.env`, `Scope.vars`).
- **AOT:** o mesmo algoritmo em `ayize-rt`, sobre `AyHeader`.
- **Determinismo:** a recolha é síncrona e disparada por contagens, não por tempo, logo é
  reprodutível (invariante 2).

### 4.3 RAII para recursos

- `net.TcpStream`, `net.Listener`, `net.UdpSocket` e futuros handles de ficheiro: o
  `Value::Object` passa a ter um `Rc<Handle>` cujo `Drop` fecha o recurso. O padrão já existe
  nos canais (`ChanRef`).
- `close()` explícito continua válido e idempotente.
- Os recursos ficam ligados a valores, por isso um ciclo que contenha um socket só fecha quando
  o colector o recolher. Isto é mais uma razão para a §4.2 vir **antes** ou junto da §4.3.

### 4.4 Limites de memória

- `AYIZE_MEMLIMIT=<bytes|%>`. Ao ultrapassar o limite: primeiro uma recolha de ciclos; se não
  chegar, um erro `E05xx memory limit exceeded` como valor, em vez de OOM do SO.
- Em Linux, o limite por omissão é `memory.max` do cgroup, se existir.
- Contabilidade: um contador global de bytes alocados (alocador global com contagem em Rust).
  O custo tem de ser medido; aceitável se for < 2 % no `collections`.

### 4.5 Observabilidade

- `mem.stats()` → `{ live_objects, live_bytes, by_kind, gc_runs, gc_freed, peak_rss }`.
- `ayize test --leaks`: corre cada teste, força uma recolha e falha se `live_objects` crescer
  entre o antes e o depois. Generaliza o `ayize_rt_live_count` que o AOT já usa nos testes.
- Exportação para o futuro `--profile` (ver [toolchain](AYIZE_TOOLCHAIN_PLAN.md)).

### 4.6 Escape analysis (fase posterior, só no AOT)

Estender o caso actual (structs escalares em `alloca`) a contentores que não escapam da função.
É uma optimização sem efeito semântico, validada pela suite diferencial interp ↔ AOT.

## 5. Protótipo P-MEM-1 (condição da decisão)

| Item | Definição |
|---|---|
| Âmbito | Colector de ciclos no interpretador apenas, atrás de uma flag de build |
| Workloads | `benchmarks/az/*` + as sondas de ciclos do [audit-memory](evidence/audit-memory.md) (lista auto-referente, mapa, struct, closure `let`, closure recursiva) + `ayize bench train --preset tiny` |
| Métricas | RSS pico e estável, tempo total, máximo e p99.9 da duração de cada recolha (instrumentado), número de recolhas |
| Critério de aceitação | (1) as sondas de ciclos ficam com RSS constante (±5 % entre N = 100k e N = 400k); (2) regressão de tempo ≤ 5 % na mediana de `fib`, `loop`, `collections` e `bench train tiny`; (3) pausa máxima < 10 ms com 10⁶ objectos vivos; (4) conformance e gradcheck verdes |
| Se falhar (2) ou (3) | Reavaliar B (tracing) com o mesmo protocolo antes de decidir |

## 6. Exemplos comparados

Ciclo involuntário (o caso B1):

```ayize
// Ayize: hoje foge ≈1,1 KB por iteração; com B′ é recolhido
for i in 0..400000 {
    let f = fn(x) => x + i
    f(1)
}
```

```rust
// Rust: não compila uma closure que se capture a si própria sem Rc/RefCell explícitos;
// o ciclo equivalente com Rc fugiria da mesma forma (Rc não recolhe ciclos), salvo com Weak.
```

```go
// Go: o GC de rastreio recolhe qualquer ciclo; o custo é pausa + barreiras de escrita.
for i := 0; i < 400000; i++ { f := func(x int) int { return x + i }; _ = f(1) }
```

Recurso externo:

```ayize
// Hoje: sem close() → fuga de fd. Com B′ + RAII: fecha quando `l` deixa de ser alcançável.
let l = net.listen("127.0.0.1:0")?
defer l.close()   // continua a ser a forma recomendada: explícita e legível
```
