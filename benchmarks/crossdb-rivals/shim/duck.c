// DuckDB through its C API. See rivals.h.
#include "rivals.h"

#include <duckdb.h>
#include <stdlib.h>

typedef struct {
  duckdb_database db;
  duckdb_connection con;
  duckdb_prepared_statement lt, between, noop;
} Duck;

static int64_t count_of(duckdb_prepared_statement p) {
  duckdb_result r;
  if (duckdb_execute_prepared(p, &r) != DuckDBSuccess) {
    duckdb_destroy_result(&r);
    return -1;
  }
  int64_t v = duckdb_value_int64(&r, 0, 0);
  duckdb_destroy_result(&r);
  return v;
}

void* rv_duck_new(const int32_t* col, size_t n) {
  Duck* d = calloc(1, sizeof(Duck));
  if (duckdb_open(NULL, &d->db) != DuckDBSuccess || duckdb_connect(d->db, &d->con) != DuckDBSuccess) return NULL;
  if (duckdb_query(d->con, "SET threads = 1", NULL) != DuckDBSuccess) return NULL;
  if (duckdb_query(d->con, "CREATE TABLE t (x INTEGER)", NULL) != DuckDBSuccess) return NULL;
  duckdb_appender a;
  if (duckdb_appender_create(d->con, NULL, "t", &a) != DuckDBSuccess) return NULL;
  for (size_t i = 0; i < n; i++) {
    duckdb_append_int32(a, col[i]);
    duckdb_appender_end_row(a);
  }
  if (duckdb_appender_destroy(&a) != DuckDBSuccess) return NULL;
  if (duckdb_prepare(d->con, "SELECT count(*) FROM t WHERE x < $1", &d->lt) != DuckDBSuccess) return NULL;
  if (duckdb_prepare(d->con, "SELECT count(*) FROM t WHERE x BETWEEN $1 AND $2", &d->between) != DuckDBSuccess)
    return NULL;
  if (duckdb_prepare(d->con, "SELECT 1", &d->noop) != DuckDBSuccess) return NULL;
  return d;
}

int64_t rv_duck_count_lt(void* p, int32_t c) {
  Duck* d = p;
  duckdb_bind_int32(d->lt, 1, c);
  return count_of(d->lt);
}

int64_t rv_duck_count_between(void* p, int32_t lo, int32_t hi) {
  Duck* d = p;
  duckdb_bind_int32(d->between, 1, lo);
  duckdb_bind_int32(d->between, 2, hi);
  return count_of(d->between);
}

int64_t rv_duck_noop(void* p) { return count_of(((Duck*)p)->noop); }

void rv_duck_free(void* p) {
  Duck* d = p;
  duckdb_destroy_prepare(&d->lt);
  duckdb_destroy_prepare(&d->between);
  duckdb_destroy_prepare(&d->noop);
  duckdb_disconnect(&d->con);
  duckdb_close(&d->db);
  free(d);
}
