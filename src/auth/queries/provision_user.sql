INSERT INTO operator_user (id, connection_id, issuer, subject, created_at)
VALUES (?1, ?2, ?3, ?4, ?5)
ON CONFLICT(issuer, subject) DO NOTHING
