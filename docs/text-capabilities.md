# Text-client capabilities

`nilxone_api::text_capabilities::TEXT_CAPABILITIES` is the coverage matrix for
text clients (Telegram, Discord, a command line), core #123. Its pinned JSON is
`crates/nilxone-api/fixtures/text-capabilities/v1.json`.

Each row is one Core product capability: the Core projection that owns it, who
may use it, and whether a text client can **read** it and **act** on it:

- `supported`: a route returns Core-owned state or performs a Core-authorized
  action. A `section` names the profile section that the route selects.
- `missing`: Core owns it, but no text route exposes it yet. A client shows
  that it is unavailable. It never shows a placeholder or a cached guess.
- `denied`: a text client must not have it. `signing_device_required` means
  the action needs the Bond's active signing device, and a chat button is not
  a signature. `operator_only` means the operator owns it.
- `not_applicable`: the capability has no such direction.

The manifest grants nothing. Every route still authenticates the provider
sender, resolves the chat's product session and enforces Single Active Client.

A text feature is complete only when its row is `supported` in both
directions, or explicitly `denied`. Each later pull request that adds a route
flips one row and updates the fixture in the same change. Adding a capability
or a state raises `TEXT_CAPABILITIES_VERSION`.
