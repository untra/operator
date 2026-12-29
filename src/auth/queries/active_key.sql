SELECT user_id, profile_id, expires_at
FROM access_key
WHERE id = ?1
    AND user_id IS NOT NULL
    AND profile_id IS NOT NULL
    AND revoked_at IS NULL
