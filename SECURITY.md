# Política e postura de segurança da Ayize

> **Honestidade primeiro:** nenhum software pode *garantir* estar "à prova de
> exploits/malware". O que se garante é uma postura de **defesa em profundidade**,
> **auditável** e **testada** — e a redução contínua da superfície de ataque. Este
> documento descreve o estado real e como reportar problemas.

## Modelo de ameaça

A Ayize executa código `.az` e **lê input não-confiável**: ficheiros de modelos
(safetensors/GGUF/ONNX/SQLite), `tokenizer.json`/`tokenizer.model`, JSON/YAML/TOML/CSV,
respostas HTTP, e dados de rede. Cada um destes é uma superfície de ataque (ficheiro
malicioso → pânico/leitura fora-de-limites/DoS).

## Mitigações em vigor

- **Sem `unsafe`** em todo o interpretador e stdlib, exceto FFI deliberada e isolada
  (`dlpack`, uma chamada em `os`). Sem `unsafe` ⇒ sem classes inteiras de bugs de memória.
- **Sem dependências de terceiros** além do `rustls` (TLS), reduzindo o risco de
  *supply-chain*. Os parsers de formatos são todos próprios e *bounds-checked*.
- **Parsing defensivo:** todos os parsers binários (GGUF, ONNX, safetensors, SQLite,
  SentencePiece protobuf) usam acessos verificados e devolvem `Err` — **nunca `panic`**
  com input corrompido. Validado por *fuzz* (ex.: SQLite com 3000+ ficheiros
  corrompidos → zero pânicos).
- **Tetos de recurso (anti-DoS):** profundidade de recursão (`MAX_CALL_DEPTH`),
  profundidade de aninhamento em JSON/YAML/TOML, tamanho máximo de corpo HTTP, limites de
  *overflow* e ciclos em B-trees/cadeias.
- **Defesa SSRF:** o cliente `http` recusa, por omissão, alvos internos (loopback, redes
  privadas, link-local incl. o IP de metadata da cloud).
- **Aritmética verificada:** *overflows* inteiros são `checked_*` (no JIT, viram erro
  `E0521`; nos parsers, `Err`).
- **Cripto:** nunca *hand-rolled* — TLS via `rustls`; HMAC/SHA via implementações
  testadas contra vetores conhecidos (RFC).
- **Erros como valores, nunca silêncio:** um erro aponta a causa raiz (pilar); não há
  corrupção silenciosa de dados.

## O que ainda NÃO está coberto (honesto)

- **Auditoria de segurança formal / *fuzzing* contínuo** de todos os parsers (só alguns
  têm *fuzz* hoje) — é um esforço em curso (ver AEP de hardening planeado).
- **Sandbox de capacidades:** `os.exec`/`fs`/`net` dão acesso ao sistema; um programa
  `.az` confiável tem o poder do utilizador que o corre. Não há ainda um modo *sandbox*
  que restrinja capacidades por política.
- **Isolamento entre tarefas:** o modelo de concorrência é cooperativo; não há
  isolamento de memória entre goroutines (partilham o interpretador).

## Roteiro de hardening (planeado)

1. *Fuzzing* sistemático de **todos** os parsers de formato (cargo-fuzz/AFL-style), em CI.
2. Auditoria de **cobertura de testes por builtin** (cada módulo: caminho feliz + erros +
   limites + segurança).
3. Painel `ayize-code-review` focado em segurança (perspetiva Graydon) a cada release.
4. Modo *sandbox* opcional (negar `os/fs/net` por política).

## Reportar uma vulnerabilidade

Abrir um *issue* privado / contactar os mantenedores (`angolardevops`). Não divulgar
publicamente antes de uma correção. Cada correção de segurança leva um teste de
regressão.
