INSERT INTO projects (id, owner, name, archived)
VALUES (:id, :owner, :name, CAST(:archived AS INTEGER))
RETURNING id, name, archived, created_at, updated_at
