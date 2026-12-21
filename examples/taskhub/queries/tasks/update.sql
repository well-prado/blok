UPDATE tasks
SET project_id = COALESCE(:project_id, project_id), title = COALESCE(:title, title), done = COALESCE(CAST(:done AS INTEGER), done), due_on = COALESCE(:due_on, due_on), updated_at = CURRENT_TIMESTAMP
WHERE id = :id AND owner = :owner
  AND (:project_id IS NULL OR EXISTS (SELECT 1 FROM projects WHERE id = :project_id AND owner = :owner))
RETURNING id, project_id, title, done, due_on, created_at, updated_at
