UPDATE projects
SET name = :name, description = :description, archived = CAST(:archived AS INTEGER), updated_at = CURRENT_TIMESTAMP
WHERE id = :id AND owner = :owner
RETURNING id, name, description, archived, created_at, updated_at
