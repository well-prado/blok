-- @blok/auth: removes one passkey of the signed-in user (no row for another user's).
DELETE FROM blok_auth_passkeys WHERE user_id = :userId AND credential_id = :credentialId
