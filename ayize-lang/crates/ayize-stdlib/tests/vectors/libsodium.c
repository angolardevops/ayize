/* Escreve libsodium.txt, com a libsodium 1.0.23. Só serve para refazer o ficheiro: os testes não a usam.
 *   cc libsodium.c -lsodium -o gen && ./gen > libsodium.txt
 *   ./gen open CHAVE SELADO AAD    (em hexadecimal) abre o que a Ayize selou */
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
