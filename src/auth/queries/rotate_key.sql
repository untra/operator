UPDATE access_key
SET revoked_at = ?1
WHERE id = ?2
    AND user_id = ?3
    AND profile_id = ?4
    AND revoked_at IS NULL
    AND julianday(expires_at) > julianday(?1)
