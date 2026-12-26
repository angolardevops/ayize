# Ayize: uma linguagem LLM-native determinística com correção verificável

**Relatório técnico / *extended abstract*.** Este documento descreve o desenho, a
semântica e a validação do Ayize a um nível citável. Para a referência completa ver
[`LANGUAGE.md`](LANGUAGE.md) e [`SPEC.md`](SPEC.md); para a arquitetura,
[`ARCHITECTURE.md`](ARCHITECTURE.md).

## Resumo

O treino e a inferência de modelos de linguagem vivem hoje em Python colado a
C++/CUDA, com camadas opacas onde os erros se propagam em silêncio e a
reprodutibilidade é frágil. O **Ayize** é uma linguagem de programação *LLM-native*
desenhada em torno de quatro propriedades verificáveis: (i) **erros-como-valores**,
sem exceções nem falhas silenciosas; (ii) **determinismo** reprodutível com *seeds*
explícitos; (iii) **tipagem gradual** em que a correção de runtime nunca depende do
verificador de tipos; e (iv) **correção numérica verificável** — cada operação de
*autograd* é validada contra diferenças finitas, o treino reproduz a curva de *loss*
byte-a-byte, e os *parsers* de input hostil têm testes de *fuzz* e limites de
profundidade/alocação. A implementação de referência, em Rust, é construída **de raiz
e sem dependências de terceiros** (exceto a criptografia, de `rustls`, RustCrypto e
`getrandom`, e o Arrow, opcional e ligado por *feature*). Sobre este núcleo, o Ayize fornece uma pilha de IA completa (tensores,
*autograd* reverse-mode, atenção, *transformer*, treino e geração) e um núcleo
científico em dupla precisão (álgebra linear densa, FFT).

## 1. Contribuições

1. **Modelo de erros total.** Não há exceções: as funções devolvem `Result` com um
   código `E0xxx` taxonomizado; o operador `?` propaga. Condições que outras pilhas
   toleram — `loss` `NaN`/`Inf`, *shape* inválido, *overflow* inteiro, divisão por
   zero — são **erros explícitos com traceback**, não corrupção silenciosa.
2. **Determinismo como contrato.** Inicialização de pesos e amostragem são funções
   puras de um *seed* explícito; o interpretador é determinístico. Ver
   [`REPRODUCIBILITY.md`](REPRODUCIBILITY.md) para o contrato e os seus limites.
3. **Correção verificável end-to-end.** *Gradient-checking* de cada primitiva de
   *autograd* (incl. `dpo_loss`); reprodução byte-idêntica de geração do nanoGPT;
   suite de validação numérica com *error bounds* documentados para a álgebra linear.
4. **Tipagem gradual com fronteira clara.** Anotações opcionais verificadas por
   `ayize-typeck`; o resto é `dyn`. Enunciamos a *gradual guarantee* em
   [`SPEC.md`](SPEC.md).
5. **Honestidade epistémica núcleo-vs-produção.** Onde o item completo é
   infraestrutura de escala (backend LLVM, GPU, transporte de rede), implementa-se e
   testa-se o **algoritmo**; o *runtime* de produção fica documentado como fronteira,
   sem sobre-promessa (ver [`ARCHITECTURE.md`](ARCHITECTURE.md) §10).

## 2. Desenho da linguagem

Sintaxe pragmática (chavetas, `fn`, `let`, `match`, `for ... in`, *struct* `type` com
métodos e `self`), `if`/`match` como expressões, interpolação de *strings*,
*destructuring*, e concorrência estilo CSP (canais + `select`). O modelo de valores
inclui inteiros (`i64`, aritmética verificada), `float` (`f64`), `bool`, `string`,
listas, tuplos, *maps*, conjuntos de primeira classe, `Result`, *closures*, e
objectos da *stdlib* (tensores, *frames*, modelos). A semântica operacional está em
[`SPEC.md`](SPEC.md).

## 3. Implementação

Pipeline: `tokenize → parse → resolve → typecheck (gradual) → eval (tree-walking)`.
O avaliador é determinístico. Um *backend* JIT (LLVM, opcional) compila um subconjunto
numérico para código nativo, com *fallback* fiel ao interpretador. A *stdlib* (~45
módulos) cobre I/O e formatos (JSON/TOML/YAML/CSV/Parquet), criptografia, *regex*,
álgebra linear, *DataFrames* colunares, a pilha de IA, *interop* de modelos
(safetensors/GGUF/ONNX/DLPack) e um núcleo científico (`sci`).

## 4. Validação

- **Conformância:** uma suite executável de programas `.az` com saída exacta esperada
  verifica que a implementação satisfaz a [especificação](SPEC.md) em cada PR (ver
  [AEP-2](aep/AEP-0002.md)). Isto distingue a *linguagem* (spec verificável) da sua
  *implementação*.
- **Autograd:** *gradient-check* contra diferenças finitas em **todas** as primitivas
  (incl. `dpo_loss`).
- **Treino:** curva de *loss* determinística e geração byte-idêntica (nanoGPT).
- **Álgebra linear (`sci`, f64):** identidades impostas sobre **casos aleatórios** com
  tolerâncias documentadas — `A·A⁻¹ ≈ I`, ortogonalidade de `Q` (QR), reconstrução de
  Cholesky/SVD/eig, `A⁺·A = I`, *round-trip* da FFT (`n = 1..33`), e **determinismo**
  (mesma *seed* → sequência idêntica). Ver [`REPRODUCIBILITY.md`](REPRODUCIBILITY.md).
- **Robustez:** *fuzz* sem pânico e limites anti-DoS nos *parsers* de input hostil
  (JSON/TOML/YAML/GGUF/ONNX).
- **CI:** verde + `clippy` sem avisos em cada *release*.

## 5. Trabalho relacionado

O Ayize situa-se entre três tradições. Das **linguagens científicas** (Python+NumPy/SciPy,
Julia) herda a ambição de cálculo numérico de primeira classe, mas difere por ser
*from-scratch* e sem dependências e por tratar erros numéricos (`NaN`/*shape*/*overflow*)
como **erros**, não silêncio. Das **frameworks de ML** (PyTorch/JAX) herda o *autograd*
e o transformer, mas executa-os de forma determinística e *gradient-checked* em vez de
opaca. Da **engenharia de linguagens segura** (Rust, na implementação) herda erros-como-
-valores e a ausência de exceções. Ao contrário de todas, o Ayize torna o eixo LLM
*nativo da linguagem* e mantém uma fronteira honesta entre algoritmo (testado) e
*runtime* de produção (roteiro).

## 6. Limitações (honestas)

A implementação de referência é um **interpretador *tree-walking*** sobre `f64` em CPU:
correto e determinístico, mas não competitivo em desempenho com pilhas nativas+GPU —
treino/inferência de modelos *grandes* continua a exigir Python+CUDA. O *interop* lê
modelos `f32`/`f16` mas **não** carrega pesos BF16 nem executa grafos ONNX completos; os
módulos de escala (`dist`/`zero`/`vllm`) são núcleos algorítmicos de processo único, não
*runtimes* multi-nó. A concorrência (`spawn`/canais) é cooperativa — não há paralelismo
multi-núcleo para código de utilizador. Estes limites estão catalogados como candidatos
a AEP estruturais e refletidos em [`ARCHITECTURE.md`](ARCHITECTURE.md) §10.

## 7. Disponibilidade

Código e *releases* em <https://github.com/angolardevops/ayize> (MIT OR Apache-2.0).
Instalação em [`INSTALL.md`](INSTALL.md). Governação e processo de evolução em
[`GOVERNANCE.md`](../GOVERNANCE.md) e [AEP-1](aep/AEP-0001.md).

## Referências

1. J. G. Siek, M. Vitousek, M. Cimini, J. T. Boyland. *Refined Criteria for Gradual
   Typing.* SNAPL 2015. (A *gradual guarantee* enunciada na [SPEC](SPEC.md).)
2. H. Hinnant. *chrono-Compatible Low-Level Date Algorithms.* (Base de `time.civil`.)
3. G. H. Golub, C. F. Van Loan. *Matrix Computations.* (LU/QR/Cholesky/SVD do `sci`.)
4. A. Karpathy. *nanoGPT / minGPT.* (Referência do modelo `gpt`.)

## Como citar

Ver [`CITATION.cff`](../CITATION.cff). Em BibTeX:

```bibtex
@software{ayize,
  title   = {Ayize: uma linguagem LLM-native determinística com correção verificável},
  author  = {Angolar, Walter},
  year    = {2026},
  version = {0.1.58},
  url     = {https://github.com/angolardevops/ayize},
  license = {MIT OR Apache-2.0}
}
```

> **DOI (Zenodo).** Para obter um DOI citável por *release*: em zenodo.org, *Log in
> with GitHub* → ativar o repositório `angolardevops/ayize` → publicar um *release* no
> GitHub (o Zenodo arquiva-o e emite um DOI). O ficheiro [`.zenodo.json`](../.zenodo.json)
> já fornece os metadados. Atualizar este documento com o *concept DOI* quando emitido.
