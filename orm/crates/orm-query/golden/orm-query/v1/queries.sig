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
  run "SELECT * FROM pim.item WHERE sku = $sku"
query names @43:7
  statement query
  rows view
  param sku TEXT
  param since DATE nullable
  column name TEXT
  column brand TEXT collate "und"
  read item index-seek ix_item_uq_sku (sku)
  read brand index-seek ix_brand_pk_id (id)
  run "\n  SELECT i.name, b.name AS brand\n  FROM pim.item i JOIN pim.brand b ON b.id = i.brand_id\n  WHERE i.sku = $sku AND (i.discontinued_on >= $since OR $since IS NULL)\n"
query units @51:7
  statement query
  rows view
  param kind TEXT
  column code TEXT
  read unit index-seek ix_unit_path_by_kind (kind)
  run "SELECT code FROM pim.unit WHERE kind = $kind"
query add_brand @54:7
  statement insert
  rows none
  param id UUID
  param name TEXT
  run "INSERT INTO pim.brand (id, name) VALUES ($id, $name)"
query rename @57:7
  statement update
  rows none
  param id UUID
  param name TEXT
  read item index-seek ix_item_pk_id (id)
  run "UPDATE pim.item SET name = $name WHERE id = $id"
query remove_brand @60:7
  statement delete
  rows none
  param id UUID
  read brand index-seek ix_brand_pk_id (id)
  run "DELETE FROM pim.brand WHERE id = $id"
