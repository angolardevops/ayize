# Vectores de teste da criptografia

| Ficheiro | Origem | Licença |
|---|---|---|
| `wycheproof-*.json` | [C2SP/wycheproof](https://github.com/C2SP/wycheproof), `testvectors_v1`, commit `cb2308fa39a7451e03405ef4796d62dc9924d82d`, sem alterações | Apache-2.0 |
| `x-wing-draft.json` | [draft-connolly-cfrg-xwing-kem](https://github.com/dconnolly/draft-connolly-cfrg-xwing-kem), `spec/test-vectors.json`, commit `984c2f7a93b8f8d8f8073ebb53f9f4ce50b5babd`, sem alterações | documento do IETF |
| `ml-kem-768.txt` | escrito pelo `ml-kem.py` a partir do Wycheproof (mesmo commit) e do [NIST ACVP](https://github.com/usnistgov/ACVP-Server), commit `3adf0837732eab0f801b387692b2db2166687208`, `ML-KEM-*-FIPS203/internalProjection.json`. É uma parte: 3 casos de cada tipo do Wycheproof, e todos os do NIST para o ML-KEM-768 menos a verificação da secreta | Apache-2.0; domínio público |
| `rfc10073.json` | [RFC 10073](https://www.rfc-editor.org/rfc/rfc10073.txt), apêndice E, `id-MLDSA65-Ed25519-SHA512` | documento do IETF |
| `signatures.txt` | escrito pelo `signatures.py` a partir do Wycheproof e do NIST ACVP (os mesmos commits), `ML-DSA-*-FIPS204/internalProjection.json`. É uma parte: 1 caso de cada tipo do ML-DSA-65, e todos os do Ed25519 menos os «acceptable» | Apache-2.0; domínio público |
| `digests.txt` | escrito pelo `digests.py` a partir do NIST ACVP (o mesmo commit), `SHA3-256-2.0` e `SHA3-512-2.0`, só os casos com bytes inteiros; e do [BLAKE3](https://github.com/BLAKE3-team/BLAKE3) 1.8.9, `test_vectors.json` | domínio público; CC0-1.0 |
| `libsodium.txt`, `libsodium-kem.txt`, `libsodium-sign.txt`, `libsodium-password.txt` | escritos pelo `libsodium.c` com a libsodium 1.0.23 (`b31e16007ab367999aa20228e6e47bb069dd0693`) | a do projecto |
