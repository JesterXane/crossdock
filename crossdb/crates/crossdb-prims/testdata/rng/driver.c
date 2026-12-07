/* Prints reference output of the authors' unmodified splitmix64.c and xoshiro256starstar.c (prng.di.unimi.it). */
#include <stdio.h>
#include <inttypes.h>
#define next splitmix64_next
#include "splitmix64.c"
#undef next
#include "xoshiro256starstar.c"

int main(void) {
    static const uint64_t seeds[] = { UINT64_C(0), UINT64_C(1), UINT64_C(0x0123456789ABCDEF), UINT64_MAX };
    for (int k = 0; k < 4; k++) {
        printf("seed %016" PRIx64 "\n", seeds[k]);
        x = seeds[k];
        printf("splitmix64");
        for (int i = 0; i < 8; i++) printf(" %016" PRIx64, splitmix64_next());
        printf("\n");
        x = seeds[k];
        for (int i = 0; i < 4; i++) s[i] = splitmix64_next();
        printf("state %016" PRIx64 " %016" PRIx64 " %016" PRIx64 " %016" PRIx64 "\n", s[0], s[1], s[2], s[3]);
        printf("xoshiro256starstar");
        for (int i = 0; i < 16; i++) printf(" %016" PRIx64, next());
        printf("\n");
        jump();
        printf("after_jump");
        for (int i = 0; i < 4; i++) printf(" %016" PRIx64, next());
        printf("\n");
    }
    return 0;
}
