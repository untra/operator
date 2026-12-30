# Forgejo Actions runbook

`workflows/deploy-casa.yaml` builds `Dockerfile.local` with the dev license keyring and upgrades the `operator` release at `operator.<devhost>` to that ref's `charts/operator` and image, keeping the release's helmfile values. `workflows/pr.yaml` is the required check on `main`: it builds the same arm64 image without pushing it, then runs the `e2e/` Playwright suites against it (`scripts/ci/e2e.sh`).
Runner egress isn't restricted (jobs reach the internet through OrbStack's NAT), but everything they pull comes from Forgejo mirrors anyway, for pinning and speed. These commands refresh the mirrors from a workstation.

| Workflow / job | Runner label | Reaches |
| --- | --- | --- |
| `deploy-casa` / `build` | `docker` | Forgejo registry and mirrors; `deb.debian.org`, `registry.npmjs.org`, `index.crates.io`, `static.crates.io` at build time |
| `deploy-casa` / `deploy` | `helmfile` | Forgejo registry, cluster API |
| `pr` / `arm64` | `docker` | as `build`, plus `webhook.operator.untra.casa` for the license suite |
| `e2e-auth` / `integration`, `workload` | `docker` | Forgejo, image mirrors, Cargo and npm registries, Ubuntu ports, Casa Operator and IdPs |
| `e2e-checkout` / `arm64` | `docker` | as `build`, plus `api.stripe.com`, `checkout.stripe.com`, `app`/`api`/`webhook.operator.untra.casa` |

Common shell setup:

```sh
FORGEJO=https://forgejo.<devhost>
REPO=untra-operator/operator
MIRROR=forgejo.<devhost>/untra-operator/mirror
FORGEJO_TOKEN=...   # scopes: write:package, write:repository, write:organization
api() { curl -fsS -H "Authorization: token $FORGEJO_TOKEN" -H 'Content-Type: application/json' "$@"; }
```

## License secrets

`OPERATOR_LICENSE_ROOT_KEYS` must carry the **dev** root only; the prod root belongs to GitHub `untra/operator`.

```sh
api -X PUT "$FORGEJO/api/v1/repos/$REPO/actions/secrets/OPERATOR_LICENSE_ROOT_KEYS" \
  -d "$(jq -cn --arg k "$(cat ~/untra-keys/keys/untra-dev-2026.pub)" '{data: ({"untra-dev-2026": $k} | tojson)}')"
api -X PUT "$FORGEJO/api/v1/repos/$REPO/actions/secrets/OPERATOR_LICENSE_ISSUER" -d '{"data":"operator-licensing"}'
api -X PUT "$FORGEJO/api/v1/repos/$REPO/actions/secrets/OPERATOR_PURCHASE_URL" \
  -d '{"data":"https://app.operator.untra.casa/checkout?sku=premium-lifetime"}'
api "$FORGEJO/api/v1/repos/$REPO/actions/secrets" | jq -r '.[].name'   # names only; values are write-only
```

`OPERATOR_PURCHASE_URL` is the Buy Premium link compiled into the binary; the build appends `profile_id` and the UI appends `return_to`.
A release build (`OPERATOR_RELEASE=1`) fails unless it is an `https://<storefront>/checkout?sku=<sku>` link.
`<sku>` is a platform SKU id from `GET https://api.<zone>/billing/products` (also the Stripe Price `lookup_key`), never a Stripe `prod_` id; an unknown SKU makes the storefront answer "This checkout link is invalid." instead of redirecting to Stripe.

| Forge | `OPERATOR_PURCHASE_URL` | Stripe |
| --- | --- | --- |
| GitHub `untra/operator` (releases) | `https://app.operator.untra.app/checkout?sku=premium-lifetime` | live |
| Forgejo (`deploy-casa`, `pr`, `e2e-checkout`) | `https://app.operator.untra.casa/checkout?sku=premium-lifetime` | sandbox |

```sh
gh secret set OPERATOR_PURCHASE_URL --repo untra/operator --body 'https://app.operator.untra.app/checkout?sku=premium-lifetime'
```

## Base image mirror

Re-run whenever a `FROM` in `Dockerfile.local` or `e2e/Dockerfile` changes; the Playwright tag tracks `@playwright/test` in `e2e/package.json`. Digest-pinned refs copy whole, so the pin still resolves; the rest copy arm64 only. `--jobs 1` keeps large layer uploads under the ingress timeout.

```sh
: "${MIRROR:?run the common shell setup first}"
crane auth login forgejo.<devhost> -u <registry-user> --password-stdin <<<"$FORGEJO_TOKEN"
sed -n 's/^FROM \${BASE_REGISTRY}\([^ ]*\).*/\1/p' Dockerfile.local e2e/Dockerfile | sort -u | while read -r ref; do
  case $ref in
    *@*) crane copy --jobs 1 "$ref" "$MIRROR/${ref%@*}" ;;
    *) crane copy --jobs 1 --platform linux/arm64 "$ref" "$MIRROR/$ref" ;;
  esac
done
crane digest "$MIRROR/debian:trixie-slim"   # must equal the sha256 pinned in Dockerfile.local
```

## Checkout action mirror

A pull mirror refreshes from the Forgejo server, so only the server needs egress to `code.forgejo.org`.
The `actions` org must be public so runners can fetch it without credentials.

```sh
api -X POST "$FORGEJO/api/v1/orgs" -d '{"username":"actions","visibility":"public"}'   # once
api -X POST "$FORGEJO/api/v1/repos/migrate" -d '{"clone_addr":"https://code.forgejo.org/actions/checkout",
  "repo_owner":"actions","repo_name":"checkout","mirror":true,"service":"git"}'          # once
api -X POST "$FORGEJO/api/v1/repos/actions/checkout/mirror-sync"                        # refresh
```

## E2E suites

`pr` runs the projects in `e2e/playwright.config.ts` (`checkout` skips there; see Sandbox checkout): `workspace` (admin setup and onboarding on a fresh server) and `license` (a test-mode key from the platform webhook's `GET /e2e/license`, applied to that server's configuration). The license suite skips while `OPERATOR_E2E_LICENSE_TOKEN` is unset, so leave it unset until the casa webhook serves the route. Its value is the casa webhook's `E2E_LICENSE_TOKEN`.

```sh
api -X PUT "$FORGEJO/api/v1/repos/$REPO/actions/secrets/OPERATOR_E2E_LICENSE_TOKEN" \
  -d "$(jq -cn --arg v "$E2E_LICENSE_TOKEN" '{data: $v}')"
api -X PUT "$FORGEJO/api/v1/repos/$REPO/actions/secrets/OPERATOR_E2E_CA_CERT" \
  -d "$(jq -cn --arg v "$(cat casa-root-ca.pem)" '{data: $v}')"   # only if the runner does not already trust the casa CA
```

Run the same thing locally with `make e2e`; pass the two `OPERATOR_E2E_*` variables to include the license suite.

## Sandbox checkout

`workflows/e2e-checkout.yaml` (dispatch only) runs `e2e/checkout` against a throwaway server built from the dispatched ref. It makes two sandbox purchases, one per flow, each paid on Stripe's hosted page with the test card:

- **setup**: a new workspace buys from the onboarding paywall. The storefront sends the key back to `/?checkout=setup#license_key=…`; the server installs it and onboarding resumes at the license step with its draft intact, then initializes.
- **upgrade**: the same workspace, made free again, follows a paywall to `#/settings/premium` and buys there. The return lands on the Premium page's unlocked view, and `#/settings/license` shows Premium with a "Manage license" link to the storefront's `/account`.

The `checkout` query on `return_to` names the flow; the storefront keeps it because it only rejects a fragment.

The build uses the casa `OPERATOR_PURCHASE_URL` (see License secrets), so the Buy link opens the sandbox storefront; the job fails unless it is `https://app.operator.untra.casa/checkout?sku=…`.

Stripe cannot reach the casa webhook. casa runs a `stripe-listen` relay for every purchase (operator-private `stripeListen` in `deploy/env/casa.yaml`, Secret `stripe-listen`); the job also runs its own `stripe listen`, which is redundant but harmless because the webhook inbox is unique per event id. The casa webhook must accept the listener signing secret.

```sh
STRIPE_API_KEY=sk_test_... stripe listen --print-secret   # set as STRIPE_WEBHOOK_SECRET (or _PREVIOUS) in operator-private deploy/env/casa.yaml
crane copy --platform linux/arm64 stripe/stripe-cli:v1.21.0 "$MIRROR/stripe/stripe-cli:v1.21.0"
api -X PUT "$FORGEJO/api/v1/repos/$REPO/actions/secrets/STRIPE_SANDBOX_API_KEY" \
  -d "$(jq -cn --arg v "$STRIPE_API_KEY" '{data: $v}')"
api -X POST "$FORGEJO/api/v1/repos/$REPO/actions/workflows/e2e-checkout.yaml/dispatches" -d '{"ref":"main"}'
```

The casa `api` needs the same sandbox's `STRIPE_SECRET_KEY` and `STRIPE_CHECKOUT_SUCCESS_URL=https://app.operator.untra.casa/license?session_id={CHECKOUT_SESSION_ID}`. It also needs one active Price whose `lookup_key` is the SKU. If the listener log shows `[400]` responses, the webhook's secret is wrong.

The same run works locally once `stripe listen --forward-to https://webhook.operator.untra.casa/webhooks/stripe` is running on the host:
`OPERATOR_E2E_CHECKOUT=1 scripts/ci/e2e.sh <image built with the casa purchase URL> --project=checkout`.

## Required check on main

The status context is `<workflow name> / <job name> (<event>)`. Confirm it on the first PR's commit status before requiring it, because a misspelled context blocks every merge.

```sh
api "$FORGEJO/api/v1/repos/$REPO/commits/<pr-head-sha>/statuses" | jq -r '.[].context'   # expect: pr / arm64 (pull_request)
api -X POST "$FORGEJO/api/v1/repos/$REPO/branch_protections" -d '{"rule_name":"main",
  "enable_status_check":true,"status_check_contexts":["pr / arm64 (pull_request)"]}'
# rule already exists:
api -X PATCH "$FORGEJO/api/v1/repos/$REPO/branch_protections/main" -d '{"enable_status_check":true,
  "status_check_contexts":["pr / arm64 (pull_request)"]}'
```

## Dispatch, status and rollback

```sh
api -X POST "$FORGEJO/api/v1/repos/$REPO/actions/workflows/deploy-casa.yaml/dispatches" -d '{"ref":"main"}'
api "$FORGEJO/api/v1/repos/$REPO/actions/runs?limit=1" | jq '.workflow_runs[0] | {id, status, html_url}'
helm history operator -n operator
helm rollback operator <revision> -n operator
```

Job logs are not readable through the API; open the run in the web UI.

Roll images through this workflow or `helm rollback`, not `kubectl set image`: `deploy` runs with `--force-conflicts`, so the next run overwrites out-of-band edits.

## Housekeeping

```sh
api "$FORGEJO/api/v1/repos/$REPO/actions/runners" | jq -r '.[] | "\(.name) \(.status) \(.labels | join(","))"'
api "$FORGEJO/api/v1/packages/untra-operator?type=container&q=operator" | jq -r '.[] | "\(.name):\(.version)"'
api -X DELETE "$FORGEJO/api/v1/packages/untra-operator/container/operator/<old-sha>"
docker buildx prune --filter until=168h --force   # on the docker runner host
```

`buildcache` is overwritten by every build; delete it to force a cold build.

## Hosted authentication tests

Run `make test-auth` for the Rust authorization, profile, transport and SQL tests plus synthetic signed Forgejo claims. The Node tests use Node 22+ and install the pinned jose dependency with npm. No live account is needed.

### Forgejo integration dispatch

Run **Actions → e2e-auth → Run workflow** on `main` in `untra-operator/operator`.
The integration job runs `make test-auth-rust` against the checked-out commit
in the Dockerfile.local auth-tests stage. The separate workload job runs the
synthetic tests and verifies its own live Forgejo identity. Both jobs run for
every selection. Nothing is deployed or pushed.

| providers | Browser tests against the currently deployed Casa server |
| --- | --- |
| `keycloak` (default) | Keycloak login, session checks and logout |
| `both` | Keycloak and Authentik, including the preapproved account lookup |
| `none` | Skip live browser login and omit password secrets |

Use the existing `REGISTRY_IMAGE` variable and the `REGISTRY_USERNAME` and
`REGISTRY_TOKEN` secrets. Both authentication workflows default to the public
Casa root in `.forgejo/oidc/casa-root.pem`. A nonempty `OPERATOR_E2E_CA_CERT` overrides that file for Node and the dedicated Chromium runner. If TLS fails, check for a stale override. On CA rotation, verify the new public certificate against an independently trusted root and update the fingerprint test. Store the operator-admin test password in the Forgejo Actions secret
`OPERATOR_E2E_KEYCLOAK_PASSWORD`. For `both`, also configure the secret
`OPERATOR_E2E_AUTHENTIK_PASSWORD` and variable `OPERATOR_AUTHENTIK_SUBJECT`.
Keep these credentials restricted to trusted workflows and never dispatch
credential-bearing checks against unreviewed code. Browser credentials are
streamed to a temporary in-memory filesystem in the disposable browser runner.

With the common shell setup above, dispatch the default suite using

```sh
api -X POST "$FORGEJO/api/v1/repos/$REPO/actions/workflows/e2e-auth.yaml/dispatches" -d '{"ref":"main","inputs":{"providers":"keycloak"}}'
```

### Casa browser tests

Use macOS with trusted Casa HTTPS certificates and connectivity to the cluster.
Install the browser once with `cd e2e && bun install --frozen-lockfile && node_modules/.bin/playwright install chromium`. Run the following targets from the repository root.

| Target | Prerequisites |
| --- | --- |
| `make e2e-keycloak` | Enabled Casa Keycloak connection and the preapproved Operator administrator |
| `make e2e-authentik` | Keycloak prerequisites plus one enabled Authentik connection, an approved distinct Operator account and `OPERATOR_AUTHENTIK_SUBJECT` |
| `make e2e-oidc` | Both provider setups |

Each provider uses the client ID `operator`, authorization code with S256 PKCE,
and the exact callback `https://operator.kube.untra.casa/api/v1/auth/oidc/callback`.
The provider must return auth_time for max_age=0. Store each password as a
generic password in macOS Keychain under account `operator-admin` with service
`keycloak.kube.untra.casa` or `authentik.kube.untra.casa`. Neither account
needs IdP administration rights.

The Keycloak test verifies the pinned connection, subject and Operator admin
IDs in `e2e/oidc/login.spec.ts`. For Authentik, set `OPERATOR_AUTHENTIK_SUBJECT`
to the exact hashed sub from the claims preview. The test uses a separate
Keycloak administrator session to look up the enabled account by connection,
issuer and subject, logs out, then checks the Authentik session against that
Operator user ID. The Authentik directory UUID is unrelated to this lookup.

The live suite creates and ends browser sessions. It never provisions accounts
or changes grants. Run only with the dedicated config and reporter. Debugging,
saved authentication state, screenshots, retries and traces are disabled.
Failures report the stage and a sanitized reason. Check the enabled provider list first, then
the account mapping, Keychain service and certificate trust. If interrupted
during login, review active sessions and end the test session.

### Forgejo workload identity

Dispatch `oidc.yaml` manually on main in `untra-operator/operator` with a
Docker-labelled runner providing Node 22+, npm and trusted Casa HTTPS.
Only the verification job requests OIDC. It checks the signed job token
against Casa discovery and keys, the Operator HTTPS audience, expiry,
repository, subject, workflow, event and branch. The token stays in memory.
This checks job identity independently of Operator access. No human login
secret or workload role in Operator is required.

If verification fails, use the reported stage to check runner OIDC support, Casa discovery and workflow
identity against `.forgejo/oidc/verify.mjs`. Keep token values and request
headers out of diagnostics.
