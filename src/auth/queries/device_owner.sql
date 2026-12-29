SELECT user_id
FROM refresh_family
WHERE id=?1
    AND user_id IS NOT NULL
    AND profile_id=?2
    AND revoked_at IS NULL
    AND absolute_expires_at>?3
