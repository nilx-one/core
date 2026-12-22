-- © 2026 aiaiaiai · aiaiaiai.org
-- SPDX-License-Identifier: MPL-2.0

-- Moving the active client (docs/client-activation.md). Applied after the
-- product schema and after `product_sessions.active` exists on an older
-- database. The names carry `product_` because a host may open this store in
-- the same file as the legacy identity store, which has its own
-- `session_activation_requests`.

-- Hosted sessions are one client and are active together; a native device
-- has one session at a time that is active. So at most one active session
-- per owner that is not hosted. Every statement that makes a session active
-- clears the owner's other active rows first, expired ones included.
DROP INDEX IF EXISTS product_sessions_one_active;
CREATE UNIQUE INDEX IF NOT EXISTS product_sessions_one_active_native
ON product_sessions (issuer, subject)
WHERE active = 1 AND device <> 'hosted';

-- A request by an inactive session to become the active one. `epoch` is the
-- owner's `session_epoch` when it was made and `approver_token_hash` the
-- session that was active then: a request is void once either no longer
-- holds. `deadline` is when its current open step runs out. There is no
-- background sweep; every read and step applies what is due first.
--
-- The labels name both clients as they were when it was made. `sync_total`
-- is the size the active client declared with its first part,
-- `sync_uploaded` how much of it has arrived, `sync_delivered` how much the
-- asking client has been handed in its current pass, and `sync_digest` the
-- SHA-256 of the whole, set when the upload is whole.
--
-- `approver_keeps_state` is 0 when the client that was active keeps no
-- device state: its data is already parked, so its approval is the switch.
CREATE TABLE IF NOT EXISTS product_activation_requests (
    id TEXT PRIMARY KEY NOT NULL COLLATE BINARY CHECK (length(id) = 32),
    issuer TEXT NOT NULL COLLATE BINARY,
    subject TEXT NOT NULL COLLATE BINARY,
    requester_token_hash TEXT NOT NULL COLLATE BINARY,
    approver_token_hash TEXT NOT NULL COLLATE BINARY,
    requester_label TEXT NOT NULL,
    approver_label TEXT NOT NULL,
    epoch INTEGER NOT NULL CHECK (epoch >= 0),
    status TEXT NOT NULL CHECK (status IN (
        'pending', 'approved', 'syncing',
        'completed', 'declined', 'objected', 'cancelled', 'superseded', 'expired', 'interrupted'
    )),
    created_at INTEGER NOT NULL CHECK (created_at >= 0),
    deadline INTEGER NOT NULL,
    resolved_at INTEGER,
    sync_total INTEGER CHECK (sync_total >= 0),
    sync_uploaded INTEGER NOT NULL DEFAULT 0 CHECK (sync_uploaded >= 0),
    sync_delivered INTEGER NOT NULL DEFAULT 0 CHECK (sync_delivered >= 0),
    sync_digest TEXT COLLATE BINARY CHECK (length(sync_digest) = 64),
    approver_keeps_state INTEGER NOT NULL DEFAULT 1 CHECK (approver_keeps_state IN (0, 1)),
    requester_place TEXT NOT NULL DEFAULT '',
    FOREIGN KEY (issuer, subject) REFERENCES public_profiles (issuer, subject) ON DELETE CASCADE
) STRICT;

-- One open request per owner.
CREATE UNIQUE INDEX IF NOT EXISTS product_activation_requests_one_open
ON product_activation_requests (issuer, subject)
WHERE status IN ('pending', 'approved', 'syncing');

CREATE INDEX IF NOT EXISTS product_activation_requests_by_owner
ON product_activation_requests (issuer, subject, created_at);

CREATE INDEX IF NOT EXISTS product_activation_requests_by_requester
ON product_activation_requests (requester_token_hash, created_at);

-- The active client's data on its way to the asking client, in the parts it
-- arrived in. The bytes are opaque here. Rows exist only while their request
-- is open and are deleted with every final status.
CREATE TABLE IF NOT EXISTS product_activation_sync (
    request_id TEXT NOT NULL COLLATE BINARY,
    part_offset INTEGER NOT NULL CHECK (part_offset >= 0),
    data BLOB NOT NULL,
    PRIMARY KEY (request_id, part_offset),
    FOREIGN KEY (request_id) REFERENCES product_activation_requests (id) ON DELETE CASCADE
) STRICT;

-- The last active client's data, parked by the back-end while the active
-- client keeps no device state (the Telegram chat). One per owner; a newer
-- park replaces it. It stays until a client that keeps its state on its
-- device takes activity and confirms it applied the data; then it is
-- deleted. The bytes are opaque here, as in a handoff.
CREATE TABLE IF NOT EXISTS product_parked_payloads (
    issuer TEXT NOT NULL COLLATE BINARY,
    subject TEXT NOT NULL COLLATE BINARY,
    total INTEGER NOT NULL CHECK (total >= 0),
    digest TEXT NOT NULL COLLATE BINARY CHECK (length(digest) = 64),
    parked_at INTEGER NOT NULL CHECK (parked_at >= 0),
    PRIMARY KEY (issuer, subject),
    FOREIGN KEY (issuer, subject) REFERENCES public_profiles (issuer, subject) ON DELETE CASCADE
) STRICT;

CREATE TABLE IF NOT EXISTS product_parked_payload_parts (
    issuer TEXT NOT NULL COLLATE BINARY,
    subject TEXT NOT NULL COLLATE BINARY,
    part_offset INTEGER NOT NULL CHECK (part_offset >= 0),
    data BLOB NOT NULL,
    PRIMARY KEY (issuer, subject, part_offset),
    FOREIGN KEY (issuer, subject) REFERENCES product_parked_payloads (issuer, subject)
        ON DELETE CASCADE
) STRICT;

-- The active client's data on its way to being parked before it signs out,
-- in the parts it arrived in. The part that makes it whole replaces the
-- owner's parked data and these rows are deleted. Ending the session drops
-- them.
CREATE TABLE IF NOT EXISTS product_parking (
    token_hash TEXT PRIMARY KEY NOT NULL COLLATE BINARY
        REFERENCES product_sessions (token_hash) ON DELETE CASCADE,
    total INTEGER NOT NULL CHECK (total >= 0),
    uploaded INTEGER NOT NULL DEFAULT 0 CHECK (uploaded >= 0)
) STRICT;

CREATE TABLE IF NOT EXISTS product_parking_parts (
    token_hash TEXT NOT NULL COLLATE BINARY
        REFERENCES product_parking (token_hash) ON DELETE CASCADE,
    part_offset INTEGER NOT NULL CHECK (part_offset >= 0),
    data BLOB NOT NULL,
    PRIMARY KEY (token_hash, part_offset)
) STRICT;

-- A sign-in attempt from another client that the active client did not
-- answer within RESPOND_SECONDS: its request expired while still pending.
-- The owner's active client that keeps its state on its device is shown the
-- latest one until the owner dismisses it ("it was me") or changes the
-- password. A chat that was active hears it from the bot instead, so no row
-- is kept for it.
CREATE TABLE IF NOT EXISTS product_missed_sign_ins (
    request_id TEXT PRIMARY KEY NOT NULL COLLATE BINARY CHECK (length(request_id) = 32),
    issuer TEXT NOT NULL COLLATE BINARY,
    subject TEXT NOT NULL COLLATE BINARY,
    label TEXT NOT NULL,
    place TEXT NOT NULL DEFAULT '',
    attempted_at INTEGER NOT NULL CHECK (attempted_at >= 0),
    FOREIGN KEY (issuer, subject) REFERENCES public_profiles (issuer, subject) ON DELETE CASCADE
) STRICT;

CREATE INDEX IF NOT EXISTS product_missed_sign_ins_by_owner
ON product_missed_sign_ins (issuer, subject, attempted_at);

-- Security events from the identity service (docs/client-activation.md,
-- "Password change"), by `jti`, so a redelivered event acts once. Kept for
-- as long as an event is accepted.
CREATE TABLE IF NOT EXISTS ais_security_events (
    jti TEXT PRIMARY KEY NOT NULL COLLATE BINARY CHECK (length(jti) BETWEEN 1 AND 128),
    received_at INTEGER NOT NULL CHECK (received_at >= 0)
) STRICT;

-- The outcome of each explicit action a hosted client submitted, by the
-- client-generated `action_id` (docs/client-activation.md, "Hosted actions").
-- A repeat of an `action_id` returns this row and signs nothing again. The
-- payload digest refuses an `action_id` reused for another payload.
CREATE TABLE IF NOT EXISTS product_hosted_actions (
    issuer TEXT NOT NULL COLLATE BINARY,
    subject TEXT NOT NULL COLLATE BINARY,
    action_id TEXT NOT NULL COLLATE BINARY CHECK (length(action_id) = 32),
    payload_digest TEXT NOT NULL COLLATE BINARY CHECK (length(payload_digest) = 64),
    signature BLOB NOT NULL,
    created_at INTEGER NOT NULL CHECK (created_at >= 0),
    PRIMARY KEY (issuer, subject, action_id),
    FOREIGN KEY (issuer, subject) REFERENCES public_profiles (issuer, subject) ON DELETE CASCADE
) STRICT;

-- The signing-authority transitions of an owner's completed activations
-- (0x1 DEVICE-TRANSITION). Written in the transaction that switches the
-- active client; the signatures are empty while no signing authority is
-- connected. Append-only.
CREATE TABLE IF NOT EXISTS product_device_transitions (
    issuer TEXT NOT NULL COLLATE BINARY,
    subject TEXT NOT NULL COLLATE BINARY,
    seq INTEGER NOT NULL CHECK (seq >= 1),
    transition_id TEXT NOT NULL COLLATE BINARY CHECK (length(transition_id) = 32),
    prev_device TEXT NOT NULL COLLATE BINARY,
    next_device TEXT NOT NULL COLLATE BINARY,
    activation_digest TEXT NOT NULL COLLATE BINARY CHECK (length(activation_digest) = 64),
    t INTEGER NOT NULL CHECK (t >= 0),
    sig_prev BLOB,
    sig_next BLOB,
    PRIMARY KEY (issuer, subject, seq),
    UNIQUE (issuer, subject, transition_id),
    FOREIGN KEY (issuer, subject) REFERENCES public_profiles (issuer, subject) ON DELETE CASCADE
) STRICT;

-- Hosted login approvals: a new hosted sign-in waiting for an active hosted
-- session to admit it. Separate from the activation requests above: it takes
-- no activation slot, moves no device and carries no data. One pending per
-- requesting session.
CREATE TABLE IF NOT EXISTS product_login_requests (
    id TEXT PRIMARY KEY NOT NULL COLLATE BINARY CHECK (length(id) = 32),
    issuer TEXT NOT NULL COLLATE BINARY,
    subject TEXT NOT NULL COLLATE BINARY,
    requester_token_hash TEXT NOT NULL COLLATE BINARY,
    requester_label TEXT NOT NULL,
    requester_place TEXT NOT NULL DEFAULT '',
    epoch INTEGER NOT NULL CHECK (epoch >= 0),
    status TEXT NOT NULL CHECK (status IN (
        'pending', 'admitted', 'declined', 'cancelled', 'expired', 'interrupted'
    )),
    created_at INTEGER NOT NULL CHECK (created_at >= 0),
    deadline INTEGER NOT NULL,
    FOREIGN KEY (issuer, subject) REFERENCES public_profiles (issuer, subject) ON DELETE CASCADE
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS product_login_requests_one_pending
ON product_login_requests (requester_token_hash)
WHERE status = 'pending';

CREATE INDEX IF NOT EXISTS product_login_requests_by_owner
ON product_login_requests (issuer, subject, created_at);
