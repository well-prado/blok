INSERT INTO notes (id, owner, title, body, pinned)
VALUES (:id, :owner, :title, :body, CAST(:pinned AS INTEGER))
RETURNING id, title, body, pinned, created_at, updated_at
