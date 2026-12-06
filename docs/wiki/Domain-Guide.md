# Domain Guide

_Last updated: 2026-12-05, after JAM-11._

This page explains the supply chain ideas Crossdock simulates, **as the simulator implements them**. Sections marked planned are not built yet.

## Items (product information)

An **item** is something the distributor sells, identified by a **SKU** (stock keeping unit), for example `HK-1001`. The catalog has 20 fictional items, five in each of four verticals: home and kitchen (`HK-`), industrial MRO, meaning maintenance, repair and operations supplies (`MRO-`), packaged food and beverage (`FB-`), and health and personal care (`HP-`). Each item has an English (en-US) description; a few also have a short description for EDI documents.

_Status: built (JAM-11)._

### Units of measure

Units are coded with **UN/CEFACT Recommendation 20**, the international code list used in EDI and e-invoicing:

| Code | Name | Measures |
| -- | -- | -- |
| EA | each | COUNT |
| KGM, GRM, LBR, ONZ | kilogram, gram, pound, ounce (avoirdupois) | MASS |
| MMT, CMT, MTR, INH, FOT | millimetre, centimetre, metre, inch, foot | LENGTH |

Every item's base unit is EA. Items mix metric and imperial units, as real catalogs do.

### Pack hierarchy

Goods are packed in levels. Each level has a **role**:

| Role | Meaning | Package type (UN/CEFACT Rec 21) |
| -- | -- | -- |
| BASE | The each, the smallest unit sold | none |
| INNER | An inner pack of eaches, for example a 6-pack | XPK Package |
| CASE | A shipping case of eaches or inner packs | XCS Case |
| PALLET | A pallet of cases, inner packs or loose eaches | XPX Pallet |
| DISPLAY_SHIPPER | A display unit, ready for the shelf, holding eaches or cases | — |
| DISPLAY_READY_PALLET | A pallet built to go straight onto the shop floor, of cases | — |
| TRANSPORT_LOAD | A load of pallets or display ready pallets | — |

The roles follow the seven GS1 GDSN trade item unit descriptors (below). The three display and transport roles are single-GTIN for now: every level holds one product. Mixed displays come later with bundles and kits (planned).

Which role may contain which is data, not code, so a new customer's rules are new rows. A role either holds a quantity of one level (`pim_contents_roles`, rules in `pim_contents_rules`) or Ti × Hi of one level (`pim_pallet_config_roles`, rules in `pim_pallet_config_rules`):

| Role | States what it holds as | May contain |
| -- | -- | -- |
| INNER | a quantity | BASE |
| CASE | a quantity | BASE or INNER |
| PALLET | Ti × Hi | BASE, INNER or CASE |
| DISPLAY_SHIPPER | a quantity | BASE or CASE |
| DISPLAY_READY_PALLET | Ti × Hi | CASE |
| TRANSPORT_LOAD | a quantity | PALLET or DISPLAY_READY_PALLET |

A case says what it directly contains (for example 12 BASE, or 10 INNER). A pallet is described by **Ti × Hi**: Ti units (usually cases) per layer, Hi layers high. A pallet of Ti 12, Hi 4 holds 48 cases. Pallets of inner packs or of loose eaches are common for bulk goods. The database enforces the rules too, with foreign keys: an item level can only use the kind its role has and a pair the rules allow. A hierarchy that breaks a rule is rejected with a clear message, for example "Level TRANSPORT_LOAD cannot contain BASE; it may contain DISPLAY_READY_PALLET or PALLET." Every hierarchy must reach BASE without cycles. The number of eaches in any level is computed by multiplying down the hierarchy; it is never stored. Each level has its own dimensions and gross and net weight; gross includes packaging, so case and pallet weights grow up the hierarchy.

No seed item uses the display or transport roles yet. The seed covers five shapes: each → case → pallet; each → inner of 100 → case → pallet; each → inner (6 or 12) → case → pallet; each → case; and each only.

### GTINs

A **GTIN** (Global Trade Item Number, GS1) identifies a product at one pack level. GTIN-8, -12, -13 and -14 are accepted and stored as 14 digits, left-padded with zeros. The last digit is a **check digit**: from the right, excluding the check digit, the digits are weighted 3, 1, 3, 1…, summed, and the check digit brings the sum up to a multiple of 10. A case GTIN-14 is an **indicator digit** (1 inner, 2 case, 3 pallet in our seed) followed by the first 12 digits of the each's GTIN-13 and a new check digit. All seed GTINs use GS1 prefix 952, which GS1 reserves for demonstrations and examples.

### Unit conversion

The API converts a quantity between any two levels an item has: `GET /api/pim/v1/items/{id}/conversions?qty=3&from=CASE&to=EA` returns 36 for a 12-pack case. `from` and `to` are level roles (BASE, INNER, CASE, PALLET, DISPLAY_SHIPPER, DISPLAY_READY_PALLET, TRANSPORT_LOAD), and EA is accepted as another name for BASE. A fractional result is returned and flagged: 37 EA to CASE of a 12-pack is 3.0833…, with `isWholeUnits` false, 3 whole cases and 1 EA remaining. A code that is not a role fails with `UnknownUnit`; a role the item lacks fails with `UnitNotSupportedByItem`.

### External codes

Trading partners use other code lists. The catalog maps them to its own codes, inbound (many external codes to one internal code) and outbound (one preferred external code per internal code):

- **X12 element 355** (unit or basis for measurement, version 005010): EA, KG, GR, LB, OZ, MM, CM, MR, IN, FT for units; CA Case, IG Inner Package and PL Pallet/Unit Load for package types. In X12, CS means Cassette, not case.
- **GS1 GDSN TradeItemUnitDescriptorCode**, release 3.1.39 (source: GS1 *GDSN and Shared Code Lists* r3.1.39, 5 October 2026; all seven values are current). Each maps both ways to a level role:

  | GS1 code | GS1 name | Role |
  | -- | -- | -- |
  | BASE_UNIT_OR_EACH | Base Unit or Each | BASE |
  | PACK_OR_INNER_PACK | Pack or Inner Pack | INNER |
  | CASE | Case | CASE |
  | PALLET | Pallet | PALLET |
  | DISPLAY_SHIPPER | Display Shipper | DISPLAY_SHIPPER |
  | MIXED_MODULE | Display Ready Pallet | DISPLAY_READY_PALLET |
  | TRANSPORT_LOAD | Transport Load | TRANSPORT_LOAD |

The conversion API accepts only internal role codes. Translating partner codes happens at the EDI edge (planned).

## Order to cash

Order to cash is the whole path from a customer's order to the money landing in the bank: take the order, reserve stock, pick and ship it, invoice it, collect the payment.

_Status: planned. Milestone 1 (JAM-12 to JAM-20)._

## Warehouse

Zones, bins, stock per bin, allocation of stock to order lines, pick tasks and shipment confirmation.

_Status: planned. JAM-12, JAM-15, JAM-16, JAM-17._

## Trading partners and EDI

Partners send and receive standard X12 EDI documents:

| Transaction set | Name | Direction in order to cash |
| -- | -- | -- |
| 850 | Purchase Order | Partner to distributor |
| 856 | Advance Ship Notice | Distributor to partner |
| 810 | Invoice | Distributor to partner |
| 820 | Payment Order / Remittance Advice | Partner to distributor |

_Status: planned. Partner order generation is JAM-14. Partner file mapping is January work, outside this project._

## Billing

Invoices created from shipments, payments received, invoices closed.

_Status: planned. JAM-18, JAM-19._
