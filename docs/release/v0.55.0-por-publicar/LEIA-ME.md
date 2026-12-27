# v0.55.0: release preparado e não publicado

Parado a 2026-12-27. Este ramo parte de `6af3d81a` (#626); a `main` já tinha então mais 421 commits.

- **Feito em 2026-12-25, sobre este ramo:** bumps (0.55.0, VSIX 0.2.14), CHANGELOG, notas (`notas.md`), 1820 testes
  sem falhas, conformance 91/91 em macOS arm64 e Linux x64 (`threads` e `green`).
- **Medição de CPU:** `docs/language-engineering/benchmarks/results/2026-12-25-m5pro-compare.json` (commit
  `860c18b1`). As 11 afirmações de CPU verificam-se. O `hello` passou de 6,2 para 7,4 ms e gasta mais 2 MB.
- **Em falta:** a medição de rede. A única corrida apanhou compilações a meio e não vale. Sem ela, o job `claims`
  recusa a versão nova; por isso o `docs/claims.toml` ainda aponta para os resultados da 0.54.0.

Para publicar a partir de uma `main` mais recente, tudo tem de ser compilado, testado e medido de novo, CPU
incluída, e as notas têm de cobrir o que entrou depois do #626. Nas notas faltam preencher `@@Q@@` (qualidade) e
`@@G@@` (glibc mínima; neste ramo, 2.35).

Os guiões são os usados nesta máquina e pedem a variável `S`, com o repositório em `$S/wt4`. `medir.sh` espera
que a máquina esteja parada e rejeita uma corrida com compilações a meio.
