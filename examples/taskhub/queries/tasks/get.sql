SELECT id, project_id, title, done, due_on, created_at, updated_at
FROM tasks
WHERE id = :id AND owner = :owner
