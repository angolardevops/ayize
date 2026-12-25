# Auditoria da documentação e plano por fases

> 2026-12-25 · base: `docs/fundamentos` (`4f5f7321`), Ayize 0.54.0. Os números de cobertura vêm de
> [DOC-COVERAGE.md](DOC-COVERAGE.md), que é gerado. A auditoria da linguagem é outra:
> [AYIZE_CURRENT_STATE_AUDIT.md](language-engineering/AYIZE_CURRENT_STATE_AUDIT.md).

## O que já existia e se mantém

- Páginas separadas por papel (Aprender, Receitas, Guia, Biblioteca, Referência), perto do modelo Diátaxis.
- Exemplos corridos e saídas comparadas em `doc_examples.rs`; gramática publicada comparada com o parser em
  `doc_grammar.rs`; âncoras verificadas.
- Documentação embebida no binário, sem recursos externos. Qualquer solução nova tem de respeitar isto.

## Divergências encontradas

| Onde | Problema | Estado |
|---|---|---|
| Blocos `terminal` | `<code class="shell">` apanhava a grelha `.shell` da página e saía em duas colunas | corrigido, com teste |
| Métodos de lista, string, mapa e conjunto | muitos sem uma única menção (`keys`, `flatten`, `pad_start`…) | corrigido: quatro páginas |
| `docs/ERRORS.md` | `E0308` não existe no código (o erro real é `E0510`); faltavam 11 códigos | corrigido |
| Pesquisa | só títulos, primeiras linhas e tabelas | corrigido: texto integral |
| Tema claro | dois tons de texto abaixo de 4,5:1 (4,32 e 4,45) | corrigido |
| `docs/SPEC.md` | diz-se normativa, mas descreve a série 0.1.x | por fazer (fase 3) |
| `docs/reference/PHILOSOPHY.md` | manda correr `-- gradient`, que não casa com nenhum teste; afirma zero `unwrap()` em produção, e há (`main.rs`, `eval.rs`) | por fazer (fase 3) |
| Página "O que é a Ayize" | "sem null solto", mas `[].pop()` devolve `nil` | corrigido |
| `AYIZE_CURRENT_STATE_AUDIT.md` | descreve o interpretador de árvore, já apagado (LE-016) | por fazer (fase 3) |

**Defeito da linguagem, não corrigido aqui:** `[3, "a", 1].sort_desc()` e `sort_by` com chaves de tipos
misturados devolvem uma ordem sem significado, sem erro; `sort` recusa a mesma lista com `E0546`. A página de
listas avisa.

## Estado de cada requisito

| Requisito | Estado |
|---|---|
| Matriz de cobertura automática | feito: biblioteca, métodos, códigos de erro. Falta: operadores e instruções |
| Pesquisa Ctrl/⌘ K, aproximada, exacta, com excertos | feito, com testes de consultas reais. Falta: AEPs, ADRs, `ERRORS.md`; índice por idioma e versão |
| Selecção rectangular, largura, tema escuro | feito |
| Contraste AA | medido nos pares de cor principais. Falta: auditoria WCAG completa (teclado, leitor de ecrã) |
| Exemplos executados | feito. Falta: metadados por exemplo (commit, duração, ambiente) |
| Built-ins com ficha completa | parcial: quatro tipos nativos; faltam as entradas de `por-documentar.txt` |
| stdout e stderr separados | por fazer: hoje aparecem juntos nos exemplos que falham |
| Números de linha, expandir, abrir no Playground | por fazer |
| Código dos exemplos em inglês | nas páginas de entrada e dos tipos nativos; nas outras está em português |
| Idiomas | arquitectura feita (`/en/`, selector, detecção, preferência, aviso nas páginas por traduzir, relatório). Traduções: [I18N-COVERAGE.md](I18N-COVERAGE.md). Falta: verificação de terminologia |
| Versões, Playground, diagramas animados | por fazer |
| Página inicial, filosofia, secção de IA | por fazer |

## Decisões

**Idiomas (decidido a 2026-12-25).** Português, que é a origem, e inglês. Espanhol e francês só depois de o inglês
estar completo. Uma tradução guarda só o texto: o código e as saídas vêm da página portuguesa, já testada
(`crates/ayize-cli/src/doc_i18n.rs`).

## Em aberto

**Playground.** Três hipóteses, a decidir num ADR depois de um protótipo:

| Hipótese | A favor | Contra |
|---|---|---|
| WebAssembly no browser | o isolamento é do browser; não há servidor; funciona offline | o interpretador depende de `corosensei`, `mio`, `libc` e `ring`; ainda não se tentou compilar |
| Servidor isolado | corre o binário tal como é | infra-estrutura, custo e código não confiável para conter |
| Híbrido | cobre tudo | os dois custos |

Recomendação: tentar WebAssembly primeiro, com um subconjunto (sem rede, ficheiros, FFI nem threads). Até uma das
hipóteses correr código verdadeiro, não se publica Playground.

## Fases seguintes

A fase 1 é esta auditoria; a numeração segue a do pedido, com as fases 5 e 6 juntas.

2. **Arquitectura:** estrutura para versões (a dos idiomas está feita); protótipo WebAssembly e respectivo ADR.
3. **Conhecimento:** `THE_AYIZE_LANGUAGE_PHILOSOPHY.md` a substituir `PHILOSOPHY.md`; especificação alinhada com a
   gramática testada; secção de IA com o que é linguagem, biblioteca, experimental ou planeado; esvaziar
   `por-documentar.txt`; exemplos em inglês.
4. **Experiência:** página inicial, stdout e stderr separados, diagramas interactivos, Playground.
5. **Verificação contínua:** acessibilidade e regressão visual na CI, cobertura de traduções, selector de versões.
