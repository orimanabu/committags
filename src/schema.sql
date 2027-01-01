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

-- Existing snapshots without a delta row are complete.
CREATE TABLE IF NOT EXISTS deltas (
    snapshot INTEGER PRIMARY KEY REFERENCES snapshots(id),
    base INTEGER NOT NULL REFERENCES snapshots(id),
    CHECK(snapshot <> base)
);
CREATE TABLE IF NOT EXISTS invalidated (
    snapshot INTEGER REFERENCES deltas(snapshot), path TEXT,
    PRIMARY KEY(snapshot, path)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS full_sizes (
    snapshot INTEGER PRIMARY KEY REFERENCES snapshots(id),
    file_count INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS visits (
    snapshot INTEGER PRIMARY KEY REFERENCES snapshots(id),
    sequence INTEGER NOT NULL UNIQUE
);

-- Group new postings by blob ID range to keep inserts local to the active range.
-- The original tags table remains readable without rewriting old caches.
CREATE TABLE IF NOT EXISTS tag_ranges (id INTEGER PRIMARY KEY);
CREATE TABLE IF NOT EXISTS ranged_tags (
    bucket INTEGER, symbol TEXT, def INTEGER, blob INTEGER, line INTEGER,
    PRIMARY KEY(bucket, symbol, def, blob)
) WITHOUT ROWID;

-- This singleton accelerates version discovery without changing snapshot keys.
CREATE TABLE IF NOT EXISTS pygments_probe (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    config TEXT NOT NULL, paths TEXT NOT NULL, stamp TEXT NOT NULL, suffix TEXT NOT NULL
);

-- File-relative Rust mod declarations and Cargo target hints.
CREATE TABLE IF NOT EXISTS rust_links (
    blob INTEGER, name TEXT, path TEXT,
    PRIMARY KEY(blob,name,path)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS rust_export_alias ON rust_links(name) WHERE name GLOB '@?*';

-- Go package clauses and module directives are independent of file location.
CREATE TABLE IF NOT EXISTS go_names (
    blob INTEGER PRIMARY KEY, name TEXT, module INTEGER
);
CREATE INDEX IF NOT EXISTS go_modules ON go_names(blob) WHERE module=1;

-- One posting list per language, operation, name and source blob.
CREATE TABLE IF NOT EXISTS deferred (
    symbol TEXT, blob INTEGER, data BLOB, PRIMARY KEY(symbol,blob)
) WITHOUT ROWID;

-- Module metadata belongs to the caller blob, not its checkout path.
CREATE TABLE IF NOT EXISTS ts_scopes (
    symbol TEXT, def INTEGER, blob INTEGER, source TEXT, line INTEGER,
    PRIMARY KEY(symbol,def,blob,source)
) WITHOUT ROWID;

-- Re-exports, base classes and annotated return types point to module names.
CREATE TABLE IF NOT EXISTS ts_edges (
    target TEXT, name TEXT, blob INTEGER, source TEXT, inherits INTEGER,
    PRIMARY KEY(target, name, blob, source, inherits)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ts_edge_names ON ts_edges(name);
CREATE TABLE IF NOT EXISTS ts_manifests (
    blob INTEGER PRIMARY KEY, data TEXT NOT NULL
);

-- Intern repeated Java package and class names across blobs and snapshots.
CREATE TABLE IF NOT EXISTS java_types (
    id INTEGER PRIMARY KEY, name TEXT UNIQUE, simple TEXT
);
CREATE INDEX IF NOT EXISTS java_simple ON java_types(simple);
CREATE TABLE IF NOT EXISTS java_parents (
    child INTEGER, parent INTEGER, blob INTEGER, interface INTEGER,
    PRIMARY KEY(child,parent,blob)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS java_children ON java_parents(parent);
CREATE TABLE IF NOT EXISTS java_returns (
    owner INTEGER, method TEXT, blob INTEGER, result INTEGER,
    PRIMARY KEY(owner,method,blob,result)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS java_chains (
    member TEXT, owner INTEGER, factory TEXT, blob INTEGER, line INTEGER,
    PRIMARY KEY(member,owner,factory,blob)
) WITHOUT ROWID;
-- Preserve generic signatures separately from the erased hierarchy index.
CREATE TABLE IF NOT EXISTS java_bindings (
    child INTEGER, parent INTEGER, blob INTEGER, signature TEXT,
    PRIMARY KEY(child,parent,blob)
) WITHOUT ROWID;

-- A delta overrides only crates whose module layout changed. An empty
-- payload masks a removed crate in the base snapshot.
CREATE TABLE IF NOT EXISTS rust_routes (
    snapshot INTEGER, root TEXT, data BLOB, PRIMARY KEY(snapshot,root)
) WITHOUT ROWID;

-- Compact references reserve two non-delimiter bytes after a marker.
CREATE TABLE IF NOT EXISTS scope_names (
    id INTEGER PRIMARY KEY CHECK(id BETWEEN 1 AND 64516), name TEXT NOT NULL UNIQUE
);
-- Scope slots are local to a blob, so unchanged files survive parent edits.
CREATE TABLE IF NOT EXISTS java_contexts (
    blob INTEGER, slot INTEGER, scopes TEXT,
    PRIMARY KEY(blob,slot)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS java_nested (
    name TEXT, owner INTEGER, blob INTEGER, access TEXT,
    PRIMARY KEY(name,owner,blob)
) WITHOUT ROWID;
