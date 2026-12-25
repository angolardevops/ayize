# Compatibilidade

> **Proposta, à espera de revisão.** O mecanismo descrito aqui existe. A promessa vem do
> [AEP-0038](aep/AEP-0038.md), que ainda está em *Draft*.

## A promessa

Na série 0.x, uma quebra da linguagem só acontece numa **edição** nova, com aviso numa release anterior.

A partir da 1.0, um programa válido numa edição continua válido, e com o mesmo comportamento, em todas as
versões futuras do `ayize`. As excepções são as correcções de segurança e as de bugs que contradigam a
[especificação](SPEC.md).

## Como funciona

A edição de um projecto está no `Ayize.toml`:

```toml
[package]
name = "app"
version = "0.1.0"
edition = "2026"
```

- Actualizar o `ayize` não muda a edição do projecto. Mudas de edição quando mudares este campo.
- Um projecto sem o campo fica na edição mais antiga suportada.
- Um ficheiro solto, fora de um projecto, usa a edição mais recente. Para o fixar, usa `--edition 2026`.
- Uma edição desconhecida é um erro.

Hoje só existe a edição `2026`.

## O que uma edição pode mudar

Só o que o compilador aceita: o que é aviso e o que é erro, as palavras reservadas, e as omissões de algumas
opções. Um programa válido em duas edições dá o mesmo resultado nas duas.

Uma quebra passa por três passos:

1. Um AEP propõe-a e diz em que edição entra.
2. Uma release mostra o aviso, com código, em todas as edições.
3. A edição nova transforma o aviso em erro. O `ayize fix --edition N` há-de reescrever o que for mecânico;
   ainda não existe.

## Quebras feitas sem edição

A Ayize ainda não tem utilizadores em produção, e algumas correcções entraram sem passar por uma edição:

- **`epochs` no treino do próximo token** ([AEP-0053](aep/AEP-0053.md)). `train g { data: ids, epochs: n }`
  passa a dar `n` voltas aos dados. Antes dava `n` passos do optimizador, o que só era o mesmo com um corpus
  até `block_size + 1` tokens. Para o número antigo, escreve `steps: n`.
- **`g.lora(...)` com LoRA já activo** e outra configuração é E0534 (AEP-0053). Antes deitava fora os
  adaptadores treinados.
- **`gpt.lora(dropout: p)`** passa a aplicar o *dropout*, e um valor fora de `[0, 1)` é E0534 (AEP-0053).

## Como se verifica

Cada edição tem uma suite de programas com o resultado esperado (`ayize-lang/conformance/`), que a CI corre
em cada PR com essa edição. Um programa que lá esteja tem de continuar a dar o mesmo resultado.

## O que a promessa ainda não cobre

Estes pontos não estão decididos no AEP-0038. Até estarem, conta com que possam mudar entre versões 0.x:

- **A stdlib.** As assinaturas e os resultados das funções dos módulos. Acrescentar um módulo também pode
  esconder um ficheiro local com o mesmo nome.
- **O texto dos erros e dos avisos.** Os códigos (`E0xxx`, `W0xxx`) são o que deves usar em scripts.
- **Os formatos em disco** que o `ayize` escreve, como o dos executáveis de `ayize build`.
- **A interface de C** do runtime nativo e os crates de Rust.
- **O suporte de edições antigas:** se todas para sempre, ou só as últimas.
