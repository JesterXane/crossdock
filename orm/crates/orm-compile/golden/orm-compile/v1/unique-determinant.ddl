CREATE TABLE pim.item (
  id UUID NOT NULL,
  sku TEXT NOT NULL,
  name TEXT NOT NULL,
  note TEXT NOT NULL,
  CONSTRAINT ix_item_pk_id PRIMARY KEY (id),
  CONSTRAINT ix_item_uq_sku UNIQUE (sku),
  BUSINESS KEY (sku),
  FUNCTIONAL DEPENDENCY (sku) -> (name)
);
