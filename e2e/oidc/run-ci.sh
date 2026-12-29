#!/usr/bin/env bash
set -euo pipefail
umask 077
case "${1:-}" in
  keycloak) projects=(--project=keycloak) ;;
  both) projects=(--project=keycloak --project=authentik) ;;
  *) exit 2 ;;
esac
for field in keycloak authentik casa.pem; do
  IFS= read -r -d '' value
  printf '%s' "$value" > "/run/oidc/$field"
done
unset value
if [[ -s /run/oidc/casa.pem ]]; then
  export NODE_EXTRA_CA_CERTS=/run/oidc/casa.pem
  for db in "$HOME/.pki/nssdb" "$HOME/.local/share/pki/nssdb"; do
    mkdir -p "$db"
    certutil -N --empty-password -d "sql:$db"
    certutil -A -d "sql:$db" -n casa -t "C,," -i "$NODE_EXTRA_CA_CERTS"
  done
fi
export CI=1 OPERATOR_FORGEJO_AUTH=1
exec node_modules/.bin/playwright test --config=playwright.oidc.config.ts "${projects[@]}"
