/*
 * Includes the generated crossdb.h alone, under the strict flags (DB 27 decision 15): it must compile with no other
 * header first, with no warning, as C11 (GCC: -std=c11 -Wall -Wextra -Werror -pedantic; MSVC: /W4 /WX). Its static
 * assertions check every struct's size and field offsets on this compiler.
 */
#include "crossdb.h"

int main(void) {
    return CROSSDB_ABI_MAJOR == 1 ? 0 : 1;
}
