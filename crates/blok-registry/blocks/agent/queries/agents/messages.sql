-- What both said, without the calls to tools.
SELECT seq, role, text, created_at AS at FROM blok_agent_messages
WHERE conversation_id = :id AND role IN ('user', 'assistant') AND text <> '' AND seq > COALESCE(:after, -1)
  AND EXISTS (SELECT 1 FROM blok_agent_conversations c WHERE c.id = :id AND c.owner = :owner)
ORDER BY seq LIMIT 200
