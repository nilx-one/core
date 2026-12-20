-- © 2026 aiaiaiai · aiaiaiai.org
-- SPDX-License-Identifier: MPL-2.0

-- Every embodiment stands at its own height, drawn once at random within the
-- range its model allows and kept for good (0x1 Core and Client Architecture,
-- "Character Height"). The ranges and the height each model is published at
-- are catalogue data, held here so that a new model is a row, not a code
-- change. Clients receive only a scale; no height value leaves Core.
--
-- The triggers below reference identities.avatar_model: a later migration
-- that rebuilds that column or the table drops them first and recreates them.
-- Run once, inside one transaction, guarded by the column's absence.
CREATE TABLE avatar_model_heights (
    model TEXT PRIMARY KEY NOT NULL,
    identity_kind TEXT NOT NULL CHECK (identity_kind IN ('human', 'avaia')),
    low_mm INTEGER NOT NULL,
    high_mm INTEGER NOT NULL,
    -- The standing height the model's asset is published at.
    reference_mm INTEGER NOT NULL,
    CHECK (0 < low_mm AND low_mm <= high_mm AND 0 < reference_mm)
) STRICT;

INSERT INTO avatar_model_heights (model, identity_kind, low_mm, high_mm, reference_mm) VALUES
    ('eva-study', 'human', 1550, 1750, 1700),
    ('adam-study', 'human', 1700, 1850, 1830),
    ('kai-study', 'human', 1550, 1850, 1760),
    ('avaia', 'avaia', 1200, 1400, 1659),
    ('avaia-cleaner', 'avaia', 1200, 1400, 1659);

ALTER TABLE identities ADD COLUMN embodiment_height_mm INTEGER
    CHECK (embodiment_height_mm IS NULL OR embodiment_height_mm BETWEEN 1200 AND 1850);

-- An Avaia without a chosen chassis still has a body: the bare `avaia`. A
-- human Bond without a model has no range yet, so no height either.
CREATE VIEW embodiment_height_ranges AS
    SELECT i.pub_dress, h.low_mm, h.high_mm, h.reference_mm
    FROM identities i
    JOIN avatar_model_heights h
      ON h.identity_kind = i.identity_kind
     AND h.model = CASE i.identity_kind
                       WHEN 'avaia' THEN COALESCE(i.avatar_model, 'avaia')
                       ELSE i.avatar_model
                   END;

-- Existing embodiments: one draw each, now.
UPDATE identities
    SET embodiment_height_mm = (
        SELECT r.low_mm + abs(random() % (r.high_mm - r.low_mm + 1))
        FROM embodiment_height_ranges r WHERE r.pub_dress = identities.pub_dress)
    WHERE embodiment_height_mm IS NULL
      AND pub_dress IN (SELECT pub_dress FROM embodiment_height_ranges);

CREATE TRIGGER identities_height_on_insert
AFTER INSERT ON identities
WHEN NEW.embodiment_height_mm IS NULL
BEGIN
    UPDATE identities
        SET embodiment_height_mm = (
            SELECT r.low_mm + abs(random() % (r.high_mm - r.low_mm + 1))
            FROM embodiment_height_ranges r WHERE r.pub_dress = NEW.pub_dress)
        WHERE pub_dress = NEW.pub_dress
          AND pub_dress IN (SELECT pub_dress FROM embodiment_height_ranges);
END;

-- A model change never re-rolls: the first model draws, a later one keeps the
-- height when it fits and otherwise moves it to the nearest end of the range.
CREATE TRIGGER identities_height_on_model
AFTER UPDATE OF avatar_model ON identities
BEGIN
    UPDATE identities
        SET embodiment_height_mm = (
            SELECT CASE
                       WHEN NEW.embodiment_height_mm IS NULL
                           THEN r.low_mm + abs(random() % (r.high_mm - r.low_mm + 1))
                       ELSE min(max(NEW.embodiment_height_mm, r.low_mm), r.high_mm)
                   END
            FROM embodiment_height_ranges r WHERE r.pub_dress = NEW.pub_dress)
        WHERE pub_dress = NEW.pub_dress
          AND pub_dress IN (SELECT pub_dress FROM embodiment_height_ranges);
END;
