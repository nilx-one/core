-- © 2026 aiaiaiai · aiaiaiai.org
-- SPDX-License-Identifier: MPL-2.0

-- Address ownership as observed by 0x1. A public address may be reused.
CREATE TABLE IF NOT EXISTS bond_address_periods (
    id INTEGER PRIMARY KEY,
    subject BLOB NOT NULL REFERENCES identity_subjects(subject) ON DELETE CASCADE,
    pub_dress TEXT NOT NULL COLLATE BINARY,
    from_ms INTEGER NOT NULL,
    until_ms INTEGER
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS bond_address_open_period
    ON bond_address_periods(subject) WHERE until_ms IS NULL;
CREATE INDEX IF NOT EXISTS bond_address_period_lookup
    ON bond_address_periods(pub_dress, from_ms, until_ms);

-- A preexisting address has no recorded history before this migration.
INSERT OR IGNORE INTO bond_address_periods (subject, pub_dress, from_ms)
SELECT s.subject, s.pub_dress, CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER)
FROM identity_subjects s JOIN identities i USING (pub_dress)
WHERE i.identity_kind = 'human';

CREATE TRIGGER IF NOT EXISTS bond_address_after_insert
AFTER INSERT ON identity_subjects
WHEN EXISTS (SELECT 1 FROM identities WHERE pub_dress = NEW.pub_dress AND identity_kind = 'human')
BEGIN
    INSERT INTO bond_address_periods (subject, pub_dress, from_ms)
    VALUES (NEW.subject, NEW.pub_dress, CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER));
END;

CREATE TRIGGER IF NOT EXISTS bond_address_after_rename
AFTER UPDATE OF pub_dress ON identity_subjects
WHEN NEW.pub_dress <> OLD.pub_dress
    AND EXISTS (SELECT 1 FROM bond_address_periods WHERE subject = OLD.subject AND until_ms IS NULL)
BEGIN
    UPDATE bond_address_periods SET until_ms = CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER)
    WHERE subject = OLD.subject AND until_ms IS NULL;
    INSERT INTO bond_address_periods (subject, pub_dress, from_ms)
    VALUES (NEW.subject, NEW.pub_dress, CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER));
END;

-- The foreign key updates the row key; the serialized clock follows too.
CREATE TRIGGER IF NOT EXISTS bond_clock_after_rename
AFTER UPDATE OF pub_dress ON identities
WHEN NEW.pub_dress <> OLD.pub_dress AND NEW.identity_kind = 'human'
BEGIN
    UPDATE bond_subscription_clocks
    SET clock_json = json_set(clock_json, '$.bond_pub_dress', NEW.pub_dress)
    WHERE owner_pub_dress = NEW.pub_dress
        AND json_extract(clock_json, '$.bond_pub_dress') = OLD.pub_dress;
END;

-- The wallet owner follows a rename. The recipient frozen on the order does not.
CREATE TABLE IF NOT EXISTS ais_special_order_recipients (
    order_id TEXT PRIMARY KEY NOT NULL COLLATE BINARY
        REFERENCES bond_seed_subscription_debits(order_id) ON DELETE CASCADE,
    pub_dress TEXT NOT NULL COLLATE BINARY
) STRICT;
