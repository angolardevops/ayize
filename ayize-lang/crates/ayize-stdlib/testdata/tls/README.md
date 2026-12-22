# Certificados de TESTE — não usar em produção

Estes ficheiros existem só para os testes do servidor TLS do `http.serve`. As chaves privadas
estão aqui de propósito e são públicas: **nada assinado por esta CA merece confiança**.

| Ficheiro | O que é |
|---|---|
| `ca.pem` | CA de teste auto-assinada ("Ayize Test CA (NAO CONFIAR)"). A chave da CA foi apagada depois de assinar `server.pem`, por isso ninguém pode emitir mais certificados com ela. |
| `server.pem` | certificado do servidor para `localhost` e `127.0.0.1`, assinado por `ca.pem` (EC P-256, válido 100 anos) |
| `server-chain.pem` | `server.pem` seguido de `ca.pem` (uma cadeia com dois certificados) |
| `server.key` | chave de `server.pem` em PKCS#8 (`BEGIN PRIVATE KEY`) |
| `server-sec1.key` | a mesma chave em SEC1 (`BEGIN EC PRIVATE KEY`) |
| `other.key` | uma chave sem relação com `server.pem` (para o erro "a chave não corresponde ao certificado") |

Para os experimentar à mão:

```bash
curl --cacert ayize-lang/crates/ayize-stdlib/testdata/tls/ca.pem https://localhost:8443/
```
