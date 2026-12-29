CREATE TABLE IF NOT EXISTS configs (id INTEGER PRIMARY KEY, value TEXT UNIQUE);
CREATE TABLE IF NOT EXISTS snapshots (
    id INTEGER PRIMARY KEY, tree TEXT, config INTEGER, UNIQUE(tree, config)
);
CREATE TABLE IF NOT EXISTS blobs (
    id INTEGER PRIMARY KEY, oid TEXT, ext TEXT, config INTEGER, UNIQUE(oid, ext, config)
);
CREATE TABLE IF NOT EXISTS files (
    snapshot INTEGER, blob INTEGER, path TEXT, PRIMARY KEY(snapshot, blob, path)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS tags (
    symbol TEXT, def INTEGER, blob INTEGER, line INTEGER,
    PRIMARY KEY(symbol, def, blob, line)
) WITHOUT ROWID;
