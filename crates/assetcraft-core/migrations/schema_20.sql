CREATE TABLE IF NOT EXISTS tag_alias (
    alias TEXT NOT NULL PRIMARY KEY CHECK (length(trim(alias)) > 0),
    tag TEXT NOT NULL REFERENCES library_tag(name) ON DELETE CASCADE
) STRICT;

CREATE INDEX IF NOT EXISTS tag_alias_by_tag ON tag_alias(tag);

CREATE TABLE IF NOT EXISTS asset_meta (
    asset_id BLOB NOT NULL PRIMARY KEY REFERENCES asset(id) ON DELETE CASCADE,
    width INTEGER CHECK (width IS NULL OR width > 0),
    height INTEGER CHECK (height IS NULL OR height > 0),
    has_alpha INTEGER NOT NULL DEFAULT 0 CHECK (has_alpha IN (0, 1)),
    is_animated INTEGER NOT NULL DEFAULT 0 CHECK (is_animated IN (0, 1)),
    is_hdr INTEGER NOT NULL DEFAULT 0 CHECK (is_hdr IN (0, 1)),
    color_space TEXT NOT NULL DEFAULT '',
    captured_at TEXT NOT NULL DEFAULT '',
    camera_make TEXT NOT NULL DEFAULT '',
    camera_model TEXT NOT NULL DEFAULT '',
    lens_model TEXT NOT NULL DEFAULT '',
    artist TEXT NOT NULL DEFAULT '',
    copyright TEXT NOT NULL DEFAULT '',
    exif_title TEXT NOT NULL DEFAULT '',
    exif_caption TEXT NOT NULL DEFAULT '',
    exif_keywords TEXT NOT NULL DEFAULT '',
    font_family TEXT NOT NULL DEFAULT '',
    font_subfamily TEXT NOT NULL DEFAULT '',
    avg_luma REAL,
    avg_cct REAL,
    phash INTEGER,
    indexed_at_unix_ms INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX IF NOT EXISTS asset_meta_phash ON asset_meta(phash) WHERE phash IS NOT NULL;
CREATE INDEX IF NOT EXISTS asset_meta_dims ON asset_meta(width, height);

CREATE TABLE IF NOT EXISTS asset_color (
    asset_id BLOB NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
    rank INTEGER NOT NULL CHECK (rank >= 0),
    oklab_l REAL NOT NULL,
    oklab_a REAL NOT NULL,
    oklab_b REAL NOT NULL,
    rgb_hex TEXT NOT NULL CHECK (length(rgb_hex) = 7),
    weight REAL NOT NULL CHECK (weight > 0.0 AND weight <= 1.0),
    PRIMARY KEY (asset_id, rank)
) STRICT;

CREATE INDEX IF NOT EXISTS asset_color_oklab ON asset_color(oklab_l, oklab_a, oklab_b);

CREATE TABLE IF NOT EXISTS asset_text (
    asset_id BLOB NOT NULL PRIMARY KEY REFERENCES asset(id) ON DELETE CASCADE,
    native_text TEXT NOT NULL DEFAULT '',
    ocr_text TEXT NOT NULL DEFAULT ''
) STRICT;

CREATE VIRTUAL TABLE IF NOT EXISTS asset_fts USING fts5(
    asset_id UNINDEXED,
    display_name,
    tags,
    notes,
    source_url,
    comments,
    metadata_text,
    native_text,
    ocr_text,
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TABLE IF NOT EXISTS smart_folder (
    id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    name TEXT NOT NULL UNIQUE CHECK (length(trim(name)) > 0),
    icon TEXT NOT NULL DEFAULT 'sparkles',
    color TEXT,
    rules_json TEXT NOT NULL CHECK (length(trim(rules_json)) > 0)
) STRICT;

PRAGMA user_version = 20;
