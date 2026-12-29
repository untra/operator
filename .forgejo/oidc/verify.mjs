import { jwtVerify } from "jose";

export const issuer = "https://forgejo.kube.untra.casa/api/actions";
export const audience = "https://operator.kube.untra.casa";
const repository = "untra-operator/operator";
const ref = "refs/heads/main";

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
  if (
    (payload.sub !== `repo:${repository}:ref:${ref}` && !identified) ||
    payload.repository !== repository ||
    payload.ref !== ref ||
    payload.event_name !== "workflow_dispatch" ||
    !["oidc", "e2e-auth"].includes(workflow) ||
    payload.workflow_ref !== `${repository}/.forgejo/workflows/${workflow}.yaml@${ref}`
  ) {
    throw new Error("Unexpected workflow identity");
  }
}
