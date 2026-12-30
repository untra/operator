SELECT id, connection_id, issuer, subject, enabled, administrator
FROM operator_user
WHERE id = ?1
