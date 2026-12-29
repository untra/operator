SELECT id, client_id = ?2
    AND redirect_uri = ?3
    AND client_secret_file IS ?4
    AND provider = ?5
    AND NOT disabled
FROM oidc_connection
WHERE issuer = ?1
