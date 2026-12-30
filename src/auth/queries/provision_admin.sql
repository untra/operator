INSERT INTO operator_user (id, connection_id, issuer, subject, enabled, administrator, created_at)
VALUES (?1, ?2, ?3, ?4, 1, 1, ?5)
ON CONFLICT (issuer, subject) DO UPDATE
SET enabled = 1, administrator = 1
WHERE connection_id = excluded.connection_id
RETURNING id
