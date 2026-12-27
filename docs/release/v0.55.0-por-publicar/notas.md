Release das tarefas leves, do motor de bytecode e dos tipos verificados antes de correr: `spawn` passa a usar corrotinas, o interpretador fica várias vezes mais rápido em ciclos, e o `ayize check` conhece os tipos de toda a stdlib. Há várias mudanças que podem partir programas; estão todas na secção seguinte.

## ⚠️ Mudanças que podem partir programas

### Linguagem e tipos
- **O `ayize check` recusa mais programas, antes de arrancarem** (#578, #614): argumentos do tipo errado, a mais ou com um nome que não existe, e funções ou métodos que não existem na stdlib. Uma lista de `int` recusa um `string`; para misturar, anota `list<dyn>`.
- **Argumentos a mais nos métodos dos tipos de base** são erro (`E0581`), e `xs.any(f)` e `xs.all(f)` passam a chamar `f`; antes respondiam sem a chamar (#570).
- **Nomes de argumentos repetidos** (`f(a: 1, a: 2)`) são erro (#588).
- **`sort_desc` e `sort_by`** recusam valores ou chaves que não se comparam (`E0546`). Antes devolviam a lista por ordenar (#587).
- **`"${x:.2f}"`** é erro de sintaxe; antes o formato era ignorado. `const N = 3` também é erro, com a sugestão de usar `let` (#581, #585).
- **Num `defer`**, um nome é a variável que existia quando ele se escreveu (#574).
- **`AYIZE_ENGINE=tree` não existe:** o avaliador antigo foi apagado (#575).

### Tarefas
- **`spawn` usa corrotinas (`green`)**, e não threads do sistema (#626). A ordem, o output e os erros são os mesmos. `AYIZE_SCHED=threads` volta ao modo anterior.

### Biblioteca
- **Saem os módulos `serve` e `deploy`**, que não faziam nada: usa `http.serve` (#607). O comando `ayize serve` mantém-se.
- **`objstore.*`, `uuid.v4`, `uuid.v7`, `dataset.text`, `dataset.lines` e `dataset.jsonl` devolvem `Result`**: junta `?` (#604, #613).
- **No `train`, `epochs` são voltas aos dados.** Para contar passos do optimizador, usa `steps` (#595).
- **`finetune m { ... }`** dá o aviso `W0030`: é o mesmo que `train`, e o `ayize fix` troca a palavra (#595).
- **Um `lr` inválido, dados vazios, formas erradas e argumentos a mais** em `path.*`, `fs.*`, `dataset.*` e `metrics.*` são erros com causa (#588, #604, #613).

### Projectos e testes
- **`ayize test` deixa de correr a `fn main()`.** Passa as suites para o topo do ficheiro ou para uma `fn test_*()` (#606).
- **Não encontrar nenhum teste é um erro;** `--allow-empty` aceita-o. Um teste também reprova se uma tarefa que lançou falhar ou não acabar em 5 s (#620).
- **`Ayize.toml`:** uma chave desconhecida é erro, `tag = "v1.2.0"` é a versão mínima, e `^`, `=`, `*` e `latest` deixam de ser aceites. Duas versões incompatíveis do mesmo pacote dão erro (#598, #617).
- **`ayize publish`** recusa erros de análise, testes a falhar e alterações por submeter (#606).

## Tarefas e canais
- **Trocar mensagens gasta muito menos CPU em `green`.** 100 000 mensagens sem buffer para a `main` passaram de 494 para 55 ms (#603), e com 2 000 tarefas paradas, de 374 para 50 ms (#624). Depois disso, cada troca gasta ainda menos 27 % (#625). São medições em macOS arm64 com o `green` da 0.54.0 e versões intermédias.
- **Acaba o tecto de cerca de 6 000 tarefas vivas em macOS** (#626).
- **O preço:** a ler ficheiros e em `time.sleep`, o `green` gasta 2 a 4 % mais CPU do que o `threads`. Em `http.serve`, os dois empatam.

## Interpretador
- **Todas as funções correm em bytecode** (#571, #572, #574). Contra o motor anterior: `fib` 3 vezes mais rápido, um ciclo simples 5 vezes, e closures 2,6 vezes. O `spawn` e os canais não mudam por esta via.
- **Limite novo (`E0616`):** 65 535 instruções, constantes ou registos por função, e 254 argumentos por chamada.

## Tipos
- **Anotações compostas**, como `(int, string)` e `fn(int) -> int`, e tipos que passam pelos contentores: depois de `let xs = [1, 2]`, `xs[0]` é `int` (#578).
- **Números de tamanho fixo** (`i8` a `u64`, `f32`), operadores de bits e literais como `0xFF` e `1_000` (#592). O JIT corre estes programas no interpretador, e o `build --native` recusa-os com uma mensagem clara.
- **Assinaturas de toda a stdlib** no `check`, no editor e no `ayize doc`, e argumentos por nome nas funções nativas (#614).
- **Ainda não se verifica** o corpo das closures nem os resultados opcionais.

## Treino
- **Ajuste fino no `train`**, com `from:`, `method: gpt.lora(...)`, `steps:`, `seed:` e `val:` (#595).
- **O `train` usa o corpus inteiro.** Antes treinava só com o fim, sem avisar (#580).
- **Um exemplo inválido** é recusado antes do primeiro passo, com os pesos intactos (#586, #588, #590).

## Projectos
- **`ayize new .`, `ayize remove` e `ayize clean`** (#617), e **`--offline` e `--locked`** nos comandos que resolvem dependências (#630).
- **`ayize test` procura em `src/` e `tests/`**, com cada ficheiro num processo próprio (#606, #620).
- **`ayize update`** sobe as versões mínimas no `Ayize.toml` e mostra o que mudou (#598).
- **`ayize build --native`** deixa de usar instruções próprias da máquina que compila; `--cpu=native` repõe-nas (#599).

## Windows
Este release não traz binário de Windows, mas o código passou a ser testado lá em cada alteração. Ficaram corrigidos a aleatoriedade (`uuid`, `crypto`) e os prazos em `http.get` e `http.serve` (#599, #626).

## Documentação
- **Recriada e em inglês** (`ayize serve doc`, `/en/`), com lições, Fundamentos, pesquisa em todo o texto e exemplos que correm nos testes (#570, #579, #611).

## Qualidade
@@Q@@

## Assets
Os binários publicados não incluem o `--jit` nem o `build --native`: para os usar, compila a Ayize com `--features jit` (precisa do LLVM 18).

- `ayize-0.55.0-linux-x64`: binário self-contained (Linux x64, glibc ≥ @@G@@), com GPU (wgpu) e SQL.
- `ayize-0.55.0-macos-arm64`: binário self-contained (macOS Apple Silicon), com GPU (wgpu/Metal) e SQL.
- `ayize-0.2.14.vsix`: extensão VSCode/Antigravity, com as cores e os modelos de código do `train` novo.
