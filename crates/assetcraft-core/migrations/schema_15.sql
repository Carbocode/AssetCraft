CREATE TABLE managed_content (
    digest BLOB PRIMARY KEY NOT NULL CHECK (length(digest) = 32),
    bytes INTEGER NOT NULL CHECK (bytes >= 0)
) STRICT;

CREATE TABLE managed_asset_file (
    asset_id BLOB NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
    relative_path TEXT NOT NULL,
    digest BLOB REFERENCES managed_content(digest),
    PRIMARY KEY (asset_id, relative_path),
    CHECK (relative_path <> '' OR digest IS NOT NULL)
) STRICT;

CREATE INDEX managed_asset_file_digest ON managed_asset_file(digest);
PRAGMA user_version = 15;
