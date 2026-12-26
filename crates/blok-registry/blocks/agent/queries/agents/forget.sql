-- Only the person's own, and not while the agent is answering in it.
DELETE FROM blok_agent_conversations WHERE id = :id AND owner = :owner AND open_answer IS NULL
