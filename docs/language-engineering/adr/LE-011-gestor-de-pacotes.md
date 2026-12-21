# LE-011 — Gestor de pacotes: descentralizado, verificável, sem promessas silenciosas

- **Estado:** Aceite com ajuste no ponto 4 (2026-12-21, pelo mantenedor)
- **Data:** 2026-12-21
- **Revisores:** Pike (dono), Graydon
- **Relacionados:** `docs/PACKAGES.md`, [LE-015](LE-015-compatibilidade-retroactiva.md), [plano da toolchain](../AYIZE_TOOLCHAIN_PLAN.md)

## Contexto

O modelo é o do Go, sem registo central ([toolchain](../evidence/audit-toolchain.md)):

- dependências por git (tag ou rev) e por path;
- `Ayize.lock` com o SHA do commit;
- cache em `~/.ayize/cache/git`;
- semver só com `^`.

## Problema

- A resolução de conflitos não é MVS: a primeira resolução ganha (`resolve.rs:206`).
- O lockfile não tem hash de conteúdo.
- `[workspace] members` é parseado e ignorado (`manifest.rs:118`): uma promessa silenciosa.
- `edition` também é parseada e ignorada.
- Não há `ayize remove` nem `--offline`.
- Depende de `git` no sistema.

## Alternativas

| Opção | Avaliação |
|---|---|
| A. Registo central (crates.io) | Custo operacional e de segurança permanente; prematuro para a comunidade actual |
| B. Manter como está | As promessas silenciosas violam o invariante 1 |
| **C. Git descentralizado + MVS + hash de conteúdo + workspaces reais ou erro** | **Escolhida** |

## Evidências

Ver o Problema.

## Trade-offs

Sem registo não há descoberta centralizada nem nomes únicos; aceita-se, como no Go antes do proxy.

## Decisão

1. **Manter o modelo git/path** descentralizado.
2. **MVS** (*minimal version selection*): reprodutível sem lockfile e determinista.
3. **Hash de conteúdo** (SHA-256 da árvore) no `Ayize.lock`, verificado em cada checkout.
4. **Workspaces:** implementar com um lockfile partilhado. Até lá, `[workspace]` nunca é
   ignorado em silêncio. **Ajuste aceite (P0), seguindo o [LE-015](LE-015-compatibilidade-retroactiva.md):**
   - na próxima release, um **aviso com código** diz que `[workspace]` é ignorado e ainda não
     está implementado;
   - na release seguinte, esse aviso passa a **erro claro**, até os workspaces existirem.
5. **`ayize remove`** e **`--offline`** (usa só a cache e falha se faltar algo).
6. **Sem registo central agora.** Reabrir se o número de pacotes públicos o justificar.

## Justificação

O MVS e o hash de conteúdo dão as garantias do `go.sum` sem infra-estrutura central.

## Consequências

- O formato do lock ganha um campo; os locks antigos são migrados por `ayize update`.

## Riscos

- O MVS muda as versões resolvidas em relação à resolução actual. Mitigação: `ayize update`
  mostra o diff antes de escrever.

## Estratégia de validação

- Um teste com um diamante de dependências que resolve igual em duas máquinas.
- Uma árvore alterada no remoto com a mesma tag é detectada (hash diferente).
- Um manifesto com `[workspace]` dá o aviso com código na próxima release e um erro claro na
  seguinte, até a funcionalidade existir.

## Condições para revisão

- Mais de cerca de 200 pacotes públicos, ou um incidente de supply chain.
