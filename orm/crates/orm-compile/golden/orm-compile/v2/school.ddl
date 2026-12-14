CREATE TABLE school.course (
  id UUID NOT NULL,
  title TEXT NOT NULL,
  teacher TEXT NOT NULL,
  book TEXT NOT NULL,
  CONSTRAINT ix_course_pk_id PRIMARY KEY (id),
  MULTIVALUED DEPENDENCY (id) ->> (teacher),
  JOIN DEPENDENCY (id, title), (id, teacher, book)
);
