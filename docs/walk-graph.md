<!-- © 2026 aiaiaiai · aiaiaiai.org -->
<!-- SPDX-License-Identifier: MPL-2.0 -->

# Walking graph

Status: Core implementation, moved from Web's `packages/walk-graph` under
[Core as the engine and the API](core-api-boundary.md). Web still uses its
TypeScript copy until it switches to Core's.

`nilxone_contracts::walk_graph` answers one question for every client: how
does an Avaia walk from here to there. It is pure and deterministic. A host
reads the `roads` features of the map tiles it loaded (or hands Core the
tiles' bytes: [vector tile roads](vector-tile-roads.md)), builds the graph,
places points on it and routes between them. Fetching tiles, drawing the walk
and deciding where to go (the [Avaia drive](avaia-drive.md)) stay with the
host and the drive. The drive still never sees a coordinate.

## What it does

- **Builds the graph** from `RoadFeature`s: each feature's `kind` and
  `kind_detail` give a `Surface`, or none for what is not walked along
  (highways, rail, ferries, anything unknown). A way of kind `other` is
  walked only with a known detail: the archive files living streets there,
  beside bus stops, platforms and services. Coordinates are snapped to
  1e-7 degrees. Overlapping copies keep the cheapest surface. Line ends that a
  tile cut a hair short are joined back within 1 m. The same features in any
  order give the same graph, numbering included.
- **Snaps** a point to the nearest enterable place on the graph within 30 m
  by default.
- **Routes** between two positions: Dijkstra over metres weighted by surface,
  ties broken by node index. Nodes the caller rules out (fog) are never
  entered.
- **Reaches** every node from one position at once, optionally bounded by
  cost.

Surface weights per metre: footway 1.0, track 1.3, steps 2.0, street 1.5,
carriageway 3.0; grass, which a caller draws between a point and the graph,
4.0.

## Same bits everywhere

Clients on different platforms must walk the same way. Trigonometry goes
through the `libm` crate, not the platform's `sin` and `cos`, which differ in
the last place between Linux, iOS and Wasm. Rounding follows JavaScript's
`Math.round` (halves toward positive infinity), as the implementation it
replaces did.

`tests/walk_graph_parity.rs` checks the result bit for bit against outputs
captured from Web's TypeScript implementation in
`tests/walk_graph/typescript_parity.json`: six sets of roads (grids in three
hemispheres with clipped tiles, duplicates, bridges and broken lines, two
random networks and an empty one), their graphs, snaps, routes and reach,
with and without fog.

## Bindings

Wasm and UniFFI expose the graph as an object that stays in the runtime's
memory: a host builds it once and snaps, routes and reaches on it without
sending it back.

- **Input.** Road features as JSON *without* coordinates
  (`{"kind","kind_detail"?,"is_bridge"?,"lines":<count>}`), the number of
  points of every line, and every point's longitude and latitude as one
  `Float64Array`. Numbers never pass through text, so no bit is lost and no
  exact float parser is needed.
- **Views.** Node coordinates, edge nodes, lengths, surface codes and bridges,
  and adjacency as offsets into one array: the same graph, as typed arrays.
- **Fog stays the host's.** Core cannot call back into the host, so routing
  and reach take a mask of the nodes a walk may enter, and snapping returns
  every candidate nearest first; the first one the host's fog lets in is the
  snapped place. `snap_candidates`, `route_on_graph_where` and
  `reach_from_where` are the same algorithms the parity test checks.

The binding adds about 107 KB to the Wasm runtime.

Web still uses its TypeScript copy; switching it is a separate change.

### Renderer-independent walking progression

The native contracts crate exposes `AvaiaWalk::from_route(&WalkRoute)` and
`advance(active_ms)` for text and graphical hosts. The route is the planned
pedestrian polyline, not a destination coordinate or weighted routing cost.
The projection returns the simulated E7 coordinate, distance and time
remaining, and whether the route endpoint has been reached. It follows each
turn at 1.4 m/s, without MapLibre, animation frames, or a wall clock.

A host supplies **absolute accumulated active runtime time**. Repeating a
checkpoint is idempotent; an older checkpoint is rejected. A read does not
advance time. An inactive host must not accrue time, and a replacement host
must restore only an accepted checkpoint. This helper does not decide which
host is active or confer permission to persist a coordinate, claim discovery,
or complete an interaction. It does not change physical Bond location.

The start and end may be snapped graph points. Hosts must separately resolve
authorized off-graph approaches and target eligibility; reaching a snapped
endpoint is not evidence of arrival at an arbitrary destination. Missing
graph data or a blocked route must not become a straight-line fallback.
The native helper is an implementation building block; Telegram Gateway
authorization, durable checkpoint ownership and Web/Wasm parity integration
remain separate delivery steps.

### Hosted-device checkpoint

A trusted foreground route executor can use the private
`PublicInfoRepository::{start,read,advance,stop}_hosted_avaia_walk` methods.
The additive `hosted_avaia_walks` table is installed by the combined
legacy/product store's explicit preparation; it stores immutable E7 route
geometry, absolute active elapsed milliseconds, a run id, observer session
digest, and position/activation fences, keyed by the stable bound Bond.
It does not create a second public location.

- Start requires a configured Avaia at the exact published origin, a fresh
  run id, the expected previous run (if any), and an active hosted product
  session. The host must already have checked the owner-selected eligible
  catalog destination and foreground SPECTATE observation. The repository
  intentionally does not accept a chat command, a raw coordinate or an
  arbitrary destination as authorization.
- Each bounded tick (at most 30 seconds of actual active runtime) reconstructs
  the same Core trajectory and writes its derived coordinate to
  `avaia_locations` in the same immediate transaction as the checkpoint.
  Repeated absolute ticks do not move Avaia twice. A read/reopen never accrues
  time. Other hosted sessions may read or stop, but cannot drive that run.
- Session expiration, inactive device, activation freeze, changed epoch,
  newer run, or another published location/teleport prevents a subsequent
  old checkpoint from moving Avaia. Stop fences the old observer; an explicit
  new start replans from the last published position. No Bond location,
  attendance, visit, inventory, payment or BondChain record is mutated.

### Telegram hosted SPECTATE

The signed login host accepts `POST /api/v1/telegram/walk` with private chat
evidence and one command. Read and stop never start a clock. A fresh start
selects an operator-approved route by name, with a unique run ID and the
previous run ID shown to the owner. Only the creating transaction launches
the executor. The hosted client remains active when Telegram is minimized.
Stop, arrival, losing authority or process termination ends progression.
Reopening never reconstructs time. A read reports a run whose executor lease
lapsed before arrival or stop as `interrupted`; it never advances again, and
the owner stops it or starts a new run with it as `previous`.
A superseded route supplies only its replacement fence on the next read.

The catalogue is data in the product store (`hosted_walk_routes`,
`nilxone_identity::walk_routes`), not deployment configuration. The login host
reads the active routes on every request, so approving or retiring a route needs
no deploy or restart. An operator runs **Hosted walk route** in this repository:
- `list` shows the active routes;
- `add` approves a slug (1–24 of `a`–`z` and `_`) with at least two
  space-separated `LATITUDE_E7,LONGITUDE_E7` points;
- `retire` withdraws one.

Then **Identity operator** in aiaiaiai-org/infra executes that request once
against the production store, as for other operator actions.

An active route is immutable: retire it before approving other points under
the same slug. At most twelve are active. Each slug names the endpoint of its
approved directed walk. A walk starting at the current position retains
its original itinerary. Other destinations use the shortest directed path
by millimetres through exact shared E7 vertices. Crossings without a shared
vertex never connect. A position inside a single segment can continue along
it only when Core can reproduce the exact E7 position by interpolation.
Ambiguous interiors and off-network starts offer no connector. Original
point and distance limits still apply. The claim transaction recomputes
reachability from the published position and active catalogue. An empty
catalogue disables starts, never stops. Verify access,
map coverage and endpoints before approval. Do not use player location
records as a catalogue.

Every five seconds (or sooner at the endpoint), the executor checkpoints
active elapsed time. An exclusive lease, held on the host's clock,
blocks legacy coordinate upserts during execution through the
`hosted_walk_guard` trigger, which schema preparation installs. Explicit travel supersedes the walk. Stop and
arrival release the lease. After process loss it expires within 15 seconds.
A stale Web client may show a generic write failure. Live acceptance must
verify this behavior and refresh the Web position before publishing again.

Before activation, run against a test Bond and a verified route in the shared
store. Check duplicate start, progress with chat minimized, stop, stale
callbacks, process loss, and endpoint arrival. Confirm no Bond movement,
visit or interaction records. A real Telegram run requires separate rollout.

---

© 2026 aiaiaiai · aiaiaiai.org
