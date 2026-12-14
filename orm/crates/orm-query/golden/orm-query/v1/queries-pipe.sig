schema pim
check item.name_set @29:9 BOOLEAN
query items_by_brand @33:7
  statement query
  rows entity item
  param brand UUID
  column id UUID
  column sku TEXT
  column name TEXT
  column brand_id UUID
  column discontinued_on DATE nullable
  read item index-seek ix_item_fk_brand_id (brand_id)
  run "\n  FROM pim.item\n  |> WHERE brand_id = $brand\n  |> ORDER BY sku\n"
query item_by_sku @40:7
  statement query
  rows entity item
  param sku TEXT
  column id UUID
  column sku TEXT
  column name TEXT
  column brand_id UUID
  column discontinued_on DATE nullable
  read item index-seek ix_item_uq_sku (sku)
  run "FROM pim.item |> WHERE sku = $sku"
query names @43:7
  statement query
  rows view
  param sku TEXT
  param since DATE nullable
  column name TEXT
  column brand TEXT collate "und"
  read item index-seek ix_item_uq_sku (sku)
  read brand index-seek ix_brand_pk_id (id)
  run "\n  FROM pim.item i\n  |> JOIN pim.brand b ON b.id = i.brand_id\n  |> WHERE i.sku = $sku AND (i.discontinued_on >= $since OR $since IS NULL)\n  |> SELECT i.name, b.name AS brand\n"
query units @52:7
  statement query
  rows view
  param kind TEXT
  column code TEXT
  read unit index-seek ix_unit_path_by_kind (kind)
  run "FROM pim.unit |> WHERE kind = $kind |> SELECT code"
query add_brand @55:7
  statement insert
  rows none
  param id UUID
  param name TEXT
  run "VALUES ($id, $name) |> INSERT INTO pim.brand (id, name)"
query rename @58:7
  statement update
  rows none
  param id UUID
  param name TEXT
  read item index-seek ix_item_pk_id (id)
  run "FROM pim.item |> WHERE id = $id |> UPDATE SET name = $name"
query remove_brand @61:7
  statement delete
  rows none
  param id UUID
  read brand index-seek ix_brand_pk_id (id)
  run "FROM pim.brand |> WHERE id = $id |> DELETE"
