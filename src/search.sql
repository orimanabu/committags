-- Start from the symbol index, then look up only matching blobs in each layer.
WITH layers(id) AS (
    SELECT ?1 UNION ALL SELECT base FROM deltas WHERE snapshot = ?1
),
postings AS MATERIALIZED (
    SELECT blob,line,def FROM matches
    UNION ALL
    SELECT blob, line, def FROM tags WHERE symbol = ?2 AND def >= ?3
    UNION ALL
    SELECT t.blob, t.line, t.def
    FROM tag_ranges r CROSS JOIN ranged_tags t
    WHERE t.bucket = r.id AND t.symbol = ?2 AND t.def >= ?3
),
hits AS MATERIALIZED (
    SELECT f.path, t.line, t.def, t.blob
    FROM layers l CROSS JOIN postings t CROSS JOIN files f
    WHERE f.snapshot = l.id AND f.blob = t.blob
      AND (l.id = ?1 OR NOT EXISTS (
          SELECT 1 FROM invalidated i WHERE i.snapshot = ?1 AND i.path = f.path
      ))
)
SELECT path, line, blob, def FROM hits
-- Imported calls can have a different file-relative definition key verified by the caller.
-- Mode 2 also returns defining paths for the short Rust name filter.
WHERE (def = ?3 OR (?4 = 2 AND def = 1 AND path GLOB '*.rs'))
  AND (?3 OR ?4 = 1 OR EXISTS (SELECT 1 FROM hits WHERE def = 1))
ORDER BY path, line
