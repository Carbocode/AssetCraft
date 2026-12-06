PRAGMA user_version = 25;

-- Persist forced OCR refresh intent separately from engine provenance so
-- `asset_ocr_engine` keeps reporting the last engine that actually ran OCR.
CREATE TABLE IF NOT EXISTS asset_ocr_refresh (
    asset_id BLOB PRIMARY KEY REFERENCES asset(id) ON DELETE CASCADE,
    file_size INTEGER NOT NULL,
    file_mtime_ms INTEGER NOT NULL
);
