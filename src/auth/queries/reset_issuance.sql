INSERT INTO key_issuance (user_id, window_start, issued)
VALUES (?1, ?2, 0)
ON CONFLICT(user_id) DO UPDATE
SET window_start = excluded.window_start, issued = 0
WHERE key_issuance.window_start <= ?2 - ?3
