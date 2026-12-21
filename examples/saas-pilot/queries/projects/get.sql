SELECT id, name, description, archived, created_at, updated_at
FROM projects
WHERE id = :id AND owner = :owner
