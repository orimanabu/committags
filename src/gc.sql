DELETE FROM rust_routes WHERE snapshot NOT IN retained;
DELETE FROM invalidated WHERE snapshot NOT IN retained;
DELETE FROM deltas WHERE snapshot NOT IN retained;
DELETE FROM full_sizes WHERE snapshot NOT IN retained;
DELETE FROM visits WHERE snapshot NOT IN retained;
DELETE FROM files WHERE snapshot NOT IN retained;
DELETE FROM snapshots WHERE id NOT IN retained;
CREATE TEMP TABLE live_blobs(id INTEGER PRIMARY KEY);
INSERT OR IGNORE INTO live_blobs SELECT blob FROM files;
DELETE FROM tags WHERE blob NOT IN live_blobs;
DELETE FROM ranged_tags WHERE blob NOT IN live_blobs;
DELETE FROM tag_ranges WHERE NOT EXISTS (SELECT 1 FROM ranged_tags WHERE bucket=tag_ranges.id);
DELETE FROM rust_links WHERE blob NOT IN live_blobs;
DELETE FROM go_names WHERE blob NOT IN live_blobs;
DELETE FROM deferred WHERE blob NOT IN live_blobs;
DELETE FROM ts_scopes WHERE blob NOT IN live_blobs;
DELETE FROM ts_edges WHERE blob NOT IN live_blobs;
DELETE FROM ts_manifests WHERE blob NOT IN live_blobs;
DELETE FROM blobs WHERE id NOT IN live_blobs;
DELETE FROM configs WHERE id NOT IN (SELECT config FROM snapshots);
DELETE FROM java_parents WHERE blob NOT IN live_blobs;
DELETE FROM java_bindings WHERE blob NOT IN live_blobs;
DELETE FROM java_returns WHERE blob NOT IN live_blobs;
DELETE FROM java_chains WHERE blob NOT IN live_blobs;
DELETE FROM java_contexts WHERE blob NOT IN live_blobs;
DELETE FROM java_nested WHERE blob NOT IN live_blobs;
DELETE FROM java_types WHERE id NOT IN (
    SELECT child FROM java_parents UNION SELECT parent FROM java_parents
    UNION SELECT owner FROM java_returns UNION SELECT result FROM java_returns
    UNION SELECT owner FROM java_chains
    UNION SELECT owner FROM java_nested
);
