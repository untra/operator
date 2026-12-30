SELECT NOT EXISTS (SELECT 1 FROM oidc_connection)
    OR (
        EXISTS (SELECT 1 FROM oidc_connection WHERE issuer = ?1)
        AND NOT EXISTS (SELECT 1 FROM operator_user WHERE administrator)
    )
    OR EXISTS (
        SELECT 1 FROM operator_user
        WHERE issuer = ?1 AND subject = ?2 AND administrator AND enabled
    )
