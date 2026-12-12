schema s
query brand_of_sku @18:7
  statement query
  rows entity brand
  param sku TEXT
  column id UUID
  column name TEXT
  read brand index-seek ix_brand_pk_id (id)
  read item index-seek ix_item_uq_sku (sku)
  run "FROM s.brand |> JOIN s.item ON item.sku = $sku AND item.brand_id = brand.id |> SELECT brand.id, brand.name"
query items_of_brand @21:7
  statement query
  rows entity item
  param name TEXT
  column id UUID
  column sku TEXT
  column name TEXT
  column brand_id UUID
  read item index-seek ix_item_fk_brand_id (brand_id)
  read brand index-seek ix_brand_uq_name (name)
  run "\n  FROM s.item\n  |> JOIN s.brand ON brand.id = item.brand_id\n  |> WHERE brand.name = $name\n  |> SELECT item.id, item.sku, item.name, item.brand_id"
