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
e sem dependências de terceiros** (exceto `rustls`/Arrow, opcionais e ligadas por
*feature*). Sobre este núcleo, o Ayize fornece uma pilha de IA completa (tensores,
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

- **Autograd:** *gradient-check* contra diferenças finitas em todas as primitivas.
- **Treino:** curva de *loss* determinística e geração byte-idêntica (nanoGPT).
- **Álgebra linear (`sci`, f64):** identidades verificadas com tolerâncias —
  `A·A⁻¹ ≈ I`, ortogonalidade de `Q` (QR), reconstrução de Cholesky/SVD/eig,
  *round-trip* da FFT. Ver [`REPRODUCIBILITY.md`](REPRODUCIBILITY.md).
- **Robustez:** *fuzz* sem pânico e limites anti-DoS nos *parsers* de input hostil.
- **CI:** verde + `clippy` sem avisos em cada *release*.

## 5. Disponibilidade

Código e *releases* em <https://github.com/angolardevops/ayize> (MIT OR Apache-2.0).
Instalação em [`INSTALL.md`](INSTALL.md).

## Como citar

Ver [`CITATION.cff`](../CITATION.cff). Em BibTeX:

```bibtex
@software{ayize,
  title   = {Ayize: uma linguagem LLM-native determinística com correção verificável},
  author  = {Angolar, Walter},
  year    = {2026},
  version = {0.1.55},
  url     = {https://github.com/angolardevops/ayize},
  license = {MIT OR Apache-2.0}
}
```

> **DOI (Zenodo).** Para obter um DOI citável por *release*: em zenodo.org, *Log in
> with GitHub* → ativar o repositório `angolardevops/ayize` → publicar um *release* no
> GitHub (o Zenodo arquiva-o e emite um DOI). O ficheiro [`.zenodo.json`](../.zenodo.json)
> já fornece os metadados. Atualizar este documento com o *concept DOI* quando emitido.
