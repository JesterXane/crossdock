CREATE TABLE s.holder (
  id UUID NOT NULL,
  "value" TEXT NOT NULL,
  "order" INT32 NOT NULL,
  CONSTRAINT ix_holder_pk_id PRIMARY KEY (id)
);

CREATE TABLE s.a_table_with_a_rather_long_name_for_its_entity (
  id UUID NOT NULL,
  a_reference_to_the_holder_entity UUID NOT NULL,
  CONSTRAINT ix_a_table_with_a_rather_long_name_for_its_entity_pk_id PRIMARY KEY (id),
  CONSTRAINT fk_a_table_with_a_rather_long_name_for_its_entity_a_re_67a3c038 FOREIGN KEY (a_reference_to_the_holder_entity) REFERENCES s.holder (id)
);
CREATE INDEX ix_a_table_with_a_rather_long_name_for_its_entity_fk_a_2ed368f2 ON s.a_table_with_a_rather_long_name_for_its_entity (a_reference_to_the_holder_entity);
