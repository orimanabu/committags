-- Start from the symbol index, then look up only matching blobs in each layer.
WITH layers(id) AS (
    SELECT ?1 UNION ALL SELECT base FROM deltas WHERE snapshot = ?1
),
hits AS MATERIALIZED (
    SELECT f.path, t.line, t.def
    FROM layers l CROSS JOIN tags t CROSS JOIN files f
    WHERE t.symbol = ?2 AND (t.def = ?3 OR t.def = 1)
      AND f.snapshot = l.id AND f.blob = t.blob
      AND (l.id = ?1 OR NOT EXISTS (
          SELECT 1 FROM invalidated i WHERE i.snapshot = ?1 AND i.path = f.path
      ))
)
SELECT path, line FROM hits
WHERE def = ?3 AND (?3 OR EXISTS (SELECT 1 FROM hits WHERE def = 1))
ORDER BY path, line
