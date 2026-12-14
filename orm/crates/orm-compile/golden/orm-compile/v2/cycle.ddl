CREATE TABLE org.department (
  id UUID NOT NULL,
  head_id UUID NOT NULL,
  CONSTRAINT ix_department_pk_id PRIMARY KEY (id)
);
CREATE INDEX ix_department_fk_head_id ON org.department (head_id);

CREATE TABLE org.employee (
  id UUID NOT NULL,
  department_id UUID NOT NULL,
  manager_id UUID NOT NULL,
  CONSTRAINT ix_employee_pk_id PRIMARY KEY (id),
  CONSTRAINT fk_employee_department_id FOREIGN KEY (department_id) REFERENCES org.department (id),
  CONSTRAINT fk_employee_manager_id FOREIGN KEY (manager_id) REFERENCES org.employee (id)
);
CREATE INDEX ix_employee_fk_department_id ON org.employee (department_id);
CREATE INDEX ix_employee_fk_manager_id ON org.employee (manager_id);

ALTER TABLE org.department ADD CONSTRAINT fk_department_head_id FOREIGN KEY (head_id) REFERENCES org.employee (id);
