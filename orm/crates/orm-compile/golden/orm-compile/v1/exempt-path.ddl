CREATE TABLE ref.code (
  id INT32 NOT NULL,
  kind TEXT NOT NULL,
  CONSTRAINT ix_code_pk_id PRIMARY KEY (id),
  PATH by_kind (kind) ALLOW SCAN 'four rows of reference data, read whole'
);
CREATE INDEX ix_code_path_by_kind ON ref.code (kind);
