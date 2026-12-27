# chat-pq: chat cifrado, distribuído e concorrente em Ayize

Exemplo do módulo `crypto`. **Não usar em produção:** ninguém de fora reviu ainda a API de criptografia nem este
protocolo. Não precisa de instalar nenhuma biblioteca, nem de autorizar FFI.

## Correr

    cd ayize-lang/examples/chat-pq

    # identidades (uma vez); troquem os ficheiros .pub por um meio de confiança
    EU=ana   ayize run src/cliente.az
    EU=bruno ayize run src/cliente.az

    # dois relays federados, em terminais ou máquinas diferentes
    ESCUTA=127.0.0.1:7001 ayize run src/relay.az
    ESCUTA=127.0.0.1:7002 PARES=127.0.0.1:7001 ayize run src/relay.az

    # os dois lados da conversa
    RELAY=127.0.0.1:7001 EU=ana   COM=bruno ayize run src/cliente.az
    RELAY=127.0.0.1:7002 EU=bruno COM=ana   ayize run src/cliente.az

## Protocolo

| Passo | Mecanismo |
|---|---|
| Identidade | ML-DSA-65 e Ed25519 juntos; a chave pública do par tem de existir em `chaves/<par>.pub` |
| Segredo da sessão | X-Wing (X25519 e ML-KEM-768), com chaves novas em cada sessão |
| Chaves de mensagem | `crypto.derive` do segredo e de tudo o que foi trocado, uma por direcção |
| Mensagens | XChaCha20-Poly1305, com um contador dentro da cifra |

O aperto de mão tem três passos. «Menor» é quem tem o nome menor.

| Passo | De → para | Dados | A assinatura cobre também |
|---|---|---|---|
| `ola` | os dois | um desafio de 32 bytes, ao acaso | |
| `chave` | maior → menor | uma chave X-Wing nova | o desafio do menor |
| `kem` | menor → maior | o segredo, para essa chave | a chave e o desafio |

Cada assinatura leva no `context` o passo, quem envia e quem recebe. As mensagens não vão assinadas: só os dois têm
a chave da sessão, e assim ninguém fica com uma prova do que o outro escreveu.

## Os ataques

`cargo test -p ayize-cli --test chat_pq` põe um relay hostil entre dois clientes. Cada ataque corre duas vezes: contra
o programa, onde tem de falhar, e contra uma cópia sem a defesa, onde tem de resultar.

| Ataque | O que o trava |
|---|---|
| Espiar | a cifra |
| Alterar uma mensagem | a etiqueta da cifra |
| Repetir uma mensagem | o contador |
| Repetir uma conversa antiga | o desafio |
| Trocar a chave do outro | a assinatura |
| Identidade falsa | a assinatura |

## Limites conhecidos

- O relay vê quem fala com quem, quando, e o tamanho das mensagens. Pode também não as entregar: o programa avisa de
  um buraco quando chega a mensagem seguinte.
- A chave da sessão não muda durante a conversa (não há *ratchet*).
- A chave privada fica em `chaves/` sem cifra, só legível pelo dono (`chmod 600`: macOS e Linux).
- Só conversas a dois. Mensagens para quem está desligado perdem-se. Uma fila cheia descarta, com registo.
- Os relays não se autenticam entre si. Cada par de relays liga-se uma só vez e em malha completa.
- As tarefas de um relay são concorrentes, não paralelas; o paralelismo vem de ter vários processos.
- Corre com `ayize run`. O `ayize build --native` ainda não compila tarefas nem canais.
