-- @blok/auth: the signed-in user's API keys, never the keys or their hashes.
SELECT id AS "keyId", name, prefix, scopes, expires_at AS "expiresAt", last_used_at AS "lastUsedAt", revoked_at AS "revokedAt", created_at AS "createdAt"
FROM blok_auth_api_keys
WHERE user_id = :userId
ORDER BY created_at DESC, id
