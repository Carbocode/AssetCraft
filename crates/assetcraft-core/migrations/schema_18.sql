CREATE TABLE managed_bundle_cleanup (
    asset_id BLOB PRIMARY KEY NOT NULL REFERENCES asset(id) ON DELETE CASCADE,
    legacy_path BLOB NOT NULL
) STRICT;

PRAGMA user_version = 18;
