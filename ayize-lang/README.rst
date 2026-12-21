.. raw:: html

   <p align="center">
     <strong>Ayize</strong> · AI-native programming language · <em>The SQL for artificial intelligence</em>
   </p>
   <p align="center">
     <a href="https://github.com/angolardevops/ayize/actions"><img src="https://github.com/angolardevops/ayize/workflows/CI/badge.svg" alt="CI"></a>
     <img src="https://img.shields.io/badge/rust-1.96%2B-orange" alt="Rust 1.96+">
     <img src="https://img.shields.io/badge/language-v0.3-blue" alt="Language v0.3">
     <img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-green" alt="License">
     <img src="https://img.shields.io/badge/AI-native-purple" alt="AI-native">
   </p>

.. contents:: Table of Contents
   :depth: 3
   :local:
   :backlinks: none

----

What is Ayize?
==============

**Ayize** is a general-purpose programming language built from scratch in Rust,
designed for the era of large language models.

The core idea: treat AI as a **first-class language concept** — just as SQL made
databases part of the grammar (``SELECT``, ``INSERT``, ``UPDATE``), Ayize has
``train``, ``infer``, ``embed`` and ``finetune`` as grammar expressions, not library
calls.

.. code-block:: ayize

   import gpt
   import data

   fn main() {
       let ds = data.dataset([
           data.example(input: [0, 2, 2], label: 0),
           data.example(input: [1, 2, 2], label: 1),
       ])
       let m = gpt.model(vocab_size: 4, seq_len: 3,
                         embedding_dim: 16, hidden_dim: 32,
                         heads: 2, layers: 2)
       let clf = m.classifier(num_classes: 2)

       let r = train clf { data: ds, epochs: 400, lr: 0.02 }
       print("accuracy = ${r.accuracy}")          // 1.0

       let p = infer clf on [1, 2, 2]             // → 1
   }

Key properties
--------------

- **AI in the grammar** — ``train`` / ``infer`` / ``embed`` / ``finetune`` are syntax, not APIs
- **AI in the stdlib** — tensors, reverse-mode autograd (gradient-checked), transformer, optimisers, tokenisers, GPU training, all zero-dependency
- **Errors as values** — no exceptions, no ``null``; ``Result`` forces you to handle failure
- **Determinism** — explicit seeds, insertion-ordered maps, reproducible scheduler
- **Gradual typing** — annotate when you want stronger guarantees; the rest runs as dynamic code
- **Single binary** — no runtime to install, no package manager for the end user

Documentation in three languages
---------------------------------

+-------------------+-------------------------------------------+
| Language          | File                                      |
+===================+===========================================+
| English (default) | ``README.rst`` (this file)                |
+-------------------+-------------------------------------------+
| Português Angola  | ``docs/i18n/README.pt_AO.rst``            |
+-------------------+-------------------------------------------+
| Português Brasil  | ``docs/i18n/README.pt_BR.rst``            |
+-------------------+-------------------------------------------+

Served as interactive docs: ``ayize serve doc`` (language) · ``ayize serve dev --az`` (Rust internals)

----

Quick start
===========

Install (one line, no compiler needed)
---------------------------------------

.. code-block:: bash

   curl --proto '=https' --tlsv1.2 -sSf \
     https://raw.githubusercontent.com/angolardevops/ayize-releases/main/install.sh | sh

   ayize --version   # ayize 0.43.0

First program
-------------

.. code-block:: ayize

   // hello.az
   print("Hello, Ayize!")

.. code-block:: bash

   ayize run hello.az   # Hello, Ayize!

----

Project structure — two layers
================================

.. code-block:: text

   ayize-lang/            ← THIS REPOSITORY (the product)
   ├── crates/            ← 14 independent Rust crates (see below)
   ├── conformance/       ← executable language spec (*.az + *.out)
   ├── examples/          ← runnable .az examples
   ├── tools/
   │   └── vscode-extension/  ← VSCode / Antigravity IDE extension (VSIX)
   ├── docs/i18n/         ← translations (pt_AO, pt_BR)
   ├── bootstrap.sh       ← local dev environment setup (incl. VLLM)
   ├── .github/workflows/ ← GitHub Actions CI
   └── .gitlab-ci.yml     ← GitLab CI

   ../                    ← the Ayize Tutor (interactive course)
   ├── partes/            ← 16 HTML chapters (build Ayize in Rust)
   ├── AGENTS.md          ← harness for AI agents
   ├── GEMINI.md          ← harness for Gemini Code Assist
   ├── .github/copilot-instructions.md  ← GitHub Copilot
   ├── .cursor/rules/     ← Cursor AI
   └── agents/           ← agents + skills (see Harness section)

----

Crate map
=========

Each crate has a single responsibility. The dependency graph is a strict DAG.

.. list-table::
   :header-rows: 1
   :widths: 18 12 70

   * - Crate
     - Layer
     - Role
   * - ``ayize-lexer``
     - Frontend
     - Tokenisation: ``Token`` enum + ``Span`` (powered by ``logos``). Handles string interpolation ``${}``.
   * - ``ayize-parser``
     - Frontend
     - Pratt expression parser + recursive descent for statements → ``AST`` (``Expr`` / ``Stmt`` / ``Block``).
   * - ``ayize-sema``
     - Frontend
     - Name resolution, guaranteed returns (E0317), contract conformance (E0560), dead-code warnings.
   * - ``ayize-typeck``
     - Frontend
     - Gradual type inference + tensor shape-checking (``tensor<f32>[2,3]`` verified at compile time).
   * - ``ayize-interp``
     - Runtime
     - Tree-walking evaluator (``eval.rs``) + CSP cooperative scheduler (``sched.rs``, ``conc.rs``) + stdlib bridge (``modules.rs``, ~7 kloc). The core runtime.
   * - ``ayize-stdlib``
     - Runtime
     - ~45 zero-dependency modules: ``linalg``, ``autograd``, ``gpt``, ``nn``, ``tokenizer``, ``rag``, ``agent``, ``checkpoint``, ``serve``, ``dist``, ``vllm``, ``zero``, ``kvcache``, ``quant``, ``safetensors``, ``gguf``, ``onnx``, ``dlpack``, ``bpe``, ``spm``, ``llama``, ``http``, ``sql``, ``fs``, ``io``, ``os``, ``net``, ``json``, ``csv``, ``yaml``, ``toml``, ``stats``, ``sci``, ``regex``, ``text``, ``hash``, ``crypto``, ``uuid``, ``path``, ``vec``, ``complex``, ``parallel``, ``queue``, ``image``, ``dataset``.
   * - ``ayize-hal``
     - Runtime
     - Hardware Abstraction Layer: ``trait Device`` + ``CpuDevice`` (always available) + ``WgpuDevice`` (Vulkan/Metal/DX12, feature ``gpu-wgpu``) + ``CudaDevice`` (NVIDIA, feature ``gpu-cuda``). Auto-detects the best device at runtime.
   * - ``ayize-compiler``
     - Backend
     - Typed MIR (``mir.rs``) + AST→MIR lowering (``lower.rs``) + LLVM JIT/AOT codegen via ``inkwell`` (``llvm.rs``, feature ``jit``). AEP-0019.
   * - ``ayize-driver``
     - Glue
     - Orchestrates the passes: lex → parse → sema → typeck → interp/compile. Entry point for ``ayize run``.
   * - ``ayize-lsp``
     - Tooling
     - Language Server Protocol server (hover, go-to-def, diagnostics). Used by the VSCode/Antigravity extension.
   * - ``ayize-rt``
     - Native runtime
     - ABI C bridge between compiled ``.az`` and the native stdlib. AEP-0022.
   * - ``ayize-rt-std``
     - Native runtime
     - Stdlib bridge in the AOT native runtime. Includes the ``NativeClosure`` dispatcher.
   * - ``ayize-runtime``
     - Native runtime
     - Dynamic dispatch layer for the AOT path (value boxing/unboxing, ``AyValue``).
   * - ``ayize-cli``
     - Toolchain
     - All user-facing subcommands: ``run``, ``repl``, ``check``, ``fmt``, ``test``, ``new``, ``add``, ``build``, ``serve``, ``completions``. The language documentation is embedded in the binary (``doc/index.html``, ``doc/dev.html``).

----

OS dependencies — new contributor checklist
=============================================

Mandatory (all platforms)
--------------------------

.. code-block:: bash

   # Rust stable (MSRV 1.96.0)
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   rustup toolchain install stable
   rustup component add clippy rustfmt

   # Build essentials (Linux/Debian/Ubuntu)
   sudo apt-get update
   sudo apt-get install -y build-essential pkg-config git curl

Optional — LLVM 18 (JIT backend, feature ``jit``)
---------------------------------------------------

.. code-block:: bash

   sudo apt-get install -y llvm-18 llvm-18-dev libpolly-18-dev
   export LLVM_SYS_181_PREFIX=/usr/lib/llvm-18

   # Build with JIT
   cargo build --release --features jit

Optional — GPU wgpu (Vulkan/Metal/DX12, feature ``gpu-wgpu``)
--------------------------------------------------------------

.. code-block:: bash

   # Vulkan loader (Linux)
   sudo apt-get install -y libvulkan1 vulkan-tools libvulkan-dev spirv-tools

   cargo build --release --features gpu-wgpu

Optional — GPU CUDA (NVIDIA, feature ``gpu-cuda``)
---------------------------------------------------

.. code-block:: bash

   # CUDA 12.x toolkit (from https://developer.nvidia.com/cuda-downloads)
   # After installing CUDA:
   export CUDA_PATH=/usr/local/cuda
   export PATH="$CUDA_PATH/bin:$PATH"
   export LD_LIBRARY_PATH="$CUDA_PATH/lib64:$LD_LIBRARY_PATH"

   cargo build --release --features gpu-cuda

Optional — MPI distributed training (feature ``mpi``)
------------------------------------------------------

.. code-block:: bash

   sudo apt-get install -y libopenmpi-dev openmpi-bin

   cargo build --release --features mpi

   # Run with N workers
   mpirun -np 4 ayize run distributed_training.az

Optional — Arrow/Parquet (feature ``parquet``)
----------------------------------------------

.. code-block:: bash

   # No system deps needed — pure Rust via arrow-rs (added via feature flag)
   cargo build --release --features parquet

Optional — SQL (feature ``sql``)
---------------------------------

.. code-block:: bash

   # No system deps — SQLite is embedded, Postgres/MySQL use pure-Rust wire protocol
   cargo build --release --features sql

Optional — VSCode extension development
----------------------------------------

.. code-block:: bash

   # Node.js 18+ (for vsce and the TypeScript compiler)
   curl -fsSL https://deb.nodesource.com/setup_20.x | sudo -E bash -
   sudo apt-get install -y nodejs
   npm install -g @vscode/vsce

   # Build the extension
   cd tools/vscode-extension
   npm install && npm run compile
   # No --no-dependencies: extension.js requires vscode-languageclient at runtime
   npx vsce package

**One-command setup (all of the above):** see ``bootstrap.sh`` in the project root.

----

Harness engineering
===================

The Ayize development harness is a system of agents, skills, and reference files
that make any AI assistant (Gemini, Codex, Copilot, Cursor) work faithfully
with the language philosophy.

**The 6-reviewer panel** — filter every change through:

.. list-table::
   :header-rows: 1
   :widths: 18 20 62

   * - Reviewer
     - Agent
     - Lens
   * - Rob Pike
     - ``ayize-pike``
     - Simplicity, orthogonality, CSP concurrency, the formatter
   * - Guido van Rossum
     - ``ayize-guido``
     - Readability, "one obvious way", error messages, the REPL
   * - Graydon Hoare
     - ``ayize-graydon``
     - Safety, correctness, errors-as-values, no silent failure
   * - Wes McKinney
     - ``ayize-mckinney``
     - Data ergonomics, Frame, linalg n-d, Arrow/CSV/Parquet interop
   * - Jim Hugunin
     - ``ayize-hugunin``
     - N-d arrays, broadcasting, ``@`` operator, autograd numerics, GGUF
   * - Sebastian Raschka
     - ``ayize-raschka``
     - ML correctness, training loop, LoRA, reproducibility, honest docs

**Skills** (invoked as slash commands in the AI agent):

+---------------------+-------------------------------------------------------+
| Skill               | When to use                                           |
+=====================+=======================================================+
| ``/ayize-code-review`` | Panel review of a diff, subsystem, or release      |
+---------------------+-------------------------------------------------------+
| ``/ayize-fix``      | Fix a bug (Graydon-first protocol)                    |
+---------------------+-------------------------------------------------------+
| ``/ayize-stdlib-add`` | Add a new stdlib module end-to-end                  |
+---------------------+-------------------------------------------------------+
| ``/ayize-test``     | Write/audit conformance tests                         |
+---------------------+-------------------------------------------------------+
| ``/ayize-doc-sync`` | Sync ``doc/index.html`` + ``dev.html`` with the code  |
+---------------------+-------------------------------------------------------+
| ``/ayize-release``  | Full release: binary → VSIX → VSCode → Antigravity   |
+---------------------+-------------------------------------------------------+

**AI-specific harness files** (in the parent ``ayize-tutor/`` directory):

+-------------------------------+-------------------------------------+
| AI                            | File                                |
+===============================+=====================================+
| AI agents                     | ``AGENTS.md``                       |
+-------------------------------+-------------------------------------+
| Gemini Code Assist            | ``GEMINI.md``                       |
+-------------------------------+-------------------------------------+
| GitHub Copilot                | ``.github/copilot-instructions.md`` |
+-------------------------------+-------------------------------------+
| Cursor AI                     | ``.cursor/rules/ayize.mdc``         |
+-------------------------------+-------------------------------------+

**Reference docs** (``ayize-tutor/docs/reference/``):

- ``PHILOSOPHY.md`` — the 6 principles with examples, invariants, and how to resolve tensions
- ``PATTERNS.md`` — 8 recurring Rust patterns (NativeFn, Object, CSP channel, autograd Var, MIR lowering, HAL Device, stdlib HTML template, anti-patterns)

----

Non-negotiable invariants
=========================

A PR that violates any of these is rejected:

1. **Errors as values** — ``Result<T, String>`` in stdlib Rust; ``?`` in ``.az``. Never ``unwrap()`` in production, never silence.
2. **Conformance green** — ``cargo test -p ayize-cli -- conformance`` must pass with zero regressions.
3. **Gradient check green** — ``cargo test -p ayize-stdlib -- gradient`` must pass (correct math).
4. **Doc in sync** — every API change updates ``doc/index.html`` in the same PR. No commented examples.
5. **Zero external deps** — the binary is self-contained for the end user. Only ``rustls`` (TLS), ``logos`` (lexer), ``clap`` (CLI), ``rustyline`` (REPL), ``inkwell`` (JIT, optional) are allowed in the dependency tree. SQL, Arrow/Parquet, GPU, and MPI are all optional features.
6. **Honest docs** — what the documentation claims must be what the code does. Overclaiming is a BLOCKER (Raschka).

----

Building & testing
==================

.. code-block:: bash

   # Full workspace build
   cargo build --workspace

   # Release binary
   cargo build --release -p ayize-cli

   # All tests
   cargo test --workspace

   # Conformance suite (the language spec)
   cargo test -p ayize-cli -- conformance

   # Gradient checking (autograd correctness)
   cargo test -p ayize-stdlib -- gradient

   # Fuzz smoke (hostile input, no corpus needed)
   cargo test --workspace fuzz

   # JIT equivalence (requires LLVM 18)
   LLVM_SYS_181_PREFIX=/usr/lib/llvm-18 \
     cargo test -p ayize-cli --test jit_equivalence --features jit

   # Benchmarks (compile-only smoke)
   cargo bench --no-run --workspace

   # Lint
   cargo clippy --workspace --all-targets -- -D warnings

   # Format check
   cargo fmt --all --check

Serve the documentation locally
--------------------------------

.. code-block:: bash

   # Language reference (ayize serve doc)
   ayize serve doc

   # Rust internals — how Ayize is built (ayize serve dev)
   ayize serve dev

   # Rust internals with .az examples side-by-side
   ayize serve dev --az

----

VLLM — paged attention inference
==================================

The ``vllm`` stdlib module implements continuous-batching simulation with
paged KV-cache (the algorithm from the vLLM paper, in-process). It does **not**
require a separate Python server for the simulation path.

.. code-block:: ayize

   import vllm

   fn main() {
       // Simulate 6 KV-cache blocks of size 2, with 3 requests (prompt, gen_len)
       let result = vllm.simulate(6, 2, [[3, 4], [3, 5], [3, 6]])
       print(result)
       // {completed: 3, steps: 11, peak_concurrent: 2, peak_blocks_used: 6}
   }

For production serving with a real VLLM Python server alongside Ayize:

.. code-block:: bash

   # Install Python vLLM (requires CUDA 12.x)
   pip install vllm

   # Run Ayize model server (OpenAI-compatible endpoint)
   ayize serve doc   # brings up the Ayize docs
   # In a separate terminal, the Ayize serve module exposes:
   # import serve; serve.openai(model, "0.0.0.0:8000")

See ``bootstrap.sh --vllm`` for automated setup.

----

Contributing
============

1. Read ``docs/reference/PHILOSOPHY.md`` — the 6 principles and invariants.
2. Run ``bootstrap.sh`` to set up your local environment.
3. Make your change in a branch.
4. Run the full test suite: ``cargo test --workspace && cargo test -p ayize-cli -- conformance``
5. If you added a feature: add a ``conformance/NN-topic.az`` + ``.out``.
6. If you changed the language surface or stdlib: update ``doc/index.html`` in the same PR.
7. Open a PR — the CI runs automatically (GitHub Actions + GitLab CI).

For AI-assisted contribution, use the harness skills:

- Bug fix → ``/ayize-fix``
- New module → ``/ayize-stdlib-add``
- Review → ``/ayize-code-review``
- Sync docs → ``/ayize-doc-sync``

----

Licence
=======

MIT OR Apache-2.0 — your choice.

Copyright © 2024–2026 Walter Angolar and contributors.
