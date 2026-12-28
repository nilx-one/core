# Exploration v1 (experimental)

Product direction: [0x1#116](https://github.com/nilx-one/0x1/pull/116).
`exploration_v1(request: &str) -> String` is exported by contracts, Wasm and
UniFFI. This opt-in proposal has no live activation or persistence. Balance
and the new duration policy require review before use. Existing reveal,
eligibility, movement, orb and wallet contracts remain in force.

## Find radar

The trusted host supplies a fresh authorized snapshot. Coordinates are
GeoCoordinate E7 decimal strings. Use only candidates visible to the owner.

```json
{"radar":{"observer":"manual_bond","at":{"longitude_e7":"0","latitude_e7":"0"},"selected":"a","signals":[{"id":"a","at":{"longitude_e7":"0","latitude_e7":"1000"},"rarity":"uncommon","find":{"kind":"seeds","source":"walk"},"refusal":null}]}}
```

Observer is manual_bond or spectate_avaia. Unique opaque IDs are required.
Rarity is a v3 code. Find is seeds (source walk, flight or cell), item
(catalog_id) or orb (no additional fields). Refusal must be present even
when null; null represents the host's explicit no-refusal verdict.

Distance uses the same rounded-down whole metres as existing Core reach
validators. Within 30 m the nearest signal in each compass sector wins;
distance at centimetre precision breaks ties before lexicographic ID. The
separate selected projection follows the original ID even if another
candidate wins that sector. Null means the selection is currently absent
from the projection. The central square, at most 5 m east or west and 5 m
north or south of the observer (about 10 by 10 m), is here: it has no
compass direction and shows only its nearest signal, under the same tie
rules. Within 15 m the view also contains inspect and refusal. Strict
trail pickup reach and inclusive cell-orb reach remain distinct; inspect
does not authorize pickup. Seed amounts 10/30/50/100/150 are proposed
previews, never wallet grants.

## Cell radar

```json
{"cell_radar":{"at":{"longitude_e7":"0","latitude_e7":"0"},"selected":"c","cells":[{"id":"a","at":{"longitude_e7":"-1200","latitude_e7":"1400"}},{"id":"b","at":{"longitude_e7":"0","latitude_e7":"1500"}},{"id":"c","at":{"longitude_e7":"1300","latitude_e7":"1300"}}]}}
```

Use Avaia's accepted SPECTATE position and authorized adjacent cell IDs
with their actual approach anchors from the cell system. The same compass
sectors and nearest rules apply. The 30 m range does not: the host already
names the only cells that count, and a neighbour's anchor is typically
some 200 m away. Each result contains id, distance_m and
at_reveal_distance (strictly below 5 whole metres). The selected result
also contains direction.

The central square of the find radar does not apply to cells. A cell keeps
its compass direction until at_reveal_distance is true, and is here only
while it is true. When several cells are here, only the nearest is shown;
selected still follows the original ID.

The button itself can show the cell symbol and distance, with no arrow:
its location conveys its direction. Keep the rendered cell ID associated
with the button; do not resolve a stale press against a later sector
projection. Request authorized movement to the selected cell using the
existing route operation. Only accepted movement changes the projection.
Before starting a reveal on arrival, the host revalidates distance, cell
eligibility, ownership, active capability and energy. The readiness flag
is only geometry, not authorization to reveal.

## Pacing

```json
{"pacing":{"state":{"revision":0,"at_ms":0,"credit_ms":36000000,"job":null},"expected_revision":0,"now_ms":0,"action":{"start":{"cell":"c","distance_m":20,"artifacts":1}}}}
```

Here distance_m is Bond–Avaia proximity, distinct from cell approach reach.
Proposed fixed-at-start curve preserves the near policy through 4500 m,
then interpolates to a 60-minute cap at 1000 km. The host attests need,
capability, cell reach and other eligibility before accepting start.
Credit uses milliseconds of eligible rest, capped at 36,000,000; each
accepted start spends 4,500,000. It is separate from life needs.

Actions: start, work, pause, resume, cancel, rest, idle. Work records only
attested elapsed active work. Record work before pause. Resume uses the
remaining duration, with no second charge. Rest is permitted without a
job or while paused when the host attests eligible rest; active work
cannot earn rest. Cancellation gives no refund. Idle advances the clock
without credit, for example on unobserved restart. No offline work is
inferred.

Success returns state and completed (cell ID or null). Errors are stale
(revision mismatch, even on an older clock), exhausted (with
rest_needed_ms and credit_ms), or invalid (malformed input or invalid
transition). Errors do not persist changes. The trusted host serializes
all accepted transitions with compare-and-swap on persisted revision,
stores completion atomically, and enforces an authoritative clock. No
client can supply its own state or claim a completion directly.

© 2026 aiaiaiai · aiaiaiai.org
