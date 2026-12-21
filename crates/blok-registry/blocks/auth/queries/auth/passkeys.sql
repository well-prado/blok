-- @blok/auth: the signed-in user's passkeys, never their keys.
SELECT credential_id AS "credentialId", name, algorithm, backed_up AS "backedUp", created_at AS "createdAt", last_used_at AS "lastUsedAt"
FROM blok_auth_passkeys
WHERE user_id = :userId
ORDER BY created_at DESC, credential_id
