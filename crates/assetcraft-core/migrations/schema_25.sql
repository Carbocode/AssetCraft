PRAGMA user_version = 25;

-- Persist forced OCR refresh intent separately from engine provenance so
-- `asset_ocr_engine` keeps reporting the last engine that actually ran OCR.
CREATE TABLE IF NOT EXISTS asset_ocr_refresh (
    asset_id BLOB PRIMARY KEY REFERENCES asset(id) ON DELETE CASCADE,
    file_size INTEGER NOT NULL,
    file_mtime_ms INTEGER NOT NULL
);

-- Preserve forced-refresh markers written by schema-24 builds into the OCR stage engine.
INSERT INTO asset_ocr_refresh (asset_id, file_size, file_mtime_ms)
SELECT asset_id, file_size, file_mtime_ms
FROM asset_stage_state
WHERE stage = 'ocr' AND engine = 'forced-refresh'
ON CONFLICT(asset_id) DO NOTHING;
