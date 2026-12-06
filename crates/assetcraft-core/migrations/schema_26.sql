PRAGMA user_version = 26;

-- Monotonic per-stage revision used to detect concurrent commits without relying on
-- wall-clock timestamps (which can collide or move backwards). Kept in a separate table so
-- the migration is idempotent for catalogs whose schema already contains the current shape.
CREATE TABLE IF NOT EXISTS asset_stage_revision (
    asset_id BLOB NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
    stage TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (asset_id, stage)
);
