PRAGMA user_version = 27;

CREATE TABLE IF NOT EXISTS asset_provenance (
    asset_id BLOB NOT NULL PRIMARY KEY REFERENCES asset(id) ON DELETE CASCADE,
    has_c2pa INTEGER NOT NULL DEFAULT 0 CHECK (has_c2pa IN (0, 1)),
    c2pa_status TEXT NOT NULL DEFAULT 'none' CHECK (c2pa_status IN ('none', 'present', 'ai_generated', 'invalid')),
    c2pa_generator TEXT NOT NULL DEFAULT '',
    c2pa_signer TEXT NOT NULL DEFAULT '',
    c2pa_title TEXT NOT NULL DEFAULT '',
    c2pa_assertions_json TEXT NOT NULL DEFAULT '',
    is_ai_generated INTEGER NOT NULL DEFAULT 0 CHECK (is_ai_generated IN (0, 1)),
    ai_generator TEXT NOT NULL DEFAULT '',
    ai_model TEXT NOT NULL DEFAULT '',
    ai_prompt TEXT NOT NULL DEFAULT '',
    ai_negative_prompt TEXT NOT NULL DEFAULT '',
    ai_seed TEXT NOT NULL DEFAULT '',
    ai_steps INTEGER CHECK (ai_steps IS NULL OR ai_steps >= 0),
    ai_cfg_scale REAL,
    ai_sampler TEXT NOT NULL DEFAULT '',
    extracted_at_unix_ms INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX IF NOT EXISTS asset_provenance_c2pa ON asset_provenance(has_c2pa) WHERE has_c2pa = 1;
CREATE INDEX IF NOT EXISTS asset_provenance_ai ON asset_provenance(is_ai_generated) WHERE is_ai_generated = 1;

CREATE TABLE IF NOT EXISTS asset_license (
    asset_id BLOB NOT NULL PRIMARY KEY REFERENCES asset(id) ON DELETE CASCADE,
    license_id TEXT NOT NULL DEFAULT '',
    license_url TEXT NOT NULL DEFAULT '',
    author_credit TEXT NOT NULL DEFAULT '',
    rights_notes TEXT NOT NULL DEFAULT '',
    commercial_use INTEGER CHECK (commercial_use IS NULL OR commercial_use IN (0, 1)),
    updated_at_unix_ms INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX IF NOT EXISTS asset_license_id ON asset_license(license_id) WHERE length(license_id) > 0;
