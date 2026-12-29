UPDATE oidc_connection SET issuer = trim(issuer, ' ' || char(9, 10, 13))
WHERE issuer <> trim(issuer, ' ' || char(9, 10, 13))
  AND NOT EXISTS (SELECT 1 FROM oidc_connection o WHERE o.issuer = trim(oidc_connection.issuer, ' ' || char(9, 10, 13)));
UPDATE operator_user SET issuer = trim(issuer, ' ' || char(9, 10, 13))
WHERE issuer <> trim(issuer, ' ' || char(9, 10, 13))
  AND NOT EXISTS (SELECT 1 FROM operator_user o WHERE o.subject = operator_user.subject AND o.issuer = trim(operator_user.issuer, ' ' || char(9, 10, 13)));
