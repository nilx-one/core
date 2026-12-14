-- © 2026 aiaiaiai · aiaiaiai.org
-- SPDX-License-Identifier: MPL-2.0

-- An owned Avaia is drawn from its own chassis, never from a human study, and
-- the body it wears is identity state like its owner's. The one column keeps
-- one body per identity; the guard ties each catalogue to its identity kind.
-- Run inside the repository's transaction, after 0008, the same way 0008 is.
-- Only human choices are carried over: an Avaia never had a stored body.
ALTER TABLE identities ADD COLUMN avatar_model_next TEXT
    CHECK (avatar_model_next IS NULL
        OR (identity_kind = 'human' AND avatar_model_next IN
            ('sky-study', 'dasha-study', 'kai-study', 'dasha-v2-study'))
        OR (identity_kind = 'avaia' AND avatar_model_next IN
            ('avaia', 'avaia-cleaner')));
UPDATE identities
    SET avatar_model_next = CASE WHEN identity_kind = 'human' THEN avatar_model END;
ALTER TABLE identities DROP COLUMN avatar_model;
ALTER TABLE identities RENAME COLUMN avatar_model_next TO avatar_model;
