SELECT id, title, body, pinned, created_at, updated_at
FROM notes
WHERE owner = :owner AND (:after IS NULL OR id < :after)
ORDER BY id DESC
LIMIT 51
