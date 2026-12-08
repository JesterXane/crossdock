/* Prints reference output of the authors' unmodified siphash.c (github.com/veorq/SipHash). The round counts come
   from the compiler command line (-DcROUNDS=.. -DdROUNDS=..), which siphash.c supports. Key: 00 01 .. 0f. Message
   of length n: 00 01 .. (n-1) mod 256, as in the authors' test.c. */
#include <stdio.h>
#include <stdint.h>
#include "siphash.c"

static void line(const char *label, size_t n, const uint8_t *in, const uint8_t *key, size_t outlen) {
    uint8_t out[16];
    siphash(in, n, key, out, outlen);
    printf("%s %zu ", label, n);
    for (size_t i = 0; i < outlen; i++) printf("%02x", out[i]);
    printf("\n");
}

int main(void) {
    uint8_t key[16], in[1000];
    for (int i = 0; i < 16; i++) key[i] = (uint8_t)i;
    for (int i = 0; i < 1000; i++) in[i] = (uint8_t)i;
    printf("siphash-%d-%d\n", cROUNDS, dROUNDS);
    for (size_t n = 0; n < 64; n++) line("out64", n, in, key, 8);
    line("out64", 1000, in, key, 8);
    for (size_t n = 0; n < 64; n++) line("out128", n, in, key, 16);
    line("out128", 1000, in, key, 16);
    return 0;
}
