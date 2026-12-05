# Domain Guide

_Last updated: 2026-12-05, after JAM-6._

This page explains the supply chain ideas Crossdock simulates, **as the simulator implements them**. Nothing in the domain is implemented yet. Each section below says what is planned and will be filled in as tickets finish.

## Order to cash

Order to cash is the whole path from a customer's order to the money landing in the bank: take the order, reserve stock, pick and ship it, invoice it, collect the payment.

_Status: planned. Milestone 1 (JAM-11 to JAM-20)._

## Warehouse

Zones, bins, stock per bin, allocation of stock to order lines, pick tasks and shipment confirmation.

_Status: planned. JAM-11, JAM-12, JAM-15, JAM-16, JAM-17._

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
