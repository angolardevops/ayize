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
| `pbkdf2` | 0.13.0 | autenticação SCRAM do PostgreSQL | MIT ou Apache-2.0 |
| `sha1` | 0.11.0 | só compatibilidade | MIT ou Apache-2.0 |
| `md-5` | 0.11.0 | só compatibilidade | MIT ou Apache-2.0 |
| `getrandom` | 0.4.4 | bytes aleatórios do sistema | MIT ou Apache-2.0 |
| `subtle` | 2.6.1 | comparar em tempo constante | BSD-3-Clause |
| `zeroize` | 1.9.2 | apagar as chaves da memória | Apache-2.0 ou MIT |

Nenhum destes crates declara uma auditoria independente no README da versão usada. As licenças vêm do `Cargo.toml`
de cada um.

A API de chaves do `crypto` é **experimental** até haver uma revisão externa. Não há revisor definido.
