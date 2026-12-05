CREATE TABLE IF NOT EXISTS asset_embedding (
    asset_id BLOB NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
    modality TEXT NOT NULL CHECK (modality IN ('visual', 'text', 'audio')),
    segment_index INTEGER NOT NULL DEFAULT 0 CHECK (segment_index >= 0),
    segment_ref TEXT NOT NULL DEFAULT '',
    model_id TEXT NOT NULL CHECK (length(trim(model_id)) > 0),
    dim INTEGER NOT NULL CHECK (dim > 0),
    vector BLOB NOT NULL CHECK (length(vector) = dim),
    scale REAL NOT NULL CHECK (scale > 0.0),
    content_sha256 BLOB,
    updated_at_unix_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (asset_id, modality, segment_index, model_id)
) STRICT;

CREATE INDEX IF NOT EXISTS asset_embedding_by_model_modality
    ON asset_embedding(model_id, modality, asset_id);

CREATE INDEX IF NOT EXISTS asset_embedding_by_sha256
    ON asset_embedding(model_id, modality, content_sha256);

PRAGMA user_version = 22;
