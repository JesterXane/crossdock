schema ops
policy row_security account_region @31:14 BOOLEAN
policy projection balance_by_holder @32:12
  column name TEXT
  column total DECIMAL(38, 2) nullable
policy duality account_doc @37:9
  column id UUID
  column region TEXT
  column holder_name TEXT
policy downsample reading_hours @38:12
  column taken TIMESTAMP WITH TIME ZONE
  column level FLOAT64 nullable
