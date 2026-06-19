---
name: ayize-code-review
description: Run a panel code review of the Ayize language by a board of language/data/ML authorities — Rob Pike (simplicity & CSP), Guido van Rossum (readability & ergonomics), Graydon Hoare (safety & correctness), Wes McKinney (data ergonomics), Jim Hugunin (numeric core), Sebastian Raschka (ML correctness & honesty). Use when asked to review Ayize changes, a subsystem, or the whole codebase from these authors' perspectives.
---

# Ayize panel code review

Reviews Ayize code through six expert lenses, then synthesises a single prioritized report. Each reviewer is a focused subagent that only reads and reports (never edits).

## When to use
- "Review Ayize with Pike / Guido / Graydon / McKinney / Hugunin / Raschka"
- "Do a panel review of the concurrency work / the AI stdlib / this diff"
- Before tagging a release, to get an adversarial read on the new surface.

## The board (each maps to a `.claude/agents/` reviewer)

| Reviewer | Agent | Lens |
|---|---|---|
| Rob Pike | `ayize-pike` | simplicity, orthogonality, CSP concurrency, the formatter |
| Guido van Rossum | `ayize-guido` | readability, "one obvious way", error messages, the REPL |
| Graydon Hoare | `ayize-graydon` | safety, correctness, no silent failure, soundness, races/hangs |
| Wes McKinney | `ayize-mckinney` | data ergonomics — the `frame` DataFrame, `linalg` ndarray, config interop (json/toml/yaml) |
| Jim Hugunin | `ayize-hugunin` | n-d arrays, broadcasting, the `@`/tensor core, gguf dequant + LoRA numerics |
| Sebastian Raschka | `ayize-raschka` | ML/DL correctness, training loop, LoRA/DPO, reproducibility, doc honesty |

The architecture map (crate graph, value model, stdlib catalog by domain, the núcleo-vs-produção
boundary) is in [`docs/ARCHITECTURE.md`](../../../docs/ARCHITECTURE.md) — point reviewers at it so
their context matches the current surface (data/AI/scale stack, not just the old concurrency core).

## How to run it

1. **Scope.** Decide the target:
   - a **diff** (default): `cd ayize-tutor && git --no-pager diff main...HEAD` (or a PR; for a multi-PR arc use `git --no-pager diff HEAD~N`);
   - a **subsystem** — e.g. the data layer (`frame.rs` + `linalg.rs` + `stats.rs` + `json/toml/yaml.rs`), the AI stack (`autograd/nn/model/gpt.rs`), the weight/interop readers (`gguf/onnx/safetensors/dlpack.rs`), the scale cores (`dist/vllm/zero.rs`), or the concurrency core (`sched.rs` + `conc.rs`);
   - the **whole language** (point each reviewer at their area from the table + `docs/ARCHITECTURE.md`).
   State the scope to every reviewer so they don't wander.

2. **Dispatch in parallel.** Spawn the six reviewer agents at once (one message, multiple Agent tool calls), each with: the scope, the file paths in its lens, and the instruction to read the *real* code before judging and to return its findings list + Panel verdict + score. **If the `ayize-*` agent types are not registered in the harness, fall back to `general-purpose` subagents with the persona body from `.claude/agents/ayize-<name>.md` prepended to the prompt** — same six lenses, same instructions. Prefer a structured schema:
   `{ reviewer, score_out_of_10, findings: [{severity, area, issue, take, suggestion}], verdict }`.
   Reviewers must run read-only (Read/Grep/Glob/Bash); they never edit.

3. **Synthesise.** Collect all six. Then:
   - **Dedup & cross-check**: where ≥2 reviewers flag the same thing, raise its priority; where reviewers disagree, note the tension (e.g. Pike's "cut it" vs. McKinney's "add a DataFrame").
   - **Adversarially weight**: a BLOCKER survives only if it's a real correctness/safety issue (Graydon's calls carry most weight on safety; Raschka's on ML math). Demote opinion/taste to MINOR/NIT.
   - **Rank** findings by severity, then by how many reviewers raised them.

4. **Report.** Produce:
   - a one-line **panel verdict** + the six scores;
   - the **prioritized findings** (BLOCKER → NIT), each attributed to its reviewer(s) with file:line and a concrete suggestion;
   - a short **"what to do next"** (the top 3–5 actionable items);
   - explicitly separate **bugs** (act now) from **design opinions** (roadmap).

## Notes
- This is a *review*, not a change: do not edit code from the skill. Spin off fixes as separate tasks/PRs.
- Keep it honest: praise what is genuinely good; don't manufacture findings to fill a quota.
- If scoped to a diff, reviewers should weight findings in the changed lines but may flag adjacent pre-existing issues as MINOR.
