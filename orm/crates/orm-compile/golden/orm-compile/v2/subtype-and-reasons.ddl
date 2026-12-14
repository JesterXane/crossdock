CREATE TABLE pim.item (
  id UUID NOT NULL,
  sku TEXT NOT NULL COLLATE "und",
  ti INT32 NOT NULL DEFAULT 1,
  CONSTRAINT ix_item_pk_id PRIMARY KEY (id),
  CONSTRAINT ix_item_uq_sku UNIQUE (sku),
  BUSINESS KEY (sku),
  CONSTRAINT ti_positive CHECK (ti > 0)
);

CREATE TABLE pim.discontinued_item (
  item_id UUID NOT NULL,
  on_date DATE NOT NULL,
  note TEXT NULL NULLABLE REASON 'a note is written only when the buyer gives one',
  feed DOCUMENT NOT NULL ATOMIC REASON 'kept verbatim as the supplier sent it',
  tag_ids TEXT NOT NULL ATOMIC REASON 'the supplier''s own tag string, read only as one value',
  CONSTRAINT ix_discontinued_item_pk_item_id PRIMARY KEY (item_id),
  CONSTRAINT fk_discontinued_item_item_id FOREIGN KEY (item_id) REFERENCES pim.item (id),
  PATH by_date (on_date)
);
CREATE INDEX discontinued_by_date ON pim.discontinued_item (on_date, item_id);
