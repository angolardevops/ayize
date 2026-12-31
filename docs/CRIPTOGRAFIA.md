# Os crates de criptografia

Nenhum algoritmo criptográfico se escreve neste repositório: usam-se crates mantidos e, onde existem, auditados
(LE-010 e AEP-0063). Esta tabela diz quais, e em que versão.

O teste `crypto_versions` falha se uma versão mudar no `Cargo.lock` sem mudar aqui. Antes de a mudar, lê os avisos
da base [RustSec](https://rustsec.org/advisories/) e as notas da versão nova.

| Crate | Versão | Para quê | Licença |
|---|---|---|---|
| `rustls` | 0.23.49 | TLS | Apache-2.0, ISC ou MIT |
| `ring` | 0.17.14 | as primitivas do TLS | Apache-2.0 e ISC |
| `sha2` | 0.11.3 | SHA-256 e SHA-512 | MIT ou Apache-2.0 |
| `hmac` | 0.13.0 | HMAC | MIT ou Apache-2.0 |
| `chacha20poly1305` | 0.11.0 | `crypto.seal` e `crypto.open` | Apache-2.0 ou MIT |
| `chacha20` | 0.10.2 | a cifra do anterior | MIT ou Apache-2.0 |
| `poly1305` | 0.9.1 | a etiqueta do mesmo | Apache-2.0 ou MIT |
| `hkdf` | 0.13.0 | `crypto.kdf` | MIT ou Apache-2.0 |
| `x-wing` | 0.1.1 | combinar um segredo (`KemPublic`, `KemSecret`) | Apache-2.0 ou MIT |
| `ml-kem` | 0.3.8 | o ML-KEM-768 do anterior | Apache-2.0 ou MIT |
| `x25519-dalek` | 3.0.0 | o X25519 do mesmo | BSD-3-Clause |
| `curve25519-dalek` | 5.1.1 | a curva do anterior | BSD-3-Clause |
| `sha3` | 0.12.0 | `hash.sha3_256` e `hash.sha3_512`; também dentro do `x-wing` | MIT ou Apache-2.0 |
| `shake` | 0.1.0 | SHAKE256, dentro do `x-wing` | MIT ou Apache-2.0 |
| `aws-lc-rs` | 1.20.0 | assinaturas (`VerifyKey`, `SignSecret`) | ISC e Apache-2.0 |
| `aws-lc-sys` | 0.48.0 | a AWS-LC, em C e assembly, do anterior | ISC, Apache-2.0, MIT e BSD-3-Clause |
| `argon2` | 0.6.0 | `crypto.password_hash` e `crypto.password_verify` | MIT ou Apache-2.0 |
| `blake2` | 0.11.0 | o BLAKE2b do anterior | MIT ou Apache-2.0 |
| `blake3` | 1.8.9 | `hash.blake3`, com C e assembly | CC0-1.0 ou Apache-2.0 |
| `pbkdf2` | 0.13.0 | autenticação SCRAM do PostgreSQL | MIT ou Apache-2.0 |
| `sha1` | 0.11.0 | só compatibilidade | MIT ou Apache-2.0 |
| `md-5` | 0.11.0 | só compatibilidade | MIT ou Apache-2.0 |
| `getrandom` | 0.4.4 | bytes aleatórios do sistema | MIT ou Apache-2.0 |
| `subtle` | 2.6.1 | comparar em tempo constante | BSD-3-Clause |
| `zeroize` | 1.9.2 | apagar as chaves da memória | Apache-2.0 ou MIT |

O `chacha20poly1305` declara no README uma auditoria da NCC Group, sem falhas significativas. **O `x-wing` e o
`ml-kem` dizem que nunca foram auditados.** Os outros não declaram nenhuma no README da versão usada. As licenças vêm do
`Cargo.toml` de cada um.

Consultei a base RustSec a 2026-12-27: nenhum aviso abrange estas versões.

## O X-Wing

O X-Wing ainda é um rascunho do IETF (o 11), e o formato pode mudar. É híbrido: se o ML-KEM falhar, o segredo
continua protegido pelo X25519. Isso não cobre um erro de memória ou uma fuga por tempo na implementação.

O rascunho não diz o que fazer com um ponto X25519 de ordem baixa, que só aparece numa cápsula feita de propósito.
A Ayize aceita-o e segue, e a libsodium 1.0.23 recusa-o.

## As assinaturas

O Ed25519 e o ML-DSA-65 são da AWS-LC. A híbrida junta-os como diz o RFC 10073 (`id-MLDSA65-Ed25519-SHA512`): a
montagem está em `ayize-lang/crates/ayize-stdlib/src/sign.rs`, e os vectores do RFC prendem-na.

O `context` do ML-DSA está atrás da feature `unstable` do `aws-lc-rs`, e por isso a versão é fixa.

A AWS-LC aceita uma pública Ed25519 de ordem baixa, com a qual uma assinatura serve para mais do que uma mensagem.
Só acontece com uma chave feita de propósito pelo próprio dono, e a híbrida não tem o problema.

O TLS ainda usa o `ring`. Passar a usar só a AWS-LC é do AEP-0064.

## Os testes

Os vectores de teste estão em `ayize-lang/crates/ayize-stdlib/tests/vectors/`.

A API de chaves do `crypto` é **experimental** até haver uma revisão externa. Não há revisor definido.
