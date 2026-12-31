/* Escreve libsodium.txt, com a libsodium 1.0.23. Só serve para refazer o ficheiro: os testes não a usam.
 *   cc libsodium.c -lsodium -o gen && ./gen > libsodium.txt
 *   ./gen kem > libsodium-kem.txt
 *   ./gen sign > libsodium-sign.txt
 *   ./gen password > libsodium-password.txt   (o sal muda de cada vez)
 *   ./gen check PASSWORD RESUMO               (sai com 0 se conferir)
 *   ./gen open CHAVE SELADO AAD    (em hexadecimal) abre o que a Ayize selou
 *   ./gen enc PUBLICA              combina um segredo com uma chave da Ayize */
#include <sodium.h>
#include <stdio.h>
#include <string.h>

static void hex(const unsigned char *b, size_t n) {
    putchar(' ');
    for (size_t i = 0; i < n; i++) printf("%02x", b[i]);
}

static size_t unhex(unsigned char *out, size_t max, const char *s) {
    size_t n = 0;
    if (sodium_hex2bin(out, max, s, strlen(s), NULL, &n, NULL) != 0) return 0;
    return n;
}

int main(int argc, char **argv) {
    static unsigned char k[32], sealed[8192], aad[512], msg[8192], prk[32];
    unsigned long long n = 0;
    if (sodium_init() < 0) return 2;
    if (argc == 5 && strcmp(argv[1], "open") == 0) {
        unhex(k, sizeof k, argv[2]);
        size_t sl = unhex(sealed, sizeof sealed, argv[3]), al = unhex(aad, sizeof aad, argv[4]);
        if (sl < 40 || crypto_aead_xchacha20poly1305_ietf_decrypt(msg, &n, NULL, sealed + 24, sl - 24, aad, al,
                                                                  sealed, k) != 0) {
            puts("refused");
            return 1;
        }
        fwrite(msg, 1, n, stdout);
        putchar('\n');
        return 0;
    }
    /* Sempre os mesmos bytes, para o ficheiro se poder refazer e comparar. */
    unsigned char seed[randombytes_SEEDBYTES] = "ayize: libsodium test vectors";
    static unsigned char pool[8192];
    if (argc == 2 && strcmp(argv[1], "kem") == 0) {
        static unsigned char pk[crypto_kem_xwing_PUBLICKEYBYTES], sk[32], ct[crypto_kem_xwing_CIPHERTEXTBYTES], ss[32];
        printf("# libsodium %s\n# secreta aleatorio publica capsula segredo\n", sodium_version_string());
        for (int i = 0; i < 20; i++) {
            seed[31] = (unsigned char)(200 + i);
            randombytes_buf_deterministic(pool, sizeof pool, seed);
            if (crypto_kem_xwing_seed_keypair(pk, sk, pool) != 0) return 3;
            if (crypto_kem_xwing_enc_deterministic(ct, ss, pk, pool + 100) != 0) return 3;
            for (int j = 0; j < 32; j++) printf("%02x", sk[j]);
            hex(pool + 100, 64), hex(pk, sizeof pk), hex(ct, sizeof ct), hex(ss, sizeof ss);
            putchar('\n');
        }
        return 0;
    }
    if (argc == 2 && strcmp(argv[1], "password") == 0) {
        static const char *words[] = {"", "a", "correct horse battery staple", "\xc3\xa7orreia"};
        char stored[crypto_pwhash_STRBYTES];
        printf("# libsodium %s\n# password resumo\n", sodium_version_string());
        for (int i = 0; i < 12; i++) {
            size_t memory = (size_t)(i % 3 == 2 ? 19456 : 8 << i % 3 * 5) * 1024;
            if (crypto_pwhash_str_alg(stored, words[i % 4], strlen(words[i % 4]), 1 + (unsigned)i % 5, memory,
                                      crypto_pwhash_ALG_ARGON2ID13) != 0) return 3;
            printf("%s %s\n", words[i % 4], stored);
        }
        return 0;
    }
    if (argc == 4 && strcmp(argv[1], "check") == 0)
        return crypto_pwhash_str_verify(argv[3], argv[2], strlen(argv[2]));
    if (argc == 2 && strcmp(argv[1], "sign") == 0) {
        static unsigned char pk[32], sk[64], sig[64];
        printf("# libsodium %s\n# semente publica mensagem assinatura\n", sodium_version_string());
        for (int i = 0; i < 30; i++) {
            seed[30] = 1, seed[31] = (unsigned char)i;
            randombytes_buf_deterministic(pool, sizeof pool, seed);
            crypto_sign_seed_keypair(pk, sk, pool);
            crypto_sign_detached(sig, NULL, pool + 100, 1 + (size_t)i * 11, sk);
            for (int j = 0; j < 32; j++) printf("%02x", pool[j]);
            hex(pk, 32), hex(pool + 100, 1 + (size_t)i * 11), hex(sig, 64);
            putchar('\n');
        }
        return 0;
    }
    if (argc == 3 && strcmp(argv[1], "enc") == 0) {
        /* Combina um segredo com a publica dada: escreve a capsula e o segredo. */
        static unsigned char pk[crypto_kem_xwing_PUBLICKEYBYTES], ct[crypto_kem_xwing_CIPHERTEXTBYTES], ss[32];
        if (unhex(pk, sizeof pk, argv[2]) != sizeof pk || crypto_kem_xwing_enc(ct, ss, pk) != 0) return 1;
        hex(ct, sizeof ct), hex(ss, sizeof ss);
        putchar('\n');
        return 0;
    }
    printf("# libsodium %s\n# seal chave aad mensagem nonce||cifra||etiqueta\n# kdf segredo info salt saida\n",
           sodium_version_string());
    for (int i = 0; i < 40; i++) {
        seed[31] = (unsigned char)i;
        randombytes_buf_deterministic(pool, sizeof pool, seed);
        size_t al = (size_t)i % 5 * 7, ml = (size_t)i * 9;
        memcpy(sealed, pool + 32, 24);
        crypto_aead_xchacha20poly1305_ietf_encrypt(sealed + 24, &n, pool + 512, ml, pool + 100, al, NULL, sealed, pool);
        printf("seal");
        hex(pool, 32), hex(pool + 100, al), hex(pool + 512, ml), hex(sealed, 24 + n);
        putchar('\n');
    }
    for (int i = 0; i < 40; i++) {
        seed[31] = (unsigned char)(100 + i);
        randombytes_buf_deterministic(pool, sizeof pool, seed);
        char info[32];
        snprintf(info, sizeof info, "ayize test %d", i);
        size_t sl = (size_t)i % 4 * 16, out = 1 + (size_t)i * 13;
        crypto_kdf_hkdf_sha256_extract(prk, pool + 100, sl, pool, 32);
        if (crypto_kdf_hkdf_sha256_expand(msg, out, info, strlen(info), prk) != 0) return 3;
        printf("kdf");
        hex(pool, 32), hex((unsigned char *)info, strlen(info)), hex(pool + 100, sl), hex(msg, out);
        putchar('\n');
    }
    return 0;
}
