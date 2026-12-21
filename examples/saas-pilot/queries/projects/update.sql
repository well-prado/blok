UPDATE projects
SET name = COALESCE(:name, name), description = COALESCE(:description, description), archived = COALESCE(CAST(:archived AS INTEGER), archived), updated_at = CURRENT_TIMESTAMP
WHERE id = :id AND owner = :owner
RETURNING id, name, description, archived, created_at, updated_at
