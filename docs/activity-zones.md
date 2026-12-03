# Activity zones

An activity zone is a named group of adjacent H3 resolution-12 cells in the
simulated world. It contains ordinary walkable cells and can mark particular
cells for gameplay. The Core map library ships the authored catalog and resolves
an in-game position to one cell and at most one zone.

## Golden Gate, Kyiv

`kyiv:zoloti-vorota` is the first zone. Its ten cells include the Golden Gate
landmark, three player-trade cells, a planned metro entrance and the existing
0xda-market BusinessPoint. The trade cells mark places for Avaia to sit and offer
items from their inventories. The metro marker is reserved for a future
transport mechanic. The zone geometry and entrance marker are initial gameplay
placements around the [Golden Gate and its namesake station](https://kyivmetro.org/en/how-to-get-to-the-golden-gate-by-metro/).

The shop reference is `{ owner_pub_dress: "0xda-market", number: 0 }`, the same
BusinessPoint ID used for the existing [shop pin and courier destination](https://github.com/nilx-one/web/blob/master/docs/market-points.md). The
zone creates no new shop, destination record, or verification decision. Further
shops can be linked by their own BusinessPoint IDs.

## Client and host contract

Rust consumers use `nilxone_procedural_map::activity_zones::{catalog, locate}`.
Wasm and UniFFI expose the same data via `activity_zones()` and
`activity_zone_at(longitude, latitude)`.

- `activity_zones()` returns the catalog as a JSON array. Features identify
  their H3 cell and one of `landmark`, `player_trade`,
  `future_metro_entrance`, or `business_point`.
- `activity_zone_at()` returns a JSON object with a canonical H3 `cell` and
  a `zone_id`. Outside an authored zone, `zone_id` is `null`. Invalid
  coordinates return `{"error":"invalid_world_position"}`.

The activity-zone cells are finer than resolution-9 world-interest cells.
Movement between cells of the same zone preserves the zone ID. An active
client can compute the lookup locally and publish a zone-presence change
only when the zone ID changes. A future backend can push entry and exit
changes to subscribed clients and Telegram topics. P2P movement, zone
presence transport, trade settlement and metro travel have their own
runtime lifecycle.

Zones use simulated Avaia positions. Membership confers no registry
presence rights, cell activation, purchase authorization or BondChain facts.

<!-- © 2026 aiaiaiai · aiaiaiai.org -->
