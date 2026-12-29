import test from "node:test";
import assert from "node:assert/strict";
import { generateKeyPair, SignJWT } from "jose";
import { verify } from "./verify.mjs";

test("require a trusted main branch job and exact resource audience", async () => {
  const { publicKey, privateKey } = await generateKeyPair("RS256");
  const repo = "untra-operator/operator";
  const ref = "refs/heads/main";
  const claims = {
    iss: "https://forgejo.kube.untra.casa/api/actions",
    aud: "https://operator.kube.untra.casa",
    repository: repo,
    ref,
    sub: `repo:${repo}:ref:${ref}`,
    event_name: "workflow_dispatch",
    workflow_ref: `${repo}/.forgejo/workflows/oidc.yaml@${ref}`,
    exp: Math.floor(Date.now() / 1000) + 120,
  };
  const token = (changes) =>
    new SignJWT({ ...claims, ...changes }).setProtectedHeader({ alg: "RS256" }).sign(privateKey);
  await verify(await token({}), publicKey);
  const integration = await token({
    workflow_ref: `${repo}/.forgejo/workflows/e2e-auth.yaml@${ref}`,
  });
  await assert.rejects(verify(integration, publicKey));
  await verify(integration, publicKey, "e2e-auth");
  await assert.rejects(verify(await token({}), publicKey, "e2e-auth"));
  const identified = {
    repository_owner_id: "17",
    repository_id: "23",
    sub: `repo:untra-operator-17/operator-23:ref:${ref}`,
  };
  await verify(await token(identified), publicKey);
  await assert.rejects(verify(await token({ ...identified, repository_id: "24" }), publicKey));
  for (const key of Object.keys(claims)) {
    await assert.rejects(
      verify(await token({ [key]: key === "exp" ? 1 : "other" }), publicKey),
      key,
    );
  }
});
