UPDATE notes
SET title = COALESCE(:title, title), body = COALESCE(:body, body), pinned = COALESCE(CAST(:pinned AS INTEGER), pinned), updated_at = CURRENT_TIMESTAMP
WHERE id = :id AND owner = :owner
RETURNING id, title, body, pinned, created_at, updated_at
