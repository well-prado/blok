SELECT id, agent, CASE WHEN open_answer IS NULL THEN 'idle' ELSE 'answering' END AS status FROM blok_agent_conversations
WHERE id = :id AND owner = :owner
