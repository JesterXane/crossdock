CREATE TABLE ops.person (
  id UUID NOT NULL,
  name TEXT NOT NULL,
  CONSTRAINT ix_person_pk_id PRIMARY KEY (id)
);

CREATE TABLE ops.knows (
  id UUID NOT NULL,
  a_id UUID NOT NULL,
  b_id UUID NOT NULL,
  CONSTRAINT ix_knows_pk_id PRIMARY KEY (id),
  CONSTRAINT fk_knows_a_id FOREIGN KEY (a_id) REFERENCES ops.person (id),
  CONSTRAINT fk_knows_b_id FOREIGN KEY (b_id) REFERENCES ops.person (id)
);
CREATE INDEX ix_knows_fk_a_id ON ops.knows (a_id);
CREATE INDEX ix_knows_fk_b_id ON ops.knows (b_id);

CREATE TABLE ops.reading (
  id UUID NOT NULL,
  "at" TIMESTAMP WITH TIME ZONE NOT NULL,
  "value" FLOAT64 NOT NULL,
  CONSTRAINT ix_reading_pk_id PRIMARY KEY (id)
);

CREATE TABLE ops.reading_hourly (
  id UUID NOT NULL,
  "at" TIMESTAMP WITH TIME ZONE NOT NULL,
  "value" FLOAT64 NOT NULL,
  CONSTRAINT ix_reading_hourly_pk_id PRIMARY KEY (id)
);
