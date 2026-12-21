INSERT INTO projects (id, owner, name, description, archived)
VALUES (:id, :owner, :name, :description, CAST(:archived AS INTEGER))
RETURNING id, name, description, archived, created_at, updated_at
