-- © 2026 aiaiaiai · aiaiaiai.org
-- SPDX-License-Identifier: MPL-2.0

-- The human catalogue is rebuilt as three studies made from one construction:
-- Eva, Adam and Kai. Every earlier choice is carried to the study that
-- replaces it, so nobody is left without a body: Sky becomes Adam, both
-- Dashas become Eva, and Kai stays Kai. Avaia choices are untouched.
-- Run inside the repository's transaction, after 0047, the same way 0047 is.
ALTER TABLE identities ADD COLUMN avatar_model_next TEXT
    CHECK (avatar_model_next IS NULL
        OR (identity_kind = 'human' AND avatar_model_next IN
            ('eva-study', 'adam-study', 'kai-study'))
        OR (identity_kind = 'avaia' AND avatar_model_next IN
            ('avaia', 'avaia-cleaner')));
UPDATE identities
    SET avatar_model_next = CASE avatar_model
        WHEN 'sky-study' THEN 'adam-study'
        WHEN 'dasha-study' THEN 'eva-study'
        WHEN 'dasha-v2-study' THEN 'eva-study'
        ELSE avatar_model
    END;
ALTER TABLE identities DROP COLUMN avatar_model;
ALTER TABLE identities RENAME COLUMN avatar_model_next TO avatar_model;
