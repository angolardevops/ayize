# ADR-0008 — Execução heterogénea: colocação estática + offload

- **Estado:** Proposto
- **Data:** 2026-12-20
- **Revisores:** Pike (simplicidade), Hugunin, Graydon (determinismo)
- **Portão:** G5 · **Depende de:** ADR-0003, 0004, 0006

## Contexto

- "CPU, GPU e NPU em conjunto" não existe: `best_device()` escolhe um device e tudo corre nele.
- Dividir automaticamente cada operação entre devices raramente compensa: o custo de mover dados
  pelo barramento domina para a maioria das ops, e um escalonador dinâmico introduz
  não-determinismo (contra o invariante 2).
- Onde a combinação **compensa** e é prática estabelecida: (a) estado do optimizador e pesos frios
  no CPU, computação na GPU (*offload* estilo ZeRO-Offload); (b) camadas inteiras em devices
  diferentes (*pipeline* intra-nó); (c) pré-processamento de dados no CPU em paralelo com a GPU.

## Decisão

1. **Colocação estática, decidida antes do passo**, por uma política explícita — nunca por
   *work-stealing* entre devices. A mesma política + o mesmo hardware ⇒ a mesma colocação.
2. **Três políticas, por esta ordem de entrega:**
   - `single` (hoje): tudo num device.
   - `offload`: parâmetros e activações na GPU; estado do optimizador (e, opcionalmente, pesos de
     camadas inactivas) no CPU, com cópias sobrepostas por streams (ADR-0006).
   - `layers`: atribuição de camadas a devices (ex.: as últimas camadas no CPU quando a GPU não chega).
3. **O pipeline de dados** (tokenização, *batching*) corre em `spawn go` no CPU, ligado ao treino por
   `chan` — a concorrência CSP que a linguagem já tem.
4. **Superfície em `.az`:** um campo `placement:` no `train` (`"single"`, `"offload"`,
   `{layers: …}`), especificado num AEP. Sem anotações por op.
5. **Memória unificada** (Apple, alguns APUs): a política `offload` degenera numa cópia nula; o
   `Caps` do ADR-0006 informa.

## Alternativas rejeitadas

- **Escalonador dinâmico por op entre devices:** não-determinista e raramente mais rápido.
- **Anotar cada op com o device em `.az`:** expõe detalhe de hardware ao utilizador (contra Pike).

## Consequências

- "Em conjunto" passa a significar algo verificável: o CPU guarda o que não cabe na GPU e
  prepara os dados; a GPU calcula.
- Custo: gestão de residência e de streams; testes de equivalência offload ↔ single.

## Critério de aceitação

- G5: o mesmo treino com `offload` e `single` produz pesos **bit-idênticos**.
- Com `offload`, o maior modelo treinável numa GPU de 24 GB cresce ≥2× (medido pelo ADR-0010).
