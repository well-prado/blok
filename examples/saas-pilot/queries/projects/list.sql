SELECT id, name, description, archived, created_at, updated_at
FROM projects
WHERE owner = :owner AND (:after IS NULL OR id < :after)
ORDER BY id DESC
LIMIT 51
