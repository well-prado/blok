-- The tools a person has not decided on yet.
SELECT tool, created_at AS since FROM blok_agent_calls WHERE conversation_id = :id AND status = 'asked' ORDER BY seq
