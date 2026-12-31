# ADR-0013 — A Ayize também como linguagem de sistemas

- **Estado:** Proposto
- **Data:** 2026-12-31
- **Revisores:** Graydon (dono), Pike, Hugunin, Guido, Raschka
- **AEPs:** [77](../aep/AEP-0077.md) (`needs`), [78](../aep/AEP-0078.md) (posse e empréstimos),
  [79](../aep/AEP-0079.md) (execução nativa), [80](../aep/AEP-0080.md) (tipos),
  [81](../aep/AEP-0081.md) (concorrência e paralelismo), [82](../aep/AEP-0082.md) (baixo nível)
- **Se for aceite, altera:** [ADR-0001](0001-ambito-e-declaracao.md) (âmbito),
  [ADR-0002](0002-modelo-de-execucao.md) ponto 3, [LE-001](../language-engineering/adr/LE-001-filosofia-e-proposito.md)
  ponto 3 e [LE-004](../language-engineering/adr/LE-004-ownership-e-referencias.md) ponto 1

## Contexto

O mantenedor pediu, a 2026-12-31, que a Ayize traga o melhor do Rust e da Blood, sirva também para desenvolver
sistemas, corra em código nativo, tenha posse (*ownership*) e *lifetimes*, tipos estáticos fortes com inferência, e
concorrência com o desempenho do Go e do Rust, ou melhor.

**Isto reabre decisões aceites a 2026-12-21.** O LE-001 pôs a programação de sistemas fora do âmbito, e o LE-004
rejeitou posse, empréstimos e *lifetimes*. O LE-001 prevê a revisão «se o comité alargar o âmbito para serviços
genéricos ou sistemas». O argumento do LE-004 era a incompatibilidade com a tipagem gradual, que o
[AEP-0043](../aep/AEP-0043.md) entretanto substituiu pela estática. O outro argumento mantém-se: um verificador de
empréstimos tem um custo de aprendizagem alto. A decisão abaixo limita-o a quem o pede.

### Onde estamos

| Tema | Hoje | Fonte |
|---|---|---|
| Código nativo escalar | a par do Go e perto do Rust (`loop` 26,1 ms contra 25,5; `fib` 3,7 contra 2,5) | [resultados §8](../language-engineering/AYIZE_BENCHMARK_RESULTS.md) |
| Cobertura do nativo | **11 de 149** programas da conformance geram binário | medição abaixo |
| `spawn`, canais e `select` no nativo | não compilam | [AEP-0030](../aep/AEP-0030.md), estado da F1 |
| Mensagens (100 000, sem buffer) | 55 ms com `green`, no interpretador; o Go fez 11,7 ms noutra corrida | [AEP-0029](../aep/AEP-0029.md), resultados §8 |
| `spawn` em vários núcleos | existe (`AYIZE_PROCS`), desligado por omissão | [AEP-0031](../aep/AEP-0031.md) |
| Memória | contagem de referências com colector de ciclos; o nativo ainda não tem colector | [AEP-0032](../aep/AEP-0032.md) |
| Tipos | estáticos; a F4 está na `develop` desde 2026-12-31 | AEP-0043 |

**Medição da cobertura (2026-12-31).** Com um binário da `develop` já com a F4 (`3f155d16`, macOS arm64), `ayize build --native`
gerou 11 dos 149 programas de `conformance/`, e os 11 deram a saída e o código esperados. Dos 138 recusados, 137 estão
fora do subconjunto compilável e 1 é um programa sem `main`. Destes 138, 46 usam concorrência, 35 usam IA ou dados e 57
só usam o resto da linguagem e da biblioteca. Antes da F4 (`70d61e41`) eram 10 em 148. O detalhe está no [AEP-0079](../aep/AEP-0079.md#medição-de-partida).

## Decisão

### 1. Alargar o âmbito, sem trocar de identidade

A Ayize passa a servir para escrever ferramentas, serviços, bases de dados, *runtimes* e bibliotecas nativas. IA e dados
continuam a ser o centro. *Kernels* de sistema operativo e microcontroladores **ficam de fora** desta decisão; o
AEP-0082 diz o que os reabriria.

### 2. Uma linguagem, dois regimes de memória

- **Gerido, por omissão:** o que existe hoje. Nenhum programa actual muda.
- **Com dono, quando se pede:** um tipo `own` tem um só dono, move-se em vez de se partilhar, e empresta-se com `ref`. O
  compilador prova que não há uso depois de libertar nem escrita partilhada.

Os *lifetimes* existem e são verificados, mas infere-se quase tudo. Só se escrevem quando uma função devolve um
empréstimo e há mais do que uma origem possível.

### 3. O nativo passa a ser o caminho normal

O interpretador continua a definir o resultado certo, e a servir o REPL. O que se distribui passa a ser nativo, e uma
função que não compile é um defeito com número, e não uma categoria.

### 4. Efeitos na assinatura

`needs` diz que serviços do mundo uma função usa. Também serve de fronteira ao código inseguro: não há uma palavra
`unsafe`, há `needs Unsafe`.

### 5. O que vem de cada linguagem

| Ideia | Origem | Decisão | Onde |
|---|---|---|---|
| Posse, movimento, empréstimo exclusivo | Rust | adaptar: só em tipos `own` | 78 |
| *Lifetimes* | Rust | adaptar: inferidos; `from` quando é ambíguo | 78 |
| Destruição determinística (`Drop`) | Rust | adoptar em `own struct` | 78 |
| Genéricos especializados por tipo | Rust | adoptar no nativo | 80 |
| `Send`/`Sync` | Rust | adaptar: propriedade inferida, sem nome na superfície | 81 |
| `unsafe` | Rust, Blood | adaptar: serviço `Unsafe` | 82 |
| *Traits* | Rust | rejeitar: os contratos chegam (LE-009) | — |
| `async`/`await`, macros | Rust | rejeitar, como até aqui (LE-005, LE-001) | — |
| Serviços na assinatura (`needs`, `provide`) | Blood | adoptar | 77 |
| Empréstimo por omissão nos parâmetros | Blood | adaptar: na chamada nada se escreve para ler | 78 |
| Refinamentos (`where self >= 1`) | Blood | adoptar, com predicados limitados | 80 |
| Erros na assinatura (`fails`) | Blood | rejeitar: já há `Result<T, E>` e `?` | — |
| Tarefas estruturadas | Blood | já existe: `task.scope` | 81 |
| Uma primitiva, muitos núcleos, canais | Go | completar | 81 |

A Blood é pré-alfa e muda sem compatibilidade. Serve de fonte de ideias, e não de prova de que funcionam. A leitura foi
feita na [documentação do ramo `dev`](https://github.com/anomalyco/blood/tree/dev/docs/guide) a 2026-12-31.

### 6. O que se promete sobre desempenho

O pedido é igualar ou superar Go e Rust. A Ayize usa o LLVM, tal como o Rust: para o mesmo algoritmo, o tecto é o mesmo.
**Paridade é uma meta realista; superioridade geral não é, e não se promete.** Pode haver vantagem em casos concretos,
quando o compilador sabe mais (sem alias em `mut ref`) ou a biblioteca faz melhor (tensores).

| Meta, na mesma máquina | Limiar |
|---|---|
| CPU, cada programa da suite | ≤ 1,3× o melhor de Go e Rust |
| CPU, média geométrica da suite | ≤ 1,1× o melhor de Go e Rust |
| Tarefas e canais | ≤ 1,5× o Go |
| Pico de memória, em código com dono | ≤ 1,2× o Rust |

Uma frase «mais rápida do que» só se escreve com um programa medido e uma entrada em
[`claims.toml`](../claims.toml) (LE-020). As verificações de *overflow* e de limites ficam sempre ligadas.

## Ordem e portões

```
AEP-0043 F4 ─> AEP-0043 F5 ─> 80 F1-F2 ─> 79 ─┬─> 81
     │                                        └─> 78 ─> 82
     └─> 77 (independente das outras)
```

| Portão | Passa quando | Sem ele não começa |
|---|---|---|
| S0 ✅ | a F4 do AEP-0043 está na `develop`, e a cobertura nativa foi medida depois dela (2026-12-31) | nada disto |
| S1 | ≥ 60 % dos programas da conformance sem concorrência nem IA compilam para nativo, com o mesmo resultado (hoje 11 de 68) | 78 e 81 |
| S2 | um protótipo do verificador de empréstimos (P-OWN-1, no AEP-0078) cumpre os critérios | o resto do 78 |
| S3 | `spawn`, canais e `select` no nativo, com os limiares do AEP-0081 | qualquer afirmação sobre concorrência |
| S4 | um programa de sistemas real, escrito em Ayize, fica dentro das metas | mudar a declaração pública |

Cada fase de cada AEP continua a precisar de aprovação própria.

## Alternativas rejeitadas

- **Posse em toda a linguagem, como no Rust.** Uma só regra, mas parte todos os programas, o REPL e o estilo de quem
  escreve ciência de dados. Continua a valer o que o LE-004 disse sobre a aprendizagem.
- **Só optimizar a contagem de referências, sem posse na superfície** (a adenda do LE-003). É a opção mais barata, e
  deve fazer-se na mesma. Não chega para sistemas: não garante a ausência de contagem nem a de cópias, e não exprime um
  *buffer* emprestado.
- **Manter o âmbito.** Preserva o foco em IA. É a escolha certa se faltar capacidade para manter tudo isto; ver os
  riscos.
- **Uma linguagem de sistemas à parte.** Duas gramáticas, dois compiladores e dois ecossistemas.

## Consequências

**Ganha-se** uma linguagem em que o caminho quente se escreve na própria Ayize, e não em Rust dentro da stdlib; testes
sem rede nem relógio; e dependências cujo acesso ao mundo se vê.

**Paga-se:**

- superfície maior: `needs`, `provide`, `own`, `ref`, `move`, `from`, `where`. Nenhuma palavra se reserva em todo o lado;
- dois regimes de memória para explicar, e uma fronteira entre eles;
- um verificador de empréstimos para manter, que é um projecto em si;
- menos atenção para os ADR 0003 a 0009, que são os da IA.

## Riscos

| Risco | O que o limita |
|---|---|
| A linguagem fica grande demais e perde o princípio 1 | os portões; os AEPs 77 e 80 valem sozinhos, mesmo que se pare aí |
| O verificador aceita um programa inseguro | P-OWN-1 com programas negativos e *fuzzing* antes da superfície |
| O interpretador e o nativo divergem | a conformance corre nos dois, e bloqueia a CI |
| Prometer desempenho que não se mede | secção 6 e `claims.toml` |

## Critério de aceitação

1. Os cinco portões, por ordem.
2. Nenhum programa da conformance sem `own` muda de resultado.
3. O programa do S4 é um servidor de chave-valor com registo em disco, comparado com versões equivalentes em Go e Rust,
   com os dados publicados.
4. Até ao S4, o `README.md` e a documentação não chamam à Ayize uma linguagem de sistemas.

## A decidir

1. Aceitar o alargamento do âmbito (secção 1), ou ficar pelos AEPs 77, 79, 80 e 81, que valem sem ele.
2. Aceitar dois regimes de memória (secção 2).
3. A prioridade face aos ADR 0003 a 0009.
