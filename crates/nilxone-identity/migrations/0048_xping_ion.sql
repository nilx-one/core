-- © 2026 aiaiaiai · aiaiaiai.org
-- SPDX-License-Identifier: MPL-2.0

-- One permanent skin per private subject. Changing the public address or
-- toggling the skin never overwrites the original engine or replays a sale.
CREATE TABLE IF NOT EXISTS xping_ion (
    subject BLOB PRIMARY KEY REFERENCES identity_subjects(subject) ON DELETE RESTRICT,
    market_order TEXT NOT NULL UNIQUE CHECK (length(market_order) BETWEEN 1 AND 128),
    equipped INTEGER NOT NULL DEFAULT 1 CHECK (equipped IN (0, 1))
) STRICT, WITHOUT ROWID;
