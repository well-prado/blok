-- @blok/auth: the API keys of one user, newest first (workflows/auth/api-keys@1). Never the hash.
SELECT id AS "keyId", name, prefix, scopes, expires_at AS "expiresAt", last_used_at AS "lastUsedAt",
       revoked_at AS "revokedAt", created_at AS "createdAt"
  FROM blok_auth_api_keys
 WHERE user_id = :userId
 ORDER BY created_at DESC, id
 LIMIT 200
