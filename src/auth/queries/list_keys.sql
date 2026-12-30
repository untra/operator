SELECT id, name, created_at, expires_at, last_used_at, revoked_at, replaces_id
FROM access_key
WHERE user_id = ?1
    AND profile_id = ?2
ORDER BY created_at DESC, id
LIMIT ?3 OFFSET ?4
