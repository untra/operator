SELECT EXISTS (
    SELECT 1 FROM operator_user u
    JOIN oidc_connection c ON u.connection_id = c.id
    WHERE u.enabled AND u.administrator AND NOT c.disabled
)
