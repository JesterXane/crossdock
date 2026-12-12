/*
 * The C ABI conformance suite's C driver (DB 27, JAM-754; wiki CrossDB-C-ABI, "Conformance protocol").
 *
 * Reads a step script on standard input, runs each step through libcrossdb's C ABI, and prints the transcript on
 * standard output. It compares nothing: crossdb-abi-conformance (Rust) checks the transcript. It is C11 with no
 * library beyond the C standard library, built with -std=c11 -Wall -Wextra -Werror -pedantic (GCC) or /W4 /WX
 * (MSVC).
 */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "crossdb.h"

/* DB 23's type codes this driver needs (wiki CrossDB-Storage-Format, "Values and types"). */
enum {
    TYPE_INT128 = 0x06,
    TYPE_INT256 = 0x07,
    TYPE_UINT128 = 0x0C,
    TYPE_UINT256 = 0x0D,
    TYPE_DECIMAL = 0x0E,
    TYPE_FLOAT16 = 0x0F,
    TYPE_FLOAT128 = 0x12,
    TYPE_FLOAT256 = 0x13,
    TYPE_NODE = 0x21,
    TYPE_EDGE = 0x22
};

#define MAX_CONNECTIONS 16
#define MAX_PARAMS 64

static void die(const char *what) {
    fprintf(stderr, "conformance: %s\n", what);
    exit(2);
}

/* ---- Input ---- */

/* Reads one line without its LF into a growing buffer. Returns 0 at end of input. */
static int read_line(char **buf, size_t *cap) {
    size_t len = 0;
    int c;
    if (*buf == NULL) {
        *cap = 4096;
        *buf = (char *)malloc(*cap);
        if (*buf == NULL) {
            die("out of memory");
        }
    }
    while ((c = getchar()) != EOF && c != '\n') {
        if (len + 1 >= *cap) {
            char *grown;
            *cap *= 2;
            grown = (char *)realloc(*buf, *cap);
            if (grown == NULL) {
                die("out of memory");
            }
            *buf = grown;
        }
        (*buf)[len++] = (char)c;
    }
    (*buf)[len] = '\0';
    return c != EOF || len > 0;
}

/* Splits a line at single spaces, in place. Returns the number of fields. */
static int split(char *line, char **fields, int max) {
    int n = 0;
    char *p = line;
    while (n < max) {
        fields[n++] = p;
        p = strchr(p, ' ');
        if (p == NULL) {
            break;
        }
        *p++ = '\0';
    }
    return n;
}

static int hex_digit(char c) {
    if (c >= '0' && c <= '9') {
        return c - '0';
    }
    if (c >= 'a' && c <= 'f') {
        return c - 'a' + 10;
    }
    return -1;
}

/* Decodes hex (or "-" for no bytes) into a new buffer; *len is set. The buffer is never NULL. */
static uint8_t *unhex(const char *s, uint64_t *len) {
    size_t n = strlen(s);
    size_t i;
    uint8_t *out;
    if (strcmp(s, "-") == 0) {
        n = 0;
    }
    if (n % 2 != 0) {
        die("odd hex");
    }
    out = (uint8_t *)malloc(n / 2 + 1);
    if (out == NULL) {
        die("out of memory");
    }
    for (i = 0; i < n / 2; i++) {
        int hi = hex_digit(s[2 * i]);
        int lo = hex_digit(s[2 * i + 1]);
        if (hi < 0 || lo < 0) {
            die("bad hex");
        }
        out[i] = (uint8_t)(hi * 16 + lo);
    }
    *len = (uint64_t)(n / 2);
    return out;
}

static unsigned long number(const char *s) {
    char *end = NULL;
    unsigned long v = strtoul(s, &end, 10);
    if (end == s || *end != '\0') {
        die("bad number");
    }
    return v;
}

/* ---- Output ---- */

static void put_hex(const uint8_t *b, uint64_t len) {
    uint64_t i;
    if (len == 0) {
        fputs("-", stdout);
        return;
    }
    for (i = 0; i < len; i++) {
        printf("%02x", (unsigned)b[i]);
    }
}

static void put_error(const crossdb_error_info *e) {
    printf("error %d ", (int)e->status);
    fwrite(e->sqlstate, 1, 5, stdout);
    putchar(' ');
    fwrite(e->code, 1, (size_t)e->code_len, stdout);
    putchar(' ');
    if (e->crossql_code != NULL && e->crossql_code_len > 0) {
        fwrite(e->crossql_code, 1, (size_t)e->crossql_code_len, stdout);
    } else {
        fputs("-", stdout);
    }
    if (e->span_start_line == 0) {
        fputs(" -\n", stdout);
    } else {
        printf(" %u:%u-%u:%u\n", (unsigned)e->span_start_line, (unsigned)e->span_start_column,
               (unsigned)e->span_end_line, (unsigned)e->span_end_column);
    }
}

static void conn_error(crossdb_conn *conn, crossdb_status status) {
    crossdb_error_info e;
    memset(&e, 0, sizeof e);
    e.size = (uint32_t)sizeof e;
    if (crossdb_conn_error(conn, &e) != CROSSDB_OK) {
        die("crossdb_conn_error failed");
    }
    if (e.status != status) {
        die("the error record's status differs from the call's");
    }
    put_error(&e);
}

static int by_text(uint8_t type_code) {
    switch (type_code) {
    case TYPE_INT128:
    case TYPE_INT256:
    case TYPE_UINT128:
    case TYPE_UINT256:
    case TYPE_DECIMAL:
    case TYPE_FLOAT16:
    case TYPE_FLOAT128:
    case TYPE_FLOAT256:
        return 1;
    default:
        return 0;
    }
}

static void put_text(crossdb_batch *batch, uint32_t column, uint64_t row) {
    uint64_t need = 0;
    uint8_t probe[1];
    uint8_t *buf;
    crossdb_status s = crossdb_value_text(batch, column, row, probe, 0, &need);
    if (s != CROSSDB_OK && s != CROSSDB_INVALID_ARGUMENT) {
        die("crossdb_value_text failed");
    }
    buf = (uint8_t *)malloc((size_t)need + 1);
    if (buf == NULL) {
        die("out of memory");
    }
    if (crossdb_value_text(batch, column, row, buf, need, &need) != CROSSDB_OK) {
        die("crossdb_value_text failed with room");
    }
    fputs("text ", stdout);
    put_hex(buf, need);
    putchar('\n');
    free(buf);
}

/* Prints one batch, reading every value from the batch's own buffers. */
static void put_batch(crossdb_batch *batch) {
    const crossdb_batch_header *h = NULL;
    uint32_t c;
    uint64_t r;
    if (crossdb_batch_info(batch, &h) != CROSSDB_OK || h == NULL) {
        die("crossdb_batch_info failed");
    }
    if (h->size < sizeof *h) {
        die("the batch header is smaller than this header's");
    }
    puts("batch");
    for (c = 0; c < h->column_count; c++) {
        const crossdb_column *col = &h->columns[c];
        uint32_t l;
        printf("column ");
        put_hex(col->name, col->name_len);
        printf(" %u %u ", (unsigned)col->type_code, (unsigned)col->layout);
        put_hex(col->descriptor, col->descriptor_len);
        putchar(' ');
        put_hex(col->graph, col->graph_len);
        putchar(' ');
        if (col->label_count == 0) {
            fputs("-", stdout);
        }
        for (l = 0; l < col->label_count; l++) {
            if (l > 0) {
                putchar(',');
            }
            put_hex(col->labels[l].ptr, col->labels[l].len);
        }
        putchar('\n');
    }
    for (r = 0; r < h->row_count; r++) {
        puts("row");
        for (c = 0; c < h->column_count; c++) {
            const crossdb_column *col = &h->columns[c];
            int valid = (int)((col->validity[r / 64] >> (r % 64)) & 1u);
            if (!valid) {
                puts("null");
                continue;
            }
            switch (col->layout) {
            case CROSSDB_LAYOUT_FIXED:
                fputs("value ", stdout);
                put_hex(col->data + r * col->width, col->width);
                putchar('\n');
                break;
            case CROSSDB_LAYOUT_VARIABLE: {
                uint64_t start = r == 0 ? 0 : col->offsets[r - 1];
                fputs("value ", stdout);
                put_hex(col->data + start, col->offsets[r] - start);
                putchar('\n');
                break;
            }
            case CROSSDB_LAYOUT_ELEMENT: {
                uint32_t index;
                const crossdb_element *table = col->type_code == TYPE_EDGE ? h->edges : h->nodes;
                uint64_t count = col->type_code == TYPE_EDGE ? h->edge_count : h->node_count;
                memcpy(&index, col->data + r * 4, 4);
                if (index >= count) {
                    die("an element index is past its table");
                }
                printf("element %llu %u ", (unsigned long long)table[index].graph, (unsigned)table[index].label);
                put_hex(table[index].key, table[index].key_len);
                putchar('\n');
                break;
            }
            case CROSSDB_LAYOUT_HANDLE: {
                uint64_t handle;
                const uint8_t *bytes = NULL;
                uint64_t len = 0;
                memcpy(&handle, col->data + r * 8, 8);
                if (crossdb_value_fetch(batch, handle, &bytes, &len) != CROSSDB_OK) {
                    die("crossdb_value_fetch failed");
                }
                fputs("value ", stdout);
                put_hex(bytes, len);
                putchar('\n');
                break;
            }
            default:
                die("unknown layout");
            }
            if (by_text(col->type_code)) {
                put_text(batch, c, r);
            }
        }
    }
    if (crossdb_batch_release(batch) != CROSSDB_OK) {
        die("crossdb_batch_release failed");
    }
}

/* ---- Running ---- */

struct connection {
    char name[65];
    crossdb_conn *conn;
};

static struct connection connections[MAX_CONNECTIONS];
static int connection_count;

static crossdb_conn *connection(crossdb_db *db, const char *name) {
    int i;
    for (i = 0; i < connection_count; i++) {
        if (strcmp(connections[i].name, name) == 0) {
            return connections[i].conn;
        }
    }
    if (connection_count == MAX_CONNECTIONS || strlen(name) > 64) {
        die("too many connections");
    }
    if (crossdb_connect(db, &connections[connection_count].conn) != CROSSDB_OK) {
        die("crossdb_connect failed");
    }
    memcpy(connections[connection_count].name, name, strlen(name) + 1);
    return connections[connection_count++].conn;
}

/* Runs a prepared statement on the calling thread; prints its batches or its error. Returns 0 on failure. */
static int run_execute(crossdb_conn *conn, crossdb_stmt *stmt, int print) {
    crossdb_batch *batch = NULL;
    crossdb_status s = crossdb_execute(stmt, NULL);
    if (s != CROSSDB_OK) {
        conn_error(conn, s);
        return 0;
    }
    for (;;) {
        s = crossdb_fetch(stmt, &batch);
        if (s == CROSSDB_DONE) {
            return 1;
        }
        if (s != CROSSDB_OK) {
            conn_error(conn, s);
            return 0;
        }
        if (print) {
            put_batch(batch);
        } else if (crossdb_batch_release(batch) != CROSSDB_OK) {
            die("crossdb_batch_release failed");
        }
    }
}

/* Runs a prepared statement through the completion queue. */
static void run_queue(crossdb_conn *conn, crossdb_stmt *stmt, uint64_t tag) {
    crossdb_submission sub;
    crossdb_completion done;
    uint32_t count = 0;
    int32_t status = 0;
    uint32_t i;
    crossdb_stmt *const statements[1] = {stmt};
    crossdb_status s;
    memset(&sub, 0, sizeof sub);
    sub.size = (uint32_t)sizeof sub;
    sub.kind = CROSSDB_SUBMIT_STATEMENT;
    sub.tag = tag;
    sub.statements = statements;
    sub.statement_count = 1;
    s = crossdb_submit(conn, &sub);
    if (s != CROSSDB_OK) {
        conn_error(conn, s);
        return;
    }
    if (crossdb_wait(conn, CROSSDB_WAIT_FOREVER) != CROSSDB_OK) {
        die("crossdb_wait failed");
    }
    memset(&done, 0, sizeof done);
    done.size = (uint32_t)sizeof done;
    if (crossdb_poll(conn, &done, 1, &count) != CROSSDB_OK || count != 1) {
        die("crossdb_poll gave no completion after crossdb_wait");
    }
    if (done.tag != tag) {
        die("the completion's tag differs");
    }
    if (crossdb_reply_status(done.reply, 0, &status) != CROSSDB_OK) {
        die("crossdb_reply_status failed");
    }
    if (status != done.status && status != CROSSDB_OK) {
        die("the reply's status differs from the completion's");
    }
    if (status != CROSSDB_OK) {
        crossdb_error_info e;
        memset(&e, 0, sizeof e);
        e.size = (uint32_t)sizeof e;
        if (crossdb_reply_error(done.reply, 0, &e) != CROSSDB_OK) {
            die("crossdb_reply_error failed");
        }
        put_error(&e);
    } else {
        for (i = 0;; i++) {
            crossdb_batch *batch = NULL;
            s = crossdb_reply_batch(done.reply, 0, i, &batch);
            if (s == CROSSDB_DONE) {
                break;
            }
            if (s != CROSSDB_OK) {
                die("crossdb_reply_batch failed");
            }
            put_batch(batch);
        }
    }
    if (crossdb_reply_release(done.reply) != CROSSDB_OK) {
        die("crossdb_reply_release failed");
    }
}

int main(void) {
    char *line = NULL;
    size_t cap = 0;
    char *f[8];
    int n;
    crossdb_db *db = NULL;
    crossdb_conn *conn = NULL;
    crossdb_stmt *stmt = NULL;
    int queue = 0;
    int failed = 0;
    uint64_t tag = 0;

    if (crossdb_abi_version() >> 16 != CROSSDB_ABI_MAJOR) {
        die("the library is another major version");
    }
    while (read_line(&line, &cap)) {
        n = split(line, f, 8);
        if (strcmp(f[0], "open") == 0 && n == 2) {
            crossdb_open_options o;
            uint64_t len;
            uint8_t *path = unhex(f[1], &len);
            memset(&o, 0, sizeof o);
            o.size = (uint32_t)sizeof o;
            o.abi_major = (uint16_t)CROSSDB_ABI_MAJOR;
            o.abi_minor = (uint16_t)CROSSDB_ABI_MINOR;
            if (crossdb_open(path, len, &o, &db) != CROSSDB_OK) {
                die("crossdb_open failed");
            }
            free(path);
        } else if (strcmp(f[0], "mode") == 0 && n == 2) {
            queue = strcmp(f[1], "queue") == 0;
        } else if (strcmp(f[0], "case") == 0 && n == 3) {
            printf("case %s\n", f[1]);
            conn = connection(db, f[2]);
            failed = 0;
            stmt = NULL;
        } else if (strcmp(f[0], "setup") == 0 && n == 3) {
            uint64_t len;
            uint8_t *text = unhex(f[2], &len);
            crossdb_stmt *s = NULL;
            crossdb_status st;
            if (!failed) {
                st = crossdb_prepare(conn, (uint32_t)number(f[1]), text, len, &s);
                if (st != CROSSDB_OK) {
                    conn_error(conn, st);
                    failed = 1;
                } else {
                    failed = !run_execute(conn, s, 0);
                    if (crossdb_finalize(s) != CROSSDB_OK) {
                        die("crossdb_finalize failed");
                    }
                }
            }
            free(text);
        } else if (strcmp(f[0], "prepare") == 0 && n == 3) {
            uint64_t len;
            uint8_t *text = unhex(f[2], &len);
            if (!failed) {
                crossdb_status st = crossdb_prepare(conn, (uint32_t)number(f[1]), text, len, &stmt);
                if (st != CROSSDB_OK) {
                    conn_error(conn, st);
                    failed = 1;
                    stmt = NULL;
                }
            }
            free(text);
        } else if ((strcmp(f[0], "bind") == 0 || strcmp(f[0], "bindtext") == 0) && n == 4) {
            uint64_t dlen, blen;
            uint8_t *d = unhex(f[2], &dlen);
            uint8_t *b = unhex(f[3], &blen);
            if (!failed) {
                crossdb_status st;
                uint32_t index = (uint32_t)number(f[1]);
                if (f[0][4] == 't') {
                    st = crossdb_bind_text(stmt, index, d, dlen, b, blen);
                } else {
                    crossdb_value v;
                    memset(&v, 0, sizeof v);
                    v.size = (uint32_t)sizeof v;
                    v.descriptor = d;
                    v.descriptor_len = dlen;
                    v.bytes = b;
                    v.bytes_len = blen;
                    st = crossdb_bind(stmt, index, &v);
                }
                if (st != CROSSDB_OK) {
                    conn_error(conn, st);
                    failed = 1;
                }
            }
            free(d);
            free(b);
        } else if (strcmp(f[0], "run") == 0 && n == 1) {
            if (!failed) {
                if (queue) {
                    run_queue(conn, stmt, ++tag);
                } else {
                    (void)run_execute(conn, stmt, 1);
                }
            }
            /* On a poisoned connection only crossdb_disconnect works; it frees the statement. */
            if (stmt != NULL) {
                crossdb_status st = crossdb_finalize(stmt);
                if (st != CROSSDB_OK && st != CROSSDB_POISONED) {
                    die("crossdb_finalize failed");
                }
            }
            stmt = NULL;
            puts("end");
        } else if (strcmp(f[0], "close") == 0 && n == 1) {
            int i;
            for (i = 0; i < connection_count; i++) {
                if (crossdb_disconnect(connections[i].conn) != CROSSDB_OK) {
                    die("crossdb_disconnect failed");
                }
            }
            if (crossdb_close(db) != CROSSDB_OK) {
                die("crossdb_close failed");
            }
            db = NULL;
        } else {
            die("unknown step");
        }
        fflush(stdout);
    }
    free(line);
    if (db != NULL) {
        die("the script did not close the database");
    }
    return 0;
}
