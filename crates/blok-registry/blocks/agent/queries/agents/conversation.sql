-- outcome and reason: how the last answer ended, null while it is being made.
SELECT c.id, c.agent, CASE WHEN c.open_answer IS NULL THEN 'idle' ELSE 'answering' END AS status, a.outcome, a.reason
FROM blok_agent_conversations c
LEFT JOIN blok_agent_answers a ON a.conversation_id = c.id AND a.number = c.answers
WHERE c.id = :id AND c.owner = :owner
