import { jwtVerify } from "jose";

export const issuer = "https://forgejo.kube.untra.casa/api/actions";
export const audience = "https://operator.kube.untra.casa";
const repository = "untra-operator/operator";
const ref = "refs/heads/main";

export class IdentityError extends Error {}

export async function verify(token, keys, workflow = "oidc") {
  const { payload } = await jwtVerify(token, keys, {
    algorithms: ["RS256"],
    issuer,
    audience,
    requiredClaims: ["exp"],
  });
  const ownerId = String(payload.repository_owner_id);
  const repoId = String(payload.repository_id);
  const identified =
    /^\d+$/.test(ownerId) &&
    /^\d+$/.test(repoId) &&
    payload.sub === `repo:untra-operator-${ownerId}/operator-${repoId}:ref:${ref}`;
  const checks = {
    repository: payload.repository === repository,
    ref: payload.ref === ref,
    event_name: payload.event_name === "workflow_dispatch",
    workflow_ref:
      ["oidc", "e2e-auth"].includes(workflow) &&
      payload.workflow_ref === `${repository}/.forgejo/workflows/${workflow}.yaml@${ref}`,
    sub: payload.sub === `repo:${repository}:ref:${ref}` || identified,
  };
  for (const [claim, valid] of Object.entries(checks)) {
    if (!valid) {
      throw new IdentityError(`Unexpected workflow claim: ${claim}`);
    }
  }
}
