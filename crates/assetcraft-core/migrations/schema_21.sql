CREATE TABLE IF NOT EXISTS asset_stage_state (
    asset_id BLOB NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
    stage TEXT NOT NULL CHECK (length(trim(stage)) > 0),
    file_size INTEGER NOT NULL DEFAULT 0,
    file_mtime_ms INTEGER NOT NULL DEFAULT 0,
    engine TEXT NOT NULL DEFAULT '',
    updated_at_unix_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (asset_id, stage)
) STRICT;

CREATE INDEX IF NOT EXISTS asset_stage_state_by_stage
    ON asset_stage_state(stage, updated_at_unix_ms);

PRAGMA user_version = 21;
