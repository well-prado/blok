SELECT id, project_id, title, done, due_on, created_at, updated_at
FROM tasks
WHERE owner = :owner AND (:project_id IS NULL OR project_id = :project_id)
  AND (:after IS NULL OR id < :after)
ORDER BY id DESC
LIMIT 51
