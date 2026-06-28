.. raw:: html

   <p align="center">
     <strong>Ayize</strong> · Linguagem de programação AI-native · <em>O SQL para a inteligência artificial</em>
   </p>

.. contents:: Índice
   :depth: 3
   :local:
   :backlinks: none

----

O que é o Ayize?
================

O **Ayize** é uma linguagem de programação de propósito geral, construída de raiz em Rust,
pensada para a era dos modelos de linguagem de grande dimensão.

A ideia central: tratar a IA como um **conceito de primeira classe da linguagem** — tal como o SQL
tornou as bases de dados parte da gramática (``SELECT``, ``INSERT``, ``UPDATE``), o Ayize tem
``train``, ``infer``, ``embed`` e ``finetune`` como expressões da gramática, não chamadas a uma biblioteca.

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
       print("precisão = ${r.accuracy}")   // 1.0

       let p = infer clf on [1, 2, 2]      // → 1
   }

Propriedades principais
-----------------------

- **IA na gramática** — ``train`` / ``infer`` / ``embed`` / ``finetune`` são sintaxe, não APIs
- **IA na stdlib** — tensores, autograd modo reverso (verificado por gradient checking), transformer,
  optimizadores, tokenizadores, treino na GPU — tudo sem dependências externas
- **Erros como valores** — sem excepções, sem ``null`` solto; ``Result`` obriga a tratar a falha
- **Determinismo** — sementes explícitas, mapas com ordem de inserção, scheduler reprodutível
- **Tipagem gradual** — anotas tipos quando queres garantias mais fortes; o resto é dinâmico
- **Binário único** — sem runtime a instalar, sem gestor de pacotes para o utilizador final

Documentação em três línguas
-----------------------------

+-------------------+-------------------------------------------+
| Língua            | Ficheiro                                  |
+===================+===========================================+
| Inglês (padrão)   | ``README.rst``                            |
+-------------------+-------------------------------------------+
| Português Angola  | ``docs/i18n/README.pt_AO.rst`` (este)     |
+-------------------+-------------------------------------------+
| Português Brasil  | ``docs/i18n/README.pt_BR.rst``            |
+-------------------+-------------------------------------------+

Documentação interactiva: ``ayize serve doc`` (linguagem) · ``ayize serve dev --az`` (internals Rust)

----

Instalação rápida
=================

Instalar numa linha (sem compilador, sem dependências extras)
-------------------------------------------------------------

.. code-block:: bash

   curl --proto '=https' --tlsv1.2 -sSf \
     https://raw.githubusercontent.com/angolardevops/ayize-releases/main/install.sh | sh

   ayize --version   # ayize 0.43.0

Primeiro programa
-----------------

.. code-block:: ayize

   // saudacao.az
   print("Olá, Ayize!")

.. code-block:: bash

   ayize run saudacao.az   # Olá, Ayize!

----

Estrutura do projecto
=====================

.. code-block:: text

   ayize-lang/               ← ESTE REPOSITÓRIO (o produto)
   ├── crates/               ← 14 crates Rust independentes
   ├── conformance/          ← especificação executável da linguagem (*.az + *.out)
   ├── examples/             ← exemplos .az prontos a correr
   ├── tools/
   │   └── vscode-extension/ ← extensão VSCode / Antigravity IDE
   ├── docs/i18n/            ← traduções (pt_AO, pt_BR)
   ├── bootstrap.sh          ← configuração do ambiente local (incl. VLLM)
   ├── .github/workflows/    ← CI GitHub Actions
   └── .gitlab-ci.yml        ← CI GitLab

----

Descrição das crates
====================

.. list-table::
   :header-rows: 1
   :widths: 20 80

   * - Crate
     - Função
   * - ``ayize-lexer``
     - Tokenização: enum ``Token`` + ``Span`` (via ``logos``). Gere a interpolação ``${}``.
   * - ``ayize-parser``
     - Parser Pratt para expressões + recursive descent para statements → AST.
   * - ``ayize-sema``
     - Resolução de nomes, retornos garantidos (E0317), conformância de contratos (E0560), avisos de código morto.
   * - ``ayize-typeck``
     - Inferência de tipos gradual + verificação de shapes de tensores em tempo de compilação.
   * - ``ayize-interp``
     - Avaliador tree-walking + scheduler CSP cooperativo + ponte para a stdlib (~7 kloc em ``modules.rs``).
   * - ``ayize-stdlib``
     - ~45 módulos sem dependências externas: ``linalg``, ``autograd``, ``gpt``, ``nn``, ``tokenizer``, ``rag``, ``vllm``, ``dist``, ``http``, ``sql``, ``fs``, ``io``, e muito mais.
   * - ``ayize-hal``
     - Camada de abstracção de hardware: ``trait Device`` + ``CpuDevice`` (sempre disponível) + ``WgpuDevice`` (Vulkan/Metal/DX12) + ``CudaDevice`` (NVIDIA). Detecta automaticamente o melhor device.
   * - ``ayize-compiler``
     - MIR tipada + lowering AST→MIR + codegen LLVM via ``inkwell`` (feature ``jit``).
   * - ``ayize-driver``
     - Orquestra os passes: lex → parse → sema → typeck → interp/compile.
   * - ``ayize-lsp``
     - Servidor LSP (hover, go-to-def, diagnósticos) para VSCode / Antigravity IDE.
   * - ``ayize-rt`` / ``ayize-rt-std``
     - ABI C entre `.az` compilado e a stdlib nativa (runtime AOT, AEP-0022).
   * - ``ayize-cli``
     - Toolchain: ``run``, ``repl``, ``check``, ``fmt``, ``test``, ``new``, ``serve``, e outros. Docs embebidas no binário.

----

Dependências do sistema — lista para novos contribuidores
=========================================================

Obrigatórias (todas as plataformas)
-------------------------------------

.. code-block:: bash

   # Rust estável (MSRV 1.96.0)
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   rustup component add clippy rustfmt

   # Ferramentas de compilação (Linux Debian/Ubuntu)
   sudo apt-get install -y build-essential pkg-config git curl

Configuração automática (recomendado)
---------------------------------------

.. code-block:: bash

   # Configuração base
   ./bootstrap.sh

   # Com todos os opcionais (LLVM, GPU, MPI, vLLM, extensão VSCode)
   ./bootstrap.sh --all

   # Só verificar o que está instalado
   ./bootstrap.sh --verify

Opcionais disponíveis
----------------------

.. list-table::
   :header-rows: 1

   * - Flag
     - O que instala
     - Feature Cargo
   * - ``--llvm``
     - LLVM 18 + headers (backend JIT)
     - ``--features jit``
   * - ``--gpu-wgpu``
     - Vulkan loader (GPU portável)
     - ``--features gpu-wgpu``
   * - ``--gpu-cuda``
     - CUDA 12.x (NVIDIA)
     - ``--features gpu-cuda``
   * - ``--mpi``
     - OpenMPI (treino distribuído)
     - ``--features mpi``
   * - ``--vllm``
     - Python vLLM (serving de produção)
     - —
   * - ``--vsix``
     - Node.js + vsce (extensão IDE)
     - —
   * - ``--all``
     - Tudo acima
     - —

----

Harness de desenvolvimento (IA-assistido)
==========================================

O harness é um sistema de agentes, skills e referências que fazem qualquer assistente de IA
(Claude, Gemini, Codex, Copilot, Cursor) trabalhar fielmente com a filosofia do Ayize.

Os 6 revisores
--------------

Antes de qualquer mudança, passa pelo filtro dos 6 revisores:

.. list-table::
   :header-rows: 1

   * - Revisor
     - Agente
     - Lente
   * - Rob Pike
     - ``ayize-pike``
     - Simplicidade, ortogonalidade, concorrência CSP
   * - Guido van Rossum
     - ``ayize-guido``
     - Legibilidade, "uma forma óbvia", mensagens de erro
   * - Graydon Hoare
     - ``ayize-graydon``
     - Segurança, correctness, erros como valores
   * - Wes McKinney
     - ``ayize-mckinney``
     - Ergonomia de dados, Frame, Arrow/CSV/Parquet
   * - Jim Hugunin
     - ``ayize-hugunin``
     - Arrays n-d, broadcasting, operador ``@``, autograd
   * - Sebastian Raschka
     - ``ayize-raschka``
     - Correctness ML, ciclo de treino, LoRA, doc honesta

Skills disponíveis (para Claude Code)
--------------------------------------

+---------------------+-------------------------------------------------------+
| Skill               | Quando usar                                           |
+=====================+=======================================================+
| ``/ayize-code-review`` | Review de diff ou release com os 6 revisores       |
+---------------------+-------------------------------------------------------+
| ``/ayize-fix``      | Corrigir um bug (protocolo Graydon-first)              |
+---------------------+-------------------------------------------------------+
| ``/ayize-stdlib-add`` | Adicionar novo módulo stdlib de ponta a ponta       |
+---------------------+-------------------------------------------------------+
| ``/ayize-test``     | Escrever/auditar testes de conformance                |
+---------------------+-------------------------------------------------------+
| ``/ayize-doc-sync`` | Sincronizar ``doc/index.html`` com o código           |
+---------------------+-------------------------------------------------------+
| ``/ayize-release``  | Release completo: binário → VSIX → IDEs               |
+---------------------+-------------------------------------------------------+

Ficheiros de harness por AI
-----------------------------

+-------------------------------+-------------------------------------+
| AI                            | Ficheiro                            |
+===============================+=====================================+
| Claude Code                   | ``../CLAUDE.md``                    |
+-------------------------------+-------------------------------------+
| Gemini Code Assist            | ``../GEMINI.md``                    |
+-------------------------------+-------------------------------------+
| GitHub Copilot                | ``../.github/copilot-instructions.md`` |
+-------------------------------+-------------------------------------+
| Cursor AI                     | ``../.cursor/rules/ayize.mdc``      |
+-------------------------------+-------------------------------------+

----

Compilar e testar
=================

.. code-block:: bash

   # Build completo
   cargo build --workspace

   # Binário de release
   cargo build --release -p ayize-cli

   # Suite de testes completa
   cargo test --workspace

   # Suite de conformance (especificação da linguagem)
   cargo test -p ayize-cli -- conformance

   # Gradient checking (correctness do autograd)
   cargo test -p ayize-stdlib -- gradient

   # Lint
   cargo clippy --workspace --all-targets -- -D warnings

   # Servir documentação localmente
   ayize serve doc            # referência da linguagem
   ayize serve dev --az       # internals Rust com exemplos .az

----

Invariantes não-negociáveis
============================

Uma PR que viole qualquer um destes é rejeitada:

1. **Erros como valores** — ``Result<T, String>`` na stdlib Rust; ``?`` em ``.az``. Sem ``unwrap()`` em produção.
2. **Conformance verde** — ``cargo test -p ayize-cli -- conformance`` sem regressões.
3. **Gradient check verde** — ``cargo test -p ayize-stdlib -- gradient`` (math correcta).
4. **Doc em sincronia** — toda mudança de API actualiza ``doc/index.html`` na mesma PR. Exemplos nunca comentados.
5. **Zero dependências externas** — o binário é self-contained para o utilizador final.
6. **Doc honesta** — o que a documentação afirma deve ser o que o código faz.

----

Contribuir
==========

1. Ler ``docs/reference/PHILOSOPHY.md`` — os 6 princípios e invariantes.
2. Correr ``./bootstrap.sh`` para configurar o ambiente local.
3. Criar um branch e fazer a mudança.
4. ``cargo test --workspace && cargo test -p ayize-cli -- conformance``
5. Se adicionaste uma feature: ``conformance/NN-topico.az`` + ``.out``
6. Se mudaste a superfície da linguagem: actualizar ``doc/index.html`` na mesma PR.
7. Abrir PR — o CI corre automaticamente (GitHub Actions + GitLab CI).

----

Licença
=======

MIT OR Apache-2.0 — à tua escolha.

Copyright © 2024–2026 Walter Angolar e contribuidores.
