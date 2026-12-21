-- No row when the project is not the caller's.
INSERT INTO tasks (id, owner, project_id, title, done, due_on)
SELECT :id, :owner, :project_id, :title, CAST(:done AS INTEGER), :due_on
WHERE EXISTS (SELECT 1 FROM projects WHERE id = :project_id AND owner = :owner)
RETURNING id, project_id, title, done, due_on, created_at, updated_at
