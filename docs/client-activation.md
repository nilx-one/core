<!-- © 2026 aiaiaiai · aiaiaiai.org -->
<!-- SPDX-License-Identifier: MPL-2.0 -->

# Client activation: moving the active client

Status: Core-owned rules, not activated in any host. Wire contract in `nilxone-api::activation`, authority in `nilxone-identity` (`PublicInfoRepository`). Owner decisions of 2026-11-12. Aligned on 2026-12-06 with the hosted device model, see [Alignment with the hosted device model](#alignment-with-the-hosted-device-model).

The source contract is 0x1 `documents/15-devices-and-recovery.md` (Single Active Client, Hosted Device, activation freeze) and `documents/15-telegram-browser-session-handoff.md` (hosted-to-native activation), as amended in [nilx-one/0x1#86](https://github.com/nilx-one/0x1/pull/86), [#98](https://github.com/nilx-one/0x1/pull/98), [#99](https://github.com/nilx-one/0x1/pull/99) and [#100](https://github.com/nilx-one/0x1/pull/100).

## Alignment with the hosted device model

The rules below were written for one session model with a single active session across every client of a Bond. 0x1 now separates three things, and this document keeps them apart:

- **Core is a library.** Every client embeds it. It is not an API and not a server. The machinery described here (sessions, requests, the epoch, the data in transit) is Core code that a **hosted runtime** links and runs against its own store. The hosted runtime is today the server host, `nilx-one/web`, and its store is the Bond's [hosted device](https://github.com/nilx-one/0x1/blob/master/documents/15-devices-and-recovery.md#hosted-device).
- **Hosted clients are one client.** The Telegram chat, the Mini App and a browser keep no Bond state, so they act through the hosted device and are active **together**. Moving between them is not an activation. Activation exists between the hosted client and a **native device** (a client that runs Core locally and keeps its own key and state), and between two native devices.
- **The centralized API is narrow.** A native client reaches the hosted runtime only through the routes below, to ask, approve and carry the data of one activation, and for public data. It never sends its keys, and the hosted runtime never reads the data in transit.

What the current code does not do yet, and the target it moves to:

| Area | Code today | Target (0x1 #98–#100) |
| --- | --- | --- |
| Hosted clients | A new hosted sign-in beside an active hosted session waits for one of them to approve it, see [Hosted login approval](#hosted-login-approval). The device switch moves `active_device` to the asking client's device and activates only the asking session. | The signing authority moves with the switch as well (see Signing authority). |
| Sign-in with no active session | Active only on the device that holds the Bond's `active` key (`public_profiles.active_device`: `hosted` or `native:<id>`), see [Sessions](#sessions). Every Bond is `hosted` today, so nothing changes until a native device exists; the rule is in place before it does. | Active only on the device that holds the `active` key. A native device holding it keeps it when every session ends; a sign-in elsewhere stays inactive and asks once the key holder is active, or goes through `REC-REQ`. |
| Activation freeze | Enforced for experience carry, independent parked-state mutations, migration proof/confirmation/commit, new Bond provisioning and new requests (see [The freeze](#the-freeze)). Signing is not part of this code. | From approval to the end of a request that moves the active device, Core refuses every Bond write, the `active` device signs only the completing transition, and a session that signs in stays inactive until the request ends. |
| Hosted actions | One order per Bond: every submission runs in one write transaction. A client-generated `action_id` (32 lowercase hex) makes a submission idempotent; the outcome is stored, and a repeat returns it and signs nothing. An `action_id` reused for another payload is refused. The signing key sits behind a port; a test double stands in. | Retention of the stored outcome is open in 0x1; here it is kept. The real signing service and the typed "no longer applies" refusal come with the hosted store. |
| Signing authority | The completing switch that moves the `active` key to another device commits a `DEVICE-TRANSITION` record (`product_device_transitions`: seq, request id as `transition_id`, previous and next device, the completed sync digest, time, two signatures) in the same transaction as the session switch. The signatures come through the `TransitionSigner` port; with none connected the record is stored unsigned, and a signer that is down fails and rolls back the switch. A switch within the same device records nothing. | Devices are named by their `device` value, not yet by public key; the real signers and `DEVICE-SUCCEED` carrying wait for native devices. |
| Hosted state | A hosted session keeps no device state: when one answers a request its agreement is the switch and nothing is uploaded (`approver_keeps_state = 0` is recorded from the answering session's device, `hosted`, not from the chat). Parked data is still the transitional copy of that state. | The hosted store is the hosted device's state, kept per Bond. Parked data is a transitional device-state copy and is retired once the hosted store holds that state. |
| Concurrent hosted actions | Not defined. | One order per Bond, and each explicit action signed at most once. The conflict rules are open in 0x1. |

Each row is its own change. Until it lands, the sections below describe what the code does, and the target column wins where they differ. Nothing here activates a native device: none exists yet.

## The rule

A Bond's signed-in clients are product sessions. A session is **active** or **inactive** and nothing else. The hosted clients (the chat, the Mini App, the browser) are one client: every hosted session is active together while the hosted device holds the `active` key. A native device is a client of its own, and at most one native session is active. Only active sessions act for the Bond.

- A hosted sign-in is active when the hosted device holds the Bond's `active` key and no hosted session is active yet. Beside an active hosted session it starts inactive and needs a [hosted login approval](#hosted-login-approval). A native sign-in is active when its device holds the key and the Bond has no live active session. Otherwise it starts inactive and **asks the active client at once** (owner decision of 2026-11-29): the active client is told of the attempt, by device, host and coarse place, and answers within `RESPOND_SECONDS` (fifteen minutes). A password, an email or any other sign-in never takes activity away from another client.
- A signed-in inactive session becomes active in one way: it asks, the active client agrees inside its own session, the active client uploads its data, the asking client fetches all of it and proves that, and only then Core switches.
- Agreeing needs no second factor: no password again and no passkey. The two factors of a move between devices are the asking client's authentication (a password or a provider sign-in, none for a client that still holds the Bond's session) and this agreement on the active client.
- There is no objection window, no other confirmation route and no recovery here. Recovery exists only through a BondChain (`REC-REQ`).
- Core owns all of it: the sessions, the request, the epoch, the data in transit and the switch. The aiaiaiai Identity Service authenticates a person and holds none of this. A host passes calls through and a client draws the answer.

## Sessions

`PublicInfoRepository::open_session(owner, token_hash, client_label, client_place, supersede_token_hash, now, expires_at)` returns whether the session is the active client. It opens a session of the hosted device. `open_session_on_device(owner, token_hash, device, …)` names the device, `hosted` or `native:<id>` (`nilxone_api::activation::is_device_id`); no native client calls it yet.

No active session never means no `active` key. When every session of a Bond ends, the key stays on the device that holds it, and so does the authority to sign. A password or a provider sign-in on any other device opens an inactive session and shows `sign_in_required`; it takes activity only through an activation the key holder confirms once it is active again, or through `REC-REQ`. Changing which device holds the key is the signing-authority transition, which nothing here does.

- `client_label` names the device and host to the Bond's other clients, such as `iPhone · Telegram`: at most 80 bytes, no control characters. The host derives it; Core only stores it.
- `client_place` is where the client signed in from, coarse, such as `Kyiv, UA`: the same bounds, empty when unknown. The host reads it from its edge's location headers (city and country); Core stores it and shows it to the owner's other clients, and trusts it for nothing.
- A session that opens inactive makes its request in the same transaction: a login request beside a hosted client, a device activation otherwise. A refusal, such as the hourly limit or a transfer in flight (`activation_frozen`), never refuses the sign-in: the session stays inactive and may ask itself once the freeze ends.
- `supersede_token_hash` is the session the same browser presented when it signed in again. It is closed first, in the same transaction. If it was active on the same device, the new session is active without a new approval, unless a transfer is in flight. A session of another Bond is never closed this way.
- `close_session(token_hash, now)` is sign-out. It ends the session's part in an open request: the asking client leaving cancels it, the active client leaving interrupts it. When the active client signs out, the Bond has no active client until the next sign-in.
- `restore_session` restores inactive sessions too. An inactive session identifies its owner and may read.

**The write boundary.** `publish_experience_carry` writes only for an owner restored from a session that is active, checked in the same transaction that writes. Anything else is `PublicInfoError::SessionInactive`, which a host answers as `session_inactive` (HTTP 403). The result of a sign-in callback has no session and cannot write. Every later Bond write on the product store follows the same rule.

### The freeze

From the active client's approval until its request ends, the owner's activation is frozen, as 0x1 `documents/15-devices-and-recovery.md` (Activation freeze) requires. In this code that means the request is `approved` or `syncing` and its step has not run out:

- `publish_experience_carry(owner, bond_xp, avaia_xp, now)` writes nothing and answers `PublicInfoError::ActivationFrozen` for the active session; an inactive session is still `SessionInactive`. A host answers `activation_frozen` (HTTP 409).
- A session that signs in during the freeze opens inactive and does not ask, so it cannot supersede the transfer. A request by hand is refused with `activation_frozen`.
- Independent writes settle the request in their write transaction using the same epoch, session-liveness and deadline rules as activation steps. An abandoned transfer cannot freeze the owner for good. Every way a request ends (`declined`, `objected`, `cancelled`, `expired`, `interrupted`) lifts the freeze at once; `completed` hands activity to the asking client.
- Independent parking uploads and acknowledgements, migration proof/confirmation/commit and new Bond provisioning cannot mutate frozen state. Request-bound sync and terminal switch operations remain allowed.
- A request that is still `pending` freezes nothing.

**The epoch.** `public_profiles.session_epoch` counts every change of a Bond's active client: a session that opens active with no other active, the switch, and the last active session signing out. A hosted session joining or leaving while another stays active moves no device and does not count. It never leaves the service. A request records the epoch it was made under, and the switch commits only while the Bond's epoch is still that one.

A store created before this change gains the columns when it is opened: each Bond's most recently opened session becomes its active one and the others stay signed in, inactive.

## A request

An inactive session asks with `request_activation`. The request binds the asking session, the session that was active at that moment, both labels and the epoch. A step by any other session, of this Bond or another, finds no request.

| Status | Meaning | Open |
| --- | --- | --- |
| `pending` | Waiting for the active client's answer. | yes |
| `approved` | The active client agreed and is uploading. | yes |
| `syncing` | The data is whole on the service; the asking client fetches it and completes. | yes |
| `completed` | The asking client is the active one. | |
| `declined` | The active client refused before agreeing. | |
| `objected` | The active client took its agreement back before the switch. | |
| `cancelled` | The asking client withdrew, or signed out. | |
| `superseded` | Another inactive client of the Bond asked while it was still `pending`. | |
| `expired` | Nobody answered in time, the asking client did not complete in time, or its session ran out. | |
| `interrupted` | The active client's side broke off: it signed out, its session ran out, the active client changed, or its upload stalled. | |

- A Bond has at most one open request. A request by another inactive session supersedes it while it is still `pending`. Once the active client agreed, the transfer is frozen and no other request is accepted: `activation_frozen`.
- The asking session asking again while its own request is open gets that same request. A reloaded page resumes; it does not ask twice.
- When nobody is active, there is nobody to ask: `no_active_client`. The inactive session shows `sign_in_required`, and the next sign-in on the device that holds the `active` key is active.
- There is no background sweep. Every read and every step first applies what is due on the request: a lapsed deadline, a session that is gone, an epoch that moved on.
- A second approve, decline, cancel or complete answers what the first one did.

## Hosted login approval

A new hosted sign-in (a browser, the Mini App or the Telegram chat) beside an active hosted session is not a device activation. It has its own table, `product_login_requests`, and answers on the activation routes with `request.kind = login` (`device` for everything else). A client draws a sign-in prompt for it, never the transfer card: it has no steps and no percentage.

- One pending request per waiting session. It does not take the Bond's activation slot and neither supersedes nor is superseded by a device activation or another login.
- It binds the asking session, the session epoch and a deadline of `RESPOND_SECONDS`. Each Bond may open `REQUESTS_PER_HOUR` login requests an hour, counted apart from activations.
- Any active hosted session of the Bond may approve or decline it; the asking session may only cancel. Approving activates the asking session alone and moves no device, epoch or other session.
- No request is made during a freeze, and an approval during one is refused. Agreeing to a transfer interrupts every pending login. So does an epoch change or the last hosted session leaving.
- The requester reads `activation_pending`, then `authenticated_active`, `activation_rejected`, `activation_cancelled`, `activation_expired` or `activation_interrupted`. An approver reads `approval_requested`, oldest login first, after any device request it must answer.
- An inactive hosted session that asks by `request_activation` while a hosted client is active gets a login request.
- A login nobody answered is reported to an active Telegram chat as a missed sign-in attempt.

### The Telegram chat

The chat signs in like any hosted client: beside an active one it asks for a login approval, and an active chat approves or declines others from the bot (`docs/bot-notifications.md`). The bot is told of a login request only when a chat of the Bond is active.

**Upgrade.** Opening a store that still has the retired `requester_keeps_state` column cancels every open request with it set to 0, in one transaction and through the same cleanup as any final status: it becomes `cancelled` and its uploaded parts are deleted. The column is dropped in the same transaction. Completed requests, parked data, the active client and requests the chat answers as the approver are left as they are.

**A chat that is already active.** A chat that took activity through the earlier path stays the active client; nothing transfers activity silently. It gives activity back the canonical way: a device asks and the chat approves (`docs/bot-notifications.md`), or the chat's session ends.

Owner decisions of 2026-11-26:

- The parked data stays as long as it is needed: until activity moves to a client that keeps its state on its device, and that client has applied it. There is no expiry.
- Fresh data always overwrites a device's local copy, atomically, once the switch can no longer be undone.

Every other rule here holds, including the hourly limit and that a password sign-in alone never takes activity away.

### When a hosted client is the active client

A device that asks while the hosted device holds the key makes a request with `approver_keeps_state = 0`, recorded because the answering session's device is `hosted`. The chat answers through the bot (`docs/telegram-bot-ais-login.md`, chat activation); any other hosted session answers through the routes. Its state is the hosted store (parked data while that is the copy), so its approval is the switch: one transaction compares the epoch, switches and completes the request. Nothing is uploaded or fetched for the request itself.

### Parked data

The owner has at most one parked copy. Only the active session of a client that keeps its state on its device sees it: its `ActivationState` carries `parked` (`total_bytes`, `digest`). That client:

1. fetches it in parts with `download_parked_part` (`GET /api/v1/session/parked?offset=`), as often as it needs to;
2. applies it over its own copy, atomically: the switch has already happened, so nothing can undo it any more;
3. acknowledges with `acknowledge_parked` (`POST /api/v1/session/parked/ack`, `{"digest": …}`). A matching digest deletes the parked data; a wrong one is `sync_incomplete` and deletes nothing. Again, or with nothing parked, it only answers the state.

Until it acknowledges, the parked data stays, so a client that crashed while applying fetches it again.

### Parking on sign-out

Before it signs out, the active client that keeps its state on its device parks its data with `park_part` (`PUT /api/v1/session/parked?offset=&total_bytes=`), in the parts of a handoff. A first part starts over; the part that makes it whole replaces the owner's parked data; the same part again is a retry. Then it signs out. The next client to become active finds the data parked and applies it. A client that signs out without parking parks nothing; its data stays on its device.


## The sync

The active client's data travels through the service in parts.

1. **Upload.** The active client sends its data in order with `upload_activation_sync_part`. Every part is 256 KiB except the last, which carries what remains (`sync_part_len`). The first part fixes the total size. The part that makes the data whole moves the request to `syncing` and fixes its SHA-256 digest. The same part again is a retry and changes nothing; other bytes in its place are refused.
2. **Download.** The asking client fetches the parts in order with `download_activation_sync_part`: the next one, the last one again, or the first one to start over.
3. **Complete.** The asking client sends the digest of everything it fetched (`sync_digest`). Only a matching digest switches. Anything else is `sync_incomplete` and the request stays as it is.

The switch is one write transaction: compare the Bond's epoch with the request's and advance it, deactivate the previous client, activate the asking one, close the request, delete the parts. If any of it does not hold, nobody is activated.

What an interruption means depends on the side, as decided:

- **The asking side** (a reload, a lost connection): the fetch starts again from the first part. If the upload is whole, the same request serves it again, with no new request and no new approval.
- **The active side** (a decline, taking the agreement back, signing out, its session running out, a stalled upload): the request ends and its parts are deleted. The asking client must ask again, even if the upload had been whole.

### What the data is

Core does not read the bytes. It stores them only while the request is open, deletes the request's copy with every final status, and never returns them to anyone but the asking session. The store opens with `secure_delete` on, so freed pages are overwritten.

The contents are bounded by this contract, as the minimal option the specification allows:

- **In:** the active client's own transport-eligible state, the state a client keeps only on its device and that may follow a Bond between its devices: interface preferences and play records.
- **Out:** signing keys and any other key material; `bond.chain` copies and every other record that moves only under its own cryptographic lifecycle (the presence journal, the committed award and find journal); cookies, session tokens, credentials and provider material.

The second list is not a detail of this feature. 0x1 `documents/17-protocol-constants-and-open-questions.md` requires a protocol-version change for any change to plaintext boundaries, and signing authority moves only as `documents/15-devices-and-recovery.md` defines. The data is not a recovery archive. Widening it needs that decision first.

## A missed sign-in attempt

A request that is still `pending` when `RESPOND_SECONDS` run out, while the asking client is still signed in, is a **missed sign-in attempt**. It becomes `expired` as before, and in the same transaction:

- when the active client keeps its state on its device, Core keeps the attempt (`product_missed_sign_ins`: the request id, the asking client's label and place, when it asked). The active client's `ActivationState` carries the latest one as `missed_attempt` (`id`, `label`, `place`, `attempted_at`) on every read, also after it signs in again, until it is dismissed or the password changes;
- when the active client is the Telegram chat, the bot hears it as a `sign_in_attempt_missed` notification (`docs/bot-notifications.md`) and nothing is kept.

A declined, cancelled, superseded or interrupted request is no missed attempt, nor is one whose asking client signed out first. As everywhere here there is no background sweep: the active client's next read finds the request ran out, and for a chat the bot's pull is that read.

A client shows the same text and the same actions on both occasions, while the request is open and once it was missed: "a sign-in attempt from {label}, {place} was noticed", then "not you?", which opens the identity service's password change (`{issuer}/password?client_id=0x1`). While the request is open it also offers approve and decline; once it was missed, "it was me", which is `dismiss_missed_attempt` (`POST /api/v1/session/activation/missed/{id}/dismiss`). Dismissing is idempotent; any live session of the owner may do it.

## Password change

The identity service owns the password. When a person changes it, AIS delivers a Security Event Token (RFC 8417, `nilxone_api::security_events`) to the events URI each client registered with it: a compact JWT, `typ` `secevent+jwt`, signed EdDSA with the same issuer key as its `id_token`s, so Core verifies it against the issuer's JWKS and no shared secret exists. It names the client's pairwise `sub` and carries exactly one event, `https://aiaiaiai.org/secevent/password-changed`.

The host serves `POST /api/v1/ais/events` (body: the token) and calls `PublicInfoService::receive_security_event`. One transaction records the `jti` and ends every session of that person, the chat's included (each through sign-out, so open requests end as there), and forgets their missed attempts. The next sign-in is the active client. A redelivered `jti` changes nothing. The answer is `202`, `400` for a token that does not verify, and `503` when the issuer's keys or the store did not answer, so AIS retries. An event older than seven days is refused.

## Progress

Every open request, and a completed one, carries `progress`, the same for both clients (`HandoffProgress::project`):

| Step | `done` when |
| --- | --- |
| `confirm` | the active client agreed |
| `sync` | the asking client has been handed every part |
| `switch` | the switch happened |

Each step is `waiting`, `current` or `done`, and exactly one is `current` while the request is open. `percent` is `0..=100`: the upload fills `0..=50`, the delivery `50..=99`, and it is `100` only once the switch happened. A restarted fetch lowers it. `total_bytes` is `null` until the first part arrived; `uploaded_bytes` and `delivered_bytes` are the two counts behind the percentage. `from_label` and `to_label` on the request name the client that hands over and the one that takes over.

A client draws these values. It never derives a step or a percentage from time, animation or its own transfer.

## What a client shows

Every route answers the caller's whole `ActivationState`. `state` is one value per screen (`ClientState::project`):

| `state` | Client | Meaning |
| --- | --- | --- |
| `authenticated_active` | active | Nothing is asked of it. |
| `approval_requested` | active | Another client asks. Show approve and decline. |
| `upload_required` | active | It agreed. Upload the data now. |
| `handoff_syncing` | active | Its data is whole on the service and the other client is fetching it. It may still decline. |
| `active_elsewhere` | inactive | Another client is active. Show the request action. |
| `sign_in_required` | inactive | No client is active. Only signing in again makes one. |
| `activation_pending` | inactive | Its request waits for the active client. Show cancel. |
| `activation_approved` | inactive | The active client agreed and is uploading. |
| `activation_syncing` | inactive | Fetch the data, apply it, complete. |
| `activation_rejected` | inactive | Its last request was declined. |
| `activation_objected` | inactive | The active client agreed, then took it back. |
| `activation_cancelled` | inactive | It withdrew its last request. |
| `activation_superseded` | inactive | A newer request replaced its last one. |
| `activation_expired` | inactive | Its last request ran out of time. |
| `activation_interrupted` | inactive | The active client's side broke off its last request. |

`may_act` is true only for `authenticated_active` and `approval_requested`. The active client stops acting once it agrees, so what it uploads stays the whole truth. No state makes a client active before its sync completed.

## Routes

The host serves these paths (`nilxone_api::activation`) and applies its own session cookie, CSRF protection and rate limits. Each calls one repository method with the session's token digest.

| Method and path | Caller | Repository method |
| --- | --- | --- |
| `GET /api/v1/session/activation` | any session | `activation_state` |
| `POST /api/v1/session/activation/requests` (201) | inactive | `request_activation` |
| `POST …/requests/{id}/cancel` | asking | `cancel_activation` |
| `POST …/requests/{id}/approve` | active | `approve_activation` |
| `POST …/requests/{id}/decline` | active | `decline_activation` |
| `PUT …/requests/{id}/sync?offset=&total_bytes=`, raw bytes | active | `upload_activation_sync_part` |
| `GET …/requests/{id}/sync?offset=`, answers raw bytes | asking | `download_activation_sync_part` |
| `POST …/requests/{id}/complete`, `{"digest": …}` | asking | `complete_activation` |
| `GET /api/v1/session/parked?offset=`, answers raw bytes | active, keeps state | `download_parked_part` |
| `PUT /api/v1/session/parked?offset=&total_bytes=`, raw bytes | active, keeps state | `park_part` |
| `POST /api/v1/session/parked/ack`, `{"digest": …}` | active, keeps state | `acknowledge_parked` |
| `POST /api/v1/session/activation/missed/{id}/dismiss` | any session | `dismiss_missed_attempt` |

A refusal is `ActivationError::Refused`; the host answers its `code()` and `http_status()` in the common error body.

| Code | HTTP | When |
| --- | --- | --- |
| `provider_authentication_required` | 401 | No live session. |
| `already_active` | 409 | The active client asked. |
| `no_active_client` | 409 | Nobody is active to ask. |
| `activation_request_limit` | 429 | The Bond opened 8 requests within the hour. |
| `activation_request_not_found` | 404 | No such request for this session in this role. |
| `activation_step_refused` | 409 | The request is not at a status this step applies to. |
| `sync_payload_too_large` | 413 | The declared size is over 16 MiB. |
| `sync_out_of_order` | 409 | The part is not the next one, is of the wrong size, or the size changed. Read the state and continue from its counts. |
| `invalid_sync_digest` | 422 | The digest is not 64 lowercase hex characters. |
| `sync_incomplete` | 409 | The digest is not that of the uploaded data. Fetch again from the first part. |
| `parked_data_not_found` | 404 | Nothing is parked for the owner. |
| `activation_frozen` | 409 | A request or a Bond write came while a transfer is in flight. |

## Policy numbers

These are Core's drafts and are not confirmed product parameters.

| Constant | Value |
| --- | --- |
| `RESPOND_SECONDS` | 900: the active client's time to answer; an unanswered request is then a missed sign-in attempt (owner decision of 2026-11-29). |
| `UPLOAD_SECONDS` | 120: its time to upload the next part, after agreeing and after every part. |
| `SYNC_SECONDS` | 600: the asking client's time to fetch and complete, once the upload is whole. |
| `SYNC_MAX_BYTES` | 16 MiB. |
| `SYNC_PART_BYTES` | 256 KiB. |
| `REQUESTS_PER_HOUR` | 8 per Bond. |
| `CLIENT_LABEL_MAX_BYTES` | 80. |

## Bindings

Clients read answers through Core, in the Wasm and UniFFI bindings alike:

- `read_activation_state(ok, body)`: `{"kind":"state",…}` with the state above, `{"kind":"refused","reason":…}`, `{"kind":"authentication_required"}` or `{"kind":"unavailable"}`. A body whose `may_act` or `progress` disagrees with its own state is `unavailable`, never drawn.
- `activation_sync_part(total_bytes, offset)`: the part that starts at `offset`, `{"kind":"part","offset":…,"end":…,"last":…}` or `{"kind":"none"}`.
- `activation_sync_digest(bytes)`: the digest for `complete`.

## The earlier session model

`native_sessions.active` and `session_activation_requests` in the legacy identity store, with their objection-window status, are unchanged: the running host still serves them. The decided model has one session model with two states, and it is this one. The legacy activation converges by retirement, once legacy Bonds reach product sessions through the verified migration ([`ais-legacy-bond-migration.md`](ais-legacy-bond-migration.md), [#115](https://github.com/nilx-one/core/issues/115)); no rule here is back-ported to it. The new tables carry `product_` in their names because a host may open both stores in one file.

## Limits

- No host serves these routes yet and no client draws them.
- Every row of the table in [Alignment with the hosted device model](#alignment-with-the-hosted-device-model) is a gap between this code and the decided model.
- Core does not notify the active client. A Telegram message, if a host sends one, is a pointer to open the client and carries no decision.
- The data rests in the product store, unencrypted by Core, for as long as its request is open, at most the deadlines above. WAL frames written before a checkpoint may hold it a little longer.
- The write boundary checks that the session is active. That the active client stops acting during its own handoff is `may_act`, which the client follows; the product store enforces the freeze at the independent write boundaries described above. The future signing port must enforce it as well.

## Verification

`cargo test -p nilxone-api activation` pins the wire fixtures, the projection of states, steps and percentage, the part arithmetic and the refusal codes. `cargo test -p nilxone-identity public_info::activation` runs the state machine against SQLite: a whole handoff, a reload, both kinds of decline, cancel, supersede, every deadline, either session ending, strangers and guessed ids, part order and retries, the request limit, a stale epoch, the write boundary, signing in again, and a store from before this change.
