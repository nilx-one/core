# core

The shared Rust core for 0x1.

This repository owns deterministic product behavior shared across official 0x1 clients. Protocol truth remains defined by the canonical [`nilx-one/0x1`](https://github.com/nilx-one/0x1) specification; the normative client boundary is `documents/19-core-client-contract.md` there.

## Workspace

```text
crates/
├── nilxone-contracts        # versioned binding-safe values
├── nilxone-kernel           # deterministic transitions and explicit ports
├── nilxone-bindings-wasm    # WebAssembly translation boundary
├── nilxone-bindings-uniffi  # Swift/UniFFI translation boundary
└── nilxone-test-support     # deterministic fixtures, test-only
```

Dependency direction is one-way: bindings and test support may depend on the kernel and contracts; the kernel may depend only on contracts. Contracts never depend on the kernel or a platform binding.

The current representation shell implements the normative Core contract `0.1.0`: canonical binding-safe identifiers and integer strings, directional version compatibility, closed generic envelopes, deterministic typed failures, explicit external ports, and the native handshake. Production command/event/effect/projection registries remain empty until an owning interaction contract exists.

## Avaia and derived personal state

Core owns facts and deterministic state transitions, not an AI interpretation of a person.

A completed Interaction may become BondChain evidence. Avaia may consume that evidence together with other explicitly permitted signals to derive behavioral patterns, preferences, tendencies, and eventually a stable personal identity model. Those derived values are not BondChain facts and must never rewrite the interaction history that produced them.

```text
Interaction -> BondChain fact -> derived personal state -> Avaia behavior
              authoritative      interpretive             adaptive
```

The boundary is intentional:

- BondChain records what observably happened between exactly two Bonds.
- Preferences, behavioral patterns, traits, and Avaia identity are derived personal state.
- Model output, inference, confidence, or a personality projection never completes an Interaction.
- A derived trait may change as evidence accumulates without changing historical BondChain facts.
- Device-local runtime choices such as model size or quantization do not create a new Bond or a new identity.

Core may expose typed contracts needed to transport or project derived state, but the learning algorithm and model-specific latent representation belong to `nilx-one/ai`.

What an Avaia does next while it is at the wheel — strolling about after a point B, going out, stepping aside for something on the way — is the deterministic [Avaia drive](docs/avaia-drive.md): the host's world layer reports what happened and carries out the commands, and a local model may only pick from the closed menus the drive offers. What it noticed, studied and described is kept on the device, in the [landmark notebook](docs/landmark-notebook.md): a registered client shape that Core does not own.

The [xPing flyover](docs/xping-flyover.md), started by Agreed in the Exclusive or Special subscription cutscene, is presentation only: xPing flies a drawn route from the Bond to a business station, and nothing is recorded.

Each embodiment stands at its own [height](docs/embodiment-height.md): Core draws it once within its model's range, keeps it across model changes, and gives clients only a scale.

Forcing a flight spends the [xPing engine](docs/xping-engine.md)'s energy, which can break it. Which point it flies to is the [courier destination](docs/courier-destination.md) selector: the nearest of the BusinessPoints the host offers, by stable point id; it owns no tier, flight time or arrival.

The [activity-zone catalog](docs/activity-zones.md) groups fine-grained H3
cells around named places and resolves simulated Avaia positions locally.

## Error reporting

Core-owned failures (registration handles, Avaia address and drive, and BondChain contract errors) project to canonical `errors.v1` event JSON through `nilxone_contracts::errors_v1_event`. Core owns the taxonomy and the `error_id` mapping; the host supplies the `event_id` (a fresh UUID per occurrence) and the RFC 3339 `observed_at`, then forwards the bytes to its 4x-errors reporter. Core performs no I/O and generates no identifiers or timestamps.

Browser hosts call `core_failure_report(surface, code)` from the WebAssembly bindings instead. It returns the reporter input (`errorId`, `severity`, `message`, `context`, `tags`) for a failure in Core's closed taxonomy, and the SDK adds `event_id` and `observed_at` itself.

## Local verification

Use the pinned Rust toolchain from `rust-toolchain.toml`:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
python3 scripts/check_architecture.py
```

Dependency license, source, and advisory policy is enforced with `cargo deny check` in CI.

## Contributing

Contributions are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md), [CLA.md](CLA.md), and [TRADEMARKS.md](TRADEMARKS.md) before submitting substantial work.

New authored source files must carry the canonical aiaiaiai copyright signature and `SPDX-License-Identifier: MPL-2.0`. Repository policy CI validates this automatically.

## License

Licensed under the Mozilla Public License, Version 2.0 (`MPL-2.0`). See [LICENSE](LICENSE) and [NOTICE](NOTICE).

---

© 2026 aiaiaiai · aiaiaiai.org

## Shared server authority

[`nilxone-identity`](crates/nilxone-identity/README.md) contains shared Identity
persistence, wallet/entitlement settlement and the Market issuer adapter. It is
server-only and is not a dependency of the portable kernel or client bindings.
Common non-UI rules belong in Core; clients own platform-specific adapters,
including authentication, payment presentation and navigation. A client payment
callback cannot authorize a shared grant.

The [AIS/public-information boundary](docs/ais-public-info.md) adds a separate
0x1 product store keyed by the verified pairwise subject of the `nilx-one`
OIDC client. AIS owns the shared identity; Core owns its 0x1 public projection.
This service is not activated by existing hosts yet. Its product sessions are
active or inactive, one active client per Bond; how a signed-in inactive client
becomes the active one, with the active client's agreement and a completed
sync, is [client activation](docs/client-activation.md).

Core is the engine and the API for every interface: the rules, the wire
contract and the host ports live here, and Web, iOS and a command-line client
are adapters. [Core as the engine and the API](docs/core-api-boundary.md)
records the decision and the order of work.
