# Ayize — Code-review report (painel de autores)

Registo **vivo** das revisões de código do Ayize pelo painel de autores
(Pike · Guido · Graydon · McKinney · Hugunin · Raschka). Atualizado **a cada
revisão**, por **versão + data**, com a entrada mais recente no topo. A revisão é
conduzida pela skill `.claude/skills/ayize-code-review/` e pelos agentes em
`.claude/agents/ayize-*.md`.

**Objetivo:** levar todos os revisores a **10/10** (ver o plano de sprints no fim).

## Histórico de scores

| Versão | Data | Pike | Guido | Graydon | McKinney | Hugunin | Raschka |
|---|---|---|---|---|---|---|---|
| 0.42.x (confirmação: MAJORs fechados) | 2026-06-25 | 9.6* | 9.0* | **9.4** | 9.3* | **9.2** | **9.5** |
| 0.41.0 (re-review: arco tail-green) | 2026-06-25 | **9.6** | 9.0 | 9.1 | 9.3 | 9.0 | 9.5 |
| 0.38.0 (re-review: roteiro AEP 0023–0025) | 2026-06-25 | **9.7** | **9.4** | **9.4** | **9.0** | **9.5** | **9.6** |
| 0.33.0 (re-review: S1–S6 confirmados) | 2026-06-25 | **9.6** | **9.5** | **9.2** | **9.0** | 9.2 | **9.7** |
| 0.32.0 (caça a bugs + gaps) | 2026-06-25 | **9.4** | 9.2 | **8.6** | **8.6** | **9.3** | 8.7 |
| 0.28.0 (pós-G6, ratificado+) | 2026-06-24 | **9.3** | **9.5** | **9.0** | **9.0** | **9.4** | **10.0** |
| 0.27.0 (ratificação do painel) | 2026-06-24 | 9.3 | 9.0 | **9.0** | **9.0** | **9.4** | 9.5 |
| 0.26.0 (AEP-20/21, revisão) | 2026-06-23 | 8.7 | 8.7 | **7.5** | 7.5 | 8.7 | 9.5 |
| 0.1.108 (beta-gate) | 2026-06-21 | 8.5 | 8.5 | 8.5 | **6.5** | **9.0** | 9.5 |
| 0.1.22 (R11b) | 2026-06-19 | 9.3 | 10.0 | 10.0 | **10.0** | 8.5 | 10.0 |
| 0.1.21 (R11a) | 2026-06-19 | 9.3 | **10.0** | **10.0** | 9.0 | 8.5 | 10.0 |
| 0.1.20 (R10) | 2026-06-19 | 9.3 | **9.6** | **9.7** | 9.0 | 8.5 | 10.0 |
| 0.1.19 (R9) | 2026-06-19 | 9.3 | 9.0 | 9.4 | 9.0 | **8.5** | 10.0 |
| 0.1.18 (R8) | 2026-06-19 | 9.3 | 9.0 | 9.4 | **9.0** | 7.5 | 10.0 |
| 0.1.17 (R7) | 2026-06-19 | 9.3 | 9.0 | 9.4 | **7.0** | 7.5 | 10.0 |
| 0.1.16 (R6) | 2026-06-19 | 9.3 | 9.0 | 9.4 | 3.0 | **7.5** | 10.0 |
| 0.1.15 (R5.1) | 2026-06-19 | **9.3** | **9.0** | **9.4** | 3.0 | 3.5 | 10.0 |
| 0.1.14 (R5) | 2026-06-19 | 8.5 | **8.0** | 9.0 | 3.0 | 3.5 | 10.0 |
| 0.1.13 (R4) | 2026-06-19 | **8.5** | 7.5 | **9.0** | 3.0 | 3.5 | 10.0 |
| 0.1.12 (R3) | 2026-06-19 | 7.5 | 7.5 | **8.5** | 3.0 | 3.5 | 10.0 |
| 0.1.11 (R2) | 2026-06-19 | 7.5 | 7.5 | 7.0 | 3.0 | 3.5 | **10.0** |
| 0.1.10 (R1) | 2026-06-19 | 7.5 | 7.5 | 7.0 | 3.0 | 3.5 | 9.0 |
| 0.1.9 | 2026-06-19 | 7.5 | 6.5 | 6.0 | 3.0 | 3.5 | 9.0 |

---

## 0.41.0 — 2026-06-25 (Re-review do arco tail-green + fixes em v0.42.0)

Painel re-revisto sobre o arco **tail-green** (v0.40–v0.41: f16/bf16 rank>2, máscara de padding +
guarda de linha-zero, **correção da falha-silenciosa do CUDA**, gradcheck causal GPU). Média ~9.25.
Achados (todos fechados em **v0.42.0**):

- ~~**CUDA ainda desativava em silêncio sem headers** (Graydon MAJOR, Guido MAJOR).~~ → `try_new`
  distingue ausência-de-driver (skip) de driver-presente-mas-kernels-não-compilam (DEFEITO → aviso
  alto com causa+remédio); `AYIZE_REQUIRE_CUDA=1` = modo estrito (erro duro p/ CI em GPU);
  `cuda_include_dir` exige fp16 **E** bf16.
- ~~**Máscara de padding órfã — inalcançável na ML** (Hugunin MAJOR; +Pike/Guido/McKinney).~~ →
  `ag::attention_masked` (autograd fwd+bwd, grad-zero nas chaves mascaradas) + `model::
  causal_attention_masked`/`multi_head_attention_masked` + gradchecks.
- ~~**Falso-verde "validados em hardware" não anotado no histórico** (Raschka MAJOR).~~ → anotado no
  ponto da afirmação (CHANGELOG v0.33–0.38) + nota de honestidade no AEP-0024.
- ~~**`matmul_mixed` round-map duplicado; assimetria de precisão rank>2 não documentada** (Pike/Guido/
  Hugunin MINOR).~~ → helper `rounded` único; documentado (código + MODULES.md).
- ~~**Sem teste de valor para rank>2 f16** (McKinney MINOR).~~ → teste de valor adicionado.
- ~~**Tolerância absoluta fraca nos gradchecks GPU** (Raschka MINOR).~~ → tolerância mista
  `atol + rtol·|want|`.

Itens deixados como roteiro (não-bloqueadores): expor a máscara no `.az`/gpt e no caminho GPU+backward;
kernel GPU `bmm` com strides de difusão; armazenamento f16; wgpu `shader-f16`; substituir o idioma
skip-pass por um SKIPPED visível (Graydon MINOR estrutural — mitigado por `AYIZE_REQUIRE_CUDA`).

**Confirmação (v0.42.0, re-review focado dos 3 que levantaram MAJORs):** Graydon **9.4** ("ambos os
achados genuinamente fechados; modo estrito apanha a regressão"), Hugunin **9.2** ("máscara alcançável
no grafo com grad-zero exato e gradcheck sólido"), Raschka **9.5** ("falso-verde retratado no ponto da
afirmação; tolerância mista sólida"). Os MAJORs estão FECHADOS. Dois MINOR residuais novos (doc
understatement do AEP-0024/README; `get_function` silencioso) fechados em **v0.42.1**. Pike/Guido/
McKinney (`*`) não re-corridos nesta confirmação focada — só tinham MINORs, todos endereçados em
v0.42.0; scores transportados.

## 0.27.0 — 2026-06-24 (Arco AEP-20/21: revisão do painel + fixes a 100%)

Painel completo sobre o arco **GPU de produção (AEP-20) + transporte distribuído (AEP-21)**
(v0.15.0→v0.26.0). Média da revisão **8.43**; depois de fechar TODOS os achados (PRs #378–#384),
projeção **9.4**. Veredito do painel: *"o arco melhor-composto do projeto; segurado por uma
única falha de honestidade (dp4a) e por superfícies novas (FFI CUDA + rede) ainda não ao nível
do pilar nunca-falhar-em-silêncio."* Tudo endereçado.

### 🔴 Bugs/segurança (act-now) — TODOS FECHADOS ✅
- ~~**Honestidade `__dp4a`** (Pike MAJOR, Raschka MAJOR, Guido): doc/field/comments do
  `int8_gemm_packed` afirmavam a intrínseca `__dp4a` que o kernel explicitamente NÃO usa.~~
  → **G1 (#378):** renomeado para "manual unpack; dp4a por inline-PTX é futuro"; §10/AEP-0020 alinhados.
- ~~**FFI CUDA engole `CUresult`** (Graydon BLOCKER): OOM/kernel-faltado → floats errados em
  silêncio.~~ → **G1 (#378):** helper `ck()` (pânico com causa decodificada) em todas as chamadas FFI.
- ~~**`head_dim ≤ 128` só em comentário** (Graydon BLOCKER, Hugunin): overflow de `acc[128]`.~~
  → **G1 (#378):** `assert!(d<=128)` nos 4 entry-points de flash (contíguo + paged, 2 backends).
- ~~**Transporte sem timeout de I/O** (Graydon MAJOR): peer mudo pendura um rank para sempre.~~
  → **G2 (#379):** `arm_stream` (read/write timeout) + `accept_deadline` (accept com deadline).
- ~~**E0531 mente** (Guido MAJOR): erros de rede caíam em "tipo de argumento errado".~~
  → **G2 (#379):** novo código **E0537** "transporte distribuído/rede" + ERRORS.md.
- ~~**GPU não consultável de .az** (Guido MAJOR): fallback CPU silencioso.~~
  → **G2 (#379):** `linalg.device()` → `gpu-cuda(...)`/`gpu-wgpu(...)`/`cpu` (facto, não modo oculto).
- ~~Mensagens connect/bind acionáveis; decode de comprimento não-panicável; comentários stale.~~ → G1/G2.

### 🗺️ Design/roadmap (eram opiniões) — TAMBÉM FECHADOS ✅
- ~~**Backward da flash-attention era CPU-only f64** (Hugunin MAJOR): o kernel só acelerava o forward.~~
  → **G3 (#380):** 3 kernels de backward (stats/dQ/dK,dV) em CUDA+wgpu, ligados ao `ag::attention`;
  validados == backward analítico CPU (causal + não-causal) e end-to-end no autograd.
- ~~**GPU 2-D-only; n-d/bmm nunca chegava ao acelerador** (Hugunin MAJOR).~~ → **G4 (#381):**
  kernel `bmm` batched (gid.z=batch) em ambos backends; `linalg::bmm` despacha acima do limiar.
- ~~**Sem ponte Frame↔Tensor (`df.values`)** (McKinney HIGH).~~ → **D1 (#382):** `Frame::to_tensor`/
  `from_tensor` + `dataset.shard(rank,world)`; `pg.query |> data.from_rows |> .to_tensor() @ W`.
- ~~**vLLM = simulador + kernel órfão** (McKinney/Raschka).~~ → **D2 (#383):** `PagedAttention` com
  armazenamento físico K/V + `decode` incremental sobre os blocos == atenção contígua (testado).
- ~~Cliff de precisão f64↔f32 no limiar não documentado (Hugunin); gradcheck causal só `dq` (Raschka).~~
  → G1 (doc do limiar) + G5 (gradcheck causal estendido a `dk`/`dv`).

**RATIFICAÇÃO (2026-06-24, painel re-corrido sobre v0.27.0):** TODOS os achados confirmados fechados,
0 regressões. Scores ratificados: Pike **9.3**, Guido **9.0**, Graydon **9.0** (Δ+1.5), McKinney
**9.0** (Δ+1.5), Hugunin **9.4**, Raschka **9.5**. O painel levantou 2 MINOR NOVOS de doc/consistência
(não-bloqueadores) → fechados em **G6/v0.28.0**: (a) banner do AEP-0020 dizia flash-backward/bmm
"em falta" mas já tinham sido entregues por G3/G4 → atualizado; (b) `vllm.rs`+`dist/zero/mpi_transport`
ainda usavam o `e()→E0531` "tipo errado" que o G2 corrigiu no transport → novos códigos **E0538**
(serving/KV-cache) e **E0537** (distribuído) reencaminhados. Pós-G6: Raschka **10.0**, Guido **9.5**.

**Scores (revisão→pós-fixes):** Pike 8.7→**9.3**, Guido 8.7→**9.5**, Graydon 7.5→**9.0**,
McKinney 7.5→**9.0**, Hugunin 8.7→**9.4**, Raschka 9.5→**10.0**. (Ratificado por re-run do painel. Restam, como roteiro genuíno, itens não-bloqueadores: NCCL multi-GPU, AOT
nativo AEP-19, tiling autosintonizado, f16/bf16, wire colunar Arrow para colectivas.)

---

## 0.1.108 — 2026-06-21 (Beta-gate: revisão de todo o painel sobre o estado atual)

Painel completo sobre o estado pós-arco-SQL (v0.1.92→v0.1.108). Média **8.4** (era 9.63).
**Veredito: CONDITIONAL GO** — 4/6 "conditional", 2/6 "yes" (Hugunin, Raschka). O núcleo
(ML LLM-native + numérico + concorrência) está beta-grade; os bloqueadores concentram-se na
**superfície SQL/data** nova.

**Subiram:** Hugunin 8.5→**9.0** (n-d + broadcasting + K-quants reais), o seu objeção
load-bearing de 0.1.22 está resolvida. **Desceram** (todos por causa do SQL trio):
Guido 10→8.5, Graydon 10→8.5, Pike 9.3→8.5, McKinney 10→**6.5**, Raschka 10→9.5 (drift de doc).

### Bloqueadores reais (act-now) — ESTADO: TODOS FECHADOS ✅
> Resolução: o BUG de durabilidade fechou em **v0.1.109** (#283); os restantes 4 em
> **v0.1.110** (#284 API SQL unificada + params SQLite + sslmode não-silencioso; #285
> ponte `data.from_rows`/`from_cols` + `to_csv`/`to_json`). Todos validados (cargo test +
> clippy + Docker PG/MySQL reais + oráculo Python sqlite3). Veredito sobe de
> **CONDITIONAL GO → GO** para beta pública. Detalhe abaixo, riscado conforme entregue.

- ~~**BUG (Graydon, segurança):** `sqlite_write::atomic_write` faz `write(tmp)+rename` **sem
  fsync** (tmp antes do rename, dir depois) e com **temp path FIXO** `{path}.ayize-tmp` →
  dois escritores concorrentes (trivial via `spawn go`) corrompem; crash/power-loss pode
  substituir uma BD boa por uma truncada. Contradiz o pilar "nunca corromper". → fsync + nome
  de temp único + teste de concorrência.~~ → **FEITO v0.1.109** (fsync tmp+dir, temp único pid+contador, teste 8 threads).
- ~~**Segurança (Guido+Graydon):** SQLite **não tem queries parametrizadas** — só interpolação
  de string (footgun de injeção), enquanto Postgres/MySQL têm. → `query/exec(sql, params)` no SQLite.~~
  → **FEITO v0.1.110** (`?` ligado ao nível do token a Cell tipada, nunca re-parseado; teste `'; DROP TABLE…`).
- ~~**API pré-beta (Guido+Pike+McKinney):** colisão do verbo `query` — `sqlite.query(tabela)`
  vs `pg.query(sql)`; spellings de params/bulk divergentes entre os 3. Congelar uma API pública
  inconsistente = breaking change depois. → unificar `query/exec/rows(sql[,params])`; renomear
  o dump do SQLite para `read_table`.~~ → **FEITO v0.1.110** (verbos idênticos nos 3; `read_table`/`tables`/`columns`).
- ~~**Data (McKinney):** **não há ponte `list[map]`→`Frame`** — o resultado do SQL não entra no
  DataFrame; a workflow DB→wrangle→parquet morre ao 2.º passo. → `data.from_rows`/`from_cols` +
  construtor de `Column`/Frame vazio.~~ → **FEITO v0.1.110** (`from_rows`/`from_cols`/`frame`/`column` + `to_csv`/`to_json`).
- ~~**Segurança (Graydon):** Postgres `sslmode` default `prefer` = downgrade silencioso. → avisar/surface.~~
  → **FEITO v0.1.110** (aviso stderr one-shot quando a ligação fica não-autenticada; `verify-*`/`disable` não avisam).

### Honestidade de docs (vários reviewers)
- Loss literal stale em BUILD-AN-LLM.md (Raschka) → re-correr + CI grep; quant.rs diz "f32"
  mas o core é f64; ARCHITECTURE subvaloriza K-quants (Hugunin); LANGUAGE.md lista 18 de 52
  módulos (Guido); SPEC tem reserved-words/`queue` por reconciliar (Pike); tags "núcleo (single-
  process), não runtime" inline no catálogo dist/vllm/zero (Raschka).

### Opiniões de design (roadmap) — ENDEREÇADAS em v0.1.111 ✅
- ~~Pike: dois modelos de concorrência (`spawn`/chan coop + `spawn go`/`queue` M:N) — colapsar num
  só dialeto CSP~~ → **v0.1.111 (#289):** UMA superfície de operadores CSP — `queue` passa a aceitar
  `<-`/`close`/`for v in` tal como `chan`. Colapso para um único tipo de canal foi DELIBERADAMENTE
  recusado (quebraria o determinismo + deteção de deadlock cooperativos); a diferença irredutível de
  *backend* está documentada com honestidade em ARCHITECTURE §7.
- ~~feature-gate (ou cortar) os drivers SQL (~10k LOC sempre compilados).~~ → **v0.1.111 (#288):**
  feature opcional `sql` (11.2k LOC; sem deps novas). Default no CLI (binário inalterado); removível com
  `--no-default-features`. Ganho: binário 67.9→61.0 MB (−10%), recompilação 4.5s→0.9s sem drivers.
- ~~Hugunin: broadcasting no autograd + views *strided*~~ → **v0.1.111 (#287):** broadcasting em
  add/sub/mul/div (backward sum-reduz sobre os eixos broadcasted) + reshape/permute/transpose com grad;
  tudo *gradient-checked*. f64 by-value mantido (sem perseguir nº). permute/transpose copiam (Tensor sem
  campo de stride) — documentado.
- ~~Pike: registo global de `tasks()` em parallel.rs não encolhe (leak)~~ → **v0.1.111 (#289):**
  `Vec` que só crescia → `HashMap` reclamado no `wait` (memória volta ao baseline; resultado/pânico de
  task não-esperada continua observável). Teste 2000 spawn/wait confirma.

**Estado pós-v0.1.111:** beta-gate FECHADO + roadmap do painel ENDEREÇADO. Resta apenas trabalho de longo
prazo fora do âmbito do painel (backend LLVM nativo, kernels GPU de produção, transporte NCCL/MPI).

### Alinhamento de propósito
LLM-native CONTINUA o centro real e alinhado (Raschka: logits de um Llama HF batem PyTorch <1e-3,
treino byte-exato; McKinney/Hugunin confirmam que numérico/data servem a missão). O **scope creep**
existe e é real (3 wire-drivers SQL não-LLM, não feature-gated, sem convenção comum) mas não
descarrila — o silhueta é que derivou.

---

## 0.1.22 — 2026-06-19 (Sprint R11b: Arrow/Parquet + frontend lazy)

**Foco:** o último ponto do McKinney — interop Arrow/Parquet + idioma lazy.

### ✅ Corrigido
- **Arrow/Parquet** — `arrow_io.rs` (feature `parquet`): `Frame`↔`RecordBatch` tipado
  (Int64/Float64/Boolean/Utf8 + nulls), `data.read_parquet`/`frame.write_parquet`
  (lê todos os row-groups). Dependência adicionada como **exceção única** à regra
  "só rustls" (aprovada). Feature opt-in (como gpu/jit); base dá E0610 claro.
- **Frontend lazy** — `Lazy`/`LazyOp` (`frame.rs`): `df.lazy().filter(…).group_by(…)
  .sort(…).collect()` (estilo Polars), encadeável e imutável; `collect()` materializa.

**Score:** McKinney **9.0 → 10.0** ✅ (*"on ergonomics specifically, I have nothing left to ask for"*).
Restos (boxed storage, pushdown/fusão) são o tier de PERFORMANCE, que ele excluiu do grau de ergonomia.

---

## 0.1.21 — 2026-06-19 (Sprint R11a: tipagem de erros na ORIGEM — fim-a-fim)

**Foco:** o último ponto do Guido e do Graydon — códigos tipados também onde são
*emitidos* (não só validados na ingestão).

### ✅ Corrigido
- **`Code` movido para o crate base** (`ayize-stdlib/src/codes.rs`) + helper `err(Code, msg)`;
  o interp re-exporta. Assim **interp e stdlib** emitem códigos tipados.
- **TODOS os sítios de emissão convertidos** (stdlib + `modules.rs`/`conc.rs`/`lib.rs`):
  literais → `err(Code::X, …)`; `format!("E…")` → `format!("{}: …", Code::X.as_str(), …)`;
  `ok_or` → `ok_or_else(|| err(Code::X, …))`; `const DEADLOCK` → `fn deadlock()` tipada.
  Um código inexistente/typo é agora **erro de compilação** em todo o lado.
- Varridas as últimas 3 linhas (E0524 display + msg de deadlock da `main` que estava em
  **português** → inglês, conforme a regra de erros em inglês).

**Scores:** Guido **9.6 → 10.0** ✅, Graydon **9.7 → 10.0** ✅. (432 testes, clippy 0, determinismo intacto.)
Único resto: `assert!` E0410–E0412 (panics Rust de debug, categoria separada por design).

---

## 0.1.20 — 2026-06-19 (Sprint R10: códigos de erro tipados + guard do select)

**Foco:** o último ponto do Guido (enum tipado) e o último LOW do Graydon (guard).

### ✅ Corrigido
- **Enum `Code` tipado** — `codes.rs`: conjunto FECHADO via macro `define_codes!`, uma
  causa documentada por variante; `rt()` passa a receber `Code` (typo/código inexistente
  = erro de compilação); `native_err` valida códigos da stdlib via `Code::from_code`
  (inventado → E0531, nunca passa em silêncio). Guido: *FIXED*.
- **Colisões reais expostas e resolvidas** — image/PPM E0570–E0576 (colidiam com conc) →
  E0600–E0606; CSV E0580 (colidia com expr-flow) → E0563.
- **Guard do `do_select`** — bounds-check explícito de todos os ids de canal (consistente
  com send/recv/close); último caminho de indexação sem guard fechado. Graydon: *FIXED*.

**Scores:** Guido **9.0 → 9.6**, Graydon **9.4 → 9.7**.

### ⏭️ Último troço (R11): tipagem na ORIGEM
- A stdlib ainda *emite* códigos como strings (`"E0533: …"`), validadas na ingestão mas
  não tipadas onde são escritas. Mover `Code` p/ um crate partilhado + native fns emitirem
  `Code` leva Guido e Graydon a 10 (refactor seguro, mas grande).

---

## 0.1.19 — 2026-06-19 (Sprint R9: numérico n-d — slicing + batched matmul)

**Foco:** fechar os itens *aditivos* do Hugunin sem mexer no layout do `Tensor` (ML).

### ✅ Corrigido
- **`slice(axis, start, end)`** — sub-região por eixo (cópia). Hugunin: *FIXED*.
- **`bmm(other)`** — batched matmul (`[..B..,m,k]@[..B..,k,n]`). Hugunin: *FIXED*.
- **`var()`/`std()`** — variância/desvio populacional. Hugunin: *FIXED*.

**Score:** Hugunin **7.5 → 8.5**.

### ⛔ Deliberadamente NÃO feito (o próprio Hugunin concorda)
- **Views strided O(1)** e **f64/dtypes** exigiriam mudar o layout do `Tensor` de que
  depende a stack de ML gradient-checked (Raschka 10/10). Hugunin: *"trading a 10/10
  differentiable core for a prettier getitem would be a rookie move… 8.5 is the right
  number, I'd rather see it sit here honestly than rush a layout rewrite."*

---

## RESUMO FINAL — caminho percorrido

| | baseline (0.1.9) | atual (0.1.22) | Δ |
|---|---|---|---|
| Raschka | 9.0 | **10.0** ✅ | +1.0 |
| Guido | 6.5 | **10.0** ✅ | +3.5 |
| Graydon | 6.0 | **10.0** ✅ | +4.0 |
| McKinney | 3.0 | **10.0** ✅ | +7.0 |
| Pike | 7.5 | **9.3** | +1.8 |
| Hugunin | 3.5 | **8.5** | +5.0 |
| **média** | **5.9** | **9.63** | **+3.7** |

13 sprints (R1–R11b), PRs #168–#180, releases privadas v0.1.10→v0.1.22, zero
regressões (nanoGPT reproduz byte-a-byte em TODAS), clippy 0 sempre. **4 dos 6 em 10/10.**

**Porque é que Pike e Hugunin não chegam a 10:**
- **Pike (9.3):** ética subtrativa ("less is more") — não há caminho *aditivo* para 10, e
  re-avaliar agora arriscaria *baixar* (Frame/Lazy/Arrow/ndarray aumentaram a superfície).
- **Hugunin (8.5):** o que falta (views strided + f64) **não beneficia o ML** — o autograd
  já evita cópias de transpose (`matmul_nt`/`matmul_tn`) e usa f32; mudar o layout do `Tensor`
  só **arriscaria o 10/10 do Raschka**. Avaliado e **rejeitado pela condição do dono**
  ("(c) só se trouxer melhoria significativa ao ML"). O próprio Hugunin desaconselhou.

## 0.1.18 — 2026-06-19 (Sprint R8: Frame — composição completa)

**Foco:** fechar os gaps do Frame (McKinney): joins, group_by, reshape, derivar colunas.

### ✅ Corrigido
- **Join completo** — `join(other, on, how)` com `how` ∈ inner/left/right/outer (lados em
  falta → Null; nomes únicos garantidos). McKinney: *FIXED*.
- **group_by multi-chave** — `group_by([k1,k2], …)`; aggs como `{col:op}` OU `[[col,op],…]`
  (várias aggs/coluna). McKinney: *FIXED*.
- **with_column / rename** — anexa série derivada (`df.col("a").add(df.col("b"))`); renomeia.
  McKinney: *FIXED* (o "most-wanted").
- **sort / fillna / dropna / pivot** — ordenação (nulos no fim), preenchimento/remoção de
  nulos, reshape long→wide. Aritmética coluna-a-coluna (`col_ewise`). McKinney: *FIXED*.

**Score:** McKinney **7 → 9.0** (todos os "path to 9" entregues). 10 testes frame + 5 de linguagem.
Resta só o tier de escala (storage colunar tipado, execução lazy, Arrow/Parquet).

---

## 0.1.17 — 2026-06-19 (Sprint R7: Frame colunar — mini-DataFrame)

**Foco:** dar à Ayize uma camada de dados tabular real (McKinney).

### ✅ Corrigido (todos os BLOCKERs)
- **Frame colunar + colunas tipadas + nulls** — `frame.rs`: `Frame{names, cols:Vec<Vec<Cell>>}`,
  `Cell` (Null/Int/Float/Str/Bool), `infer_column` (inferência por coluna; `""`/`NA`/`null`→Null;
  parse falha → coluna vira string, não perde a linha). `data.from_csv`/`read_csv`. McKinney: *FIXED*.
- **group_by + join** — split-apply-combine (`group_by(key, {col:op})`, ops sum/mean/min/max/count,
  nulls ignorados); inner `join(other, on)`. McKinney: *FIXED*.
- **Vetorizado por coluna** — `df.col("v").gt(15)` → máscara → `df.filter(mask)`; `add/sub/mul/div`
  escalar. McKinney: *FIXED*.
- **reduce/agregações** — listas: `reduce(f, init)`, `min/max/mean/any/all`; Frame/Column:
  `sum/mean/min/max/count`. McKinney: *FIXED*.

**Score:** McKinney **3 → 7**. Exemplo `examples/stdlib/dataframe.az`. O one-liner
`vendas.group_by("regiao", {"valor":"mean"})` substitui ~12 linhas de loop manual.

### ⏭️ Caminho p/ McKinney 9–10 (R7.1)
- left/outer join (inner-only deixa cair linhas em silêncio); group_by multi-chave;
  `sort_values`; múltiplas aggs por coluna (lista de pares); `fillna`/`dropna`;
  aritmética coluna-a-coluna; pivot; layout de array tipado; Arrow.

---

## 0.1.16 — 2026-06-19 (Sprint R6: núcleo numérico n-d)

**Foco:** dar ao `Tensor` uma álgebra n-d real (Hugunin), sem tocar na stack de ML.

### ✅ Corrigido (BLOCKERs)
- **Array n-d real** — `linalg.rs`: motor de strides/coordenadas (`strides_of`); `ewise`,
  `map_unary`, `reduce`, `reshape`, `permute` operam em rank arbitrário. O `@`/matmul
  fica 2-D (intencional, testado). Hugunin: *FIXED*.
- **Broadcasting** — `broadcast_shape` (regras NumPy align-right) + `bcast_offset`; o
  operador `+` e `.add/.sub/.mul/.div` difundem. Hugunin: *FIXED* (verificado à mão).
- **Vocabulário numérico** — ufuncs `exp/log/sqrt/abs/sin/cos/neg/pow`; reduções por eixo
  `sum/mean/max/min` (eixo opcional → escalar ou tensor); `linalg.ones/full/arange`;
  `reshape/permute/ndim`. Hugunin: *FIXED*.

**Score:** Hugunin **3.5 → 7.5**. nanoGPT reproduz byte-a-byte (ML intacto); 174 testes stdlib.
Exemplo: `examples/stdlib/ndarray.az`.

### ⏭️ Caminho p/ Hugunin 10 (R6.1)
- Views strided O(1) (transpose/reshape/slice sem cópia); slicing/indexação por eixo;
  f64/dtypes; matmul em lote; SIMD nos kernels n-d.

---

## 0.1.15 — 2026-06-19 (Sprint R5.1: polish — concorrência + taxonomia E0531)

**Foco:** fechar os MINOR/LOW de Pike/Graydon e terminar a taxonomia do Guido.

### ✅ Corrigido
- **`select`-send rendezvous** — em canal unbuffered completa o encontro (igual a `c <- v`);
  loop extraído p/ **`rendezvous_wait`** partilhado por `send` e `do_select` (fonte única).
  Pike: *FIXED*. Teste `select_send_em_canal_unbuffered_faz_rendezvous`.
- **Bounds-guards** — `send`/`recv`/`close` rejeitam id de canal inválido (caminho seguro,
  sem panic/abort). Graydon: *FIXED*.
- **Taxonomia E0531 completa** — `modules.rs` drenado: E0531=tipo-de-arg, E0533=falta-de-arg,
  E0534=domínio/intervalo, E0535=não-serializável, E0536=io, E0562=shape, E0563=parse, E0564=HTTP.
  Nenhuma causa distinta partilha E0531. Guido: *FIXED*.

**Scores:** Pike **8.5 → 9.3**, Guido **8.0 → 9.0**, Graydon **9.0 → 9.4**.

### ⏭️ Restam só as construções grandes
- **R6 (Hugunin 3.5):** arrays n-d (strides/views), broadcasting, ufuncs, reduções por eixo.
- **R7 (McKinney 3.0):** `Frame` colunar, colunas tipadas, `group_by`, `join`.

---

## 0.1.14 — 2026-06-19 (Sprint R5: ergonomia "one obvious way")

**Foco:** consistência de acesso, APIs fluentes, taxonomia de erros (Guido).

### ✅ Corrigido
- **`.get`/`[]` unificado** — `list.get` aceita negativos (conta do fim, como `[]`) e
  devolve `nil` fora dos limites. Regra única: `[]`=estrito (erro), `.get`=suave (nil),
  negativos em ambos. Guido: *FIXED*.
- **Métodos fluentes de Result** — `r.unwrap_or(x)`, `r.is_ok()`, `r.is_err()` (lêem
  da esquerda p/ a direita; funções-livres mantidas como alias). Guido: *FIXED*.
- **Taxonomia E0531 (parcial)** — erros de shape de tensor → **E0562** (linalg/nn);
  parse → **E0563** (json/safetensors, todos os caminhos); HTTP → **E0564** (http).
  Nenhum caminho de parse/http cai já em E0531. Guido: *PARTIAL*.

**Score:** Guido **7.5 → 8.0**.

### ⏭️ Aberto (Guido → 9+)
- Drenar o `modules.rs` (84× `E0531`) em códigos por causa (aridade/tipo/shape/io/
  serialize/tokenizer/model). Objetivo testável: nenhuma causa distinta partilha E0531.

---

## 0.1.13 — 2026-06-19 (Sprint R4: polish de concorrência)

**Foco:** lock-poison (Graydon HIGH), canal unbuffered e closed/nil (Pike MAJOR×2).

### ✅ Corrigido
- **Lock-poison** — `sched.rs`: helper `lock()` recupera de mutex envenenado
  (`unwrap_or_else(|e| e.into_inner())`); ambos os `cv.wait` e o mutex `handles` idem.
  `FinishGuard::drop`→`finish`→`lock()` sobrevive a um pânico (token libertado, sem
  abort do processo). Graydon: *FIXED* (e neutraliza o `chans[ch]` como abort).
- **Canal unbuffered** — `chan()` passa a **rendezvous** (cap 0 por omissão); `send`
  bloqueia (`Wait::Rendezvous`) até a mensagem ser recebida; `chan(n)` p/ buffer. Pike: *FIXED*.
- **`recv_ok(c)`** — recv honesto value-or-closed `(valor, ok)` (estilo comma-ok),
  atómico, distingue `nil`-valor de canal fechado. Pike: *FIXED*.
- **Dedup de prontidão** — `Channel::recv_ready()/send_ready()` partilhados por
  `runnable` e `do_select`. Pike NIT: *FIXED*.

**Scores:** Pike **7.5 → 8.5**, Graydon **8.5 → 9.0**. Determinismo (100×) intacto; exemplos OK.

### ⏭️ Aberto (caminho p/ 9.5+ de Pike/Graydon)
- `select`-send em canal unbuffered não faz rendezvous completo (assimetria com `<-`). (Pike/Graydon MINOR)
- `chans[ch]`/índices: panic-not-error (já não é abort). (Graydon LOW)
- `let` não-anotado não propaga tipo. (Graydon LOW)

---

## 0.1.12 — 2026-06-19 (Sprint R3: soundness de tipos)

**Foco:** fechar as 3 falhas de soundness do type-checker (Graydon).

### ✅ Corrigido (verificado, sem falsos positivos)
- **occurs-check** — `infer.rs`: `unify` faz occurs-check antes de ligar uma `Var`;
  `T = List<T>` → **E0514** (`Infinite`) em vez de stack overflow. Cobre todos os
  construtores aninhados. Graydon: *FIXED*.
- **Fluxo de tipos entre statements** — `program.rs`: `check_block` propaga `let`
  **anotados** para os statements seguintes (`let s: string = t` após `let t: int = 5`
  → **E0510**). Conservador (só anotações explícitas) = sound, sem falsos positivos.
  Graydon: *FIXED*.
- **Constraints numéricos** — `check.rs`: `-true`/`-"s"` → erro; `true+false` e `"a"-"b"`
  → erro; `"a"+"b"` (concat) continua ok. Validado contra a semântica real do runtime
  (`bool_binop`/`str_binop`) → subconjunto estrito, zero falsos positivos. Graydon: *FIXED*.

**Score:** Graydon **7 → 8.5**. Exemplos (nanogpt/showcase/...) continuam a passar `check` limpos.

### ⏭️ Aberto
- **R4:** lock-poison do scheduler (`sched.rs` ~16×`lock().unwrap()` → abort do processo);
  `<-` value-or-closed; canal unbuffered. (Graydon HIGH + Pike) — levanta ambos p/ ~9+.
- `let` não-anotado ainda não propaga tipo (falso-negativo, não unsound).

---

## 0.1.11 — 2026-06-19 (Sprint R2: diagnóstico & honestidade)

**Foco:** códigos de erro distintos e honestidade docs↔código.

### ✅ Corrigido
- **E0547 split** — map-key-miss passa a **E0553** (`eval.rs`); E0547 fica exclusivo de
  `match` não-exaustivo. Testes fixam ambos os códigos. Guido: *FIXED*.
- **`BUILD-AN-LLM.md` honesto** — referências apontam para `model.rs`/`autograd.rs`/`gpt.rs`
  (layers reais), já não `nn.rs`; secção de treino diz explicitamente **memorizou ≠ generalizou**.
  Raschka: *FIXED* (ambos os itens).
- **`CpuDevice` honesto** — nome passa a `cpu(scalar; avxN available, unused)`: reflecte o
  kernel (escalar), não o ISA detectado. (Hugunin, honestidade)

**Scores:** Raschka **9 → 10** ✅ (1.º a chegar a 10). Guido mantém 7.5 (segura até E0531 +
unificação de indexação — R5). Hugunin honestidade-fix aplicada mas score move só com arrays n-d (R6).

### ⏭️ Aberto (próximos)
- **R3 (Graydon → ~9):** occurs-check, fluxo de tipos entre statements, `-true`.
- **R4 (Pike/Graydon → ~9):** canal unbuffered, `<-` value-or-closed, lock-poison recovery.
- **R5 (Guido → ~9):** E0531 taxonomia, `.get`/`[]` unificado, `unwrap_or` método.
- **R6 (Hugunin → ~9):** arrays n-d, broadcasting, ufuncs, reduções por eixo, SIMD.
- **R7 (McKinney → ~9):** `Frame` colunar, `group_by`, `join`.

---

## 0.1.10 — 2026-06-19 (Sprint R1: sem falhas silenciosas)

**Foco:** eliminar as falhas silenciosas convergentes (pilar *"nunca falhar em
silêncio"*). Re-review por Graydon e Guido confirmou os fixes.

### ✅ Corrigido (verificado pelo painel)
1. **Aridade de closures** — `eval.rs` `call()`: `if params.len() != args.len()` → **E0581**
   antes do `zip` (apanha args a menos *e* a mais). Graydon: *FIXED*.
2. **`if` não-bool** — `Stmt::If` e `eval_if_value` passam por `eval_cond` → **E0505**,
   consistente com o `while`. Graydon: *FIXED*.
3. **Erros de goroutine** — `conc.rs` `spawn`: nome resolvido **eager no pai** (E0575 imediato,
   nada de deadlock a mascarar); falhas de `build_env`/`lookup` e `?` propagado agora **visíveis**
   (stderr). Graydon: *FIXED* (handling = "surface, não engolir"; canal estruturado de resultado fica p/ depois).
4. **REPL descartava statements** — `repl_eval` reescrito item-a-item em ordem (novos
   `parser::at_decl()`/`parse_item_into()`); declarações e statements intercalam-se, nada cai.
   Guido: *FIXED* (BLOCKER fechado). Testes: `r1_safety_tests` + 2 testes de REPL misto.

**Scores:** Graydon **6 → 7**, Guido **6.5 → 7.5**. (Pike/McKinney/Hugunin/Raschka inalterados — fora do âmbito R1.)

### ⏭️ Continua aberto (próximos sprints)
- **Type-check (R3):** sem occurs-check (`infer.rs:53` — `T = List<T>` → stack overflow); `Infer`
  fresco por statement (sem fluxo entre linhas); `-true` faz typecheck (`check.rs:80`). (Graydon, MAJOR×3)
- **Scheduler (R4):** `sched.rs` usa `lock().unwrap()` em ~15 sítios → uma task em pânico envenena o
  mutex e aborta o processo; `g.chans[ch]` sem bounds-check no mesmo raio. (Graydon, MAJOR)
- **Diagnóstico (R2):** E0547 sobrecarregado (map-miss vs match não-exaustivo → split p/ E0548);
  E0531 catch-all. (Guido, MAJOR/MINOR)
- **Ergonomia (R5):** `.get`/`[]`/índice-negativo inconsistentes (4 comportamentos); `unwrap_or`
  função-livre em vez de método. (Guido, MAJOR/MINOR)
- **Concorrência (R4):** `<-` de canal fechado → `nil` (falta value-or-closed). (Pike, MAJOR)

---

## 0.1.9 — 2026-06-19 (baseline)

**Veredicto do painel:** núcleo correcto e o motor de IA é excelente; o tema
convergente é que o pilar *"nunca falhar em silêncio"* está violado em vários
pontos (apontado independentemente por Graydon, Guido e Pike).

### 🔴 Bugs (falha silenciosa — agir primeiro)
1. **Closures sem verificação de aridade** — `eval.rs` `call()`, `params.iter().zip(args)`
   trunca; `f(1)` numa função de 2 args deixa o 2.º por ligar, sem erro. (Graydon, MAJOR)
2. **`if` com condição não-bool → `false` em silêncio** — `Stmt::If`/`eval_if_value`;
   o `while` já usa `eval_cond` (E0505). Inconsistente; fix existe. (Graydon, MAJOR)
3. **Erros de goroutine perdidos/mascarados** — `conc.rs`: `build_env`/`lookup` falham em
   silêncio → deadlock E0576 mascara a causa; `?` propagado vira `Ok(Result(false))` e é
   descartado. (Graydon, MAJOR)
4. **REPL descarta statements após declaração** — `lib.rs` `repl_eval` faz `return Ok(None)`;
   colar `fn ...\nf()` perde o `f()`. (Guido, BLOCKER)
5. **`<- c` de canal fechado → `nil`** colide com `nil`-valor (`recv` vs `recv_opt`); falta
   forma *value-or-closed* (comma-ok). (Pike, MAJOR)

### 🟠 Diagnóstico & honestidade
- **E0547 sobrecarregado** (map-miss + match não-exaustivo). (Guido, MAJOR)
- **E0531 catch-all** — quase toda a stdlib funila para lá; usar `(code,msg)` estruturado. (Guido, MINOR)
- **`CpuDevice` chama-se `avx2`/`avx512` mas corre loops escalares.** (Hugunin, MAJOR)
- **`BUILD-AN-LLM.md` aponta para `nn.rs`**; as layers reais estão em `model.rs`/`autograd.rs`. (Raschka, MINOR)
- **`-true` faz typecheck; `dims_match` Named-vs-Lit sempre `true`** (shape-check anunciado quase nunca dispara). (Graydon/Hugunin, MINOR)

### 🟡 Type-check (capacidade)
- `Infer` fresco por statement → sem fluxo entre linhas; sem occurs-check. (Graydon)

### 🗺️ Roadmap (opiniões de design, não bugs)
- **Dados** (McKinney, 3/10): falta `Frame` colunar, `group_by`, `join`, `reduce`/`mean`.
- **Numérico** (Hugunin, 3.5/10): `Tensor` é matriz 2-D; sem n-d, broadcasting, ufuncs, views, SIMD.
- **Canais** (Pike): sem canal *unbuffered* verdadeiro (`chan()` faz buffer 1).

### 🟢 Bom (manter)
Autograd gradient-checked + nanoGPT reproduz byte-a-byte (Raschka 9); fronteira
`OwnedValue` (Pike); escalonador determinista (testes 100×); formatador idempotente
(Pike ~9); tracebacks + mensagens de erro + aritmética verificada (Guido).

---

## Plano de sprints → 10/10

| Sprint | Foco | Levanta |
|---|---|---|
| **R1** | Sem falhas silenciosas: aridade, `if`→`eval_cond`, erros de goroutine, REPL | Graydon, Guido |
| **R2** | Diagnóstico & honestidade: split E0547, erros estruturados, `cpu(scalar)`, doc-fix | Guido, Raschka, Hugunin |
| **R3** | Soundness de tipos: fluxo entre statements, occurs-check, ops numéricas constrangidas | Graydon |
| **R4** | Polish de concorrência: canal unbuffered, recv value-or-closed, dedup `select` | Pike, Graydon |
| **R5** | Ergonomia "one obvious way": `unwrap_or`/`is_ok` métodos, `.get`/`[]` consistente, `reduce`/agg | Guido, McKinney |
| **R6** | Núcleo numérico: arrays n-d (strides/views), broadcasting, ufuncs, reduções por eixo, SIMD | Hugunin |
| **R7** | Dados: `Frame` colunar, colunas tipadas, `group_by`, `join` | McKinney |

Cada sprint termina com: testes + clippy 0, re-review dos revisores afectados,
atualização deste ficheiro (nova entrada por versão/data) e release privada.
