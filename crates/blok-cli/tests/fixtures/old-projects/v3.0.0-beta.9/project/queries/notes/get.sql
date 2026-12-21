SELECT id, title, body, pinned, created_at, updated_at
FROM notes
WHERE id = :id AND owner = :owner
