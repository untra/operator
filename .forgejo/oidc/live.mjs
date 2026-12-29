import { createRemoteJWKSet } from "jose";
import { verify, issuer, audience } from "./verify.mjs";

function trustedURL(value) {
  const url = new URL(value);
  if (url.origin !== new URL(issuer).origin) {
    throw new Error("Unexpected origin");
  }
  return url;
}
async function read(url, headers) {
  const response = await fetch(url, {
    headers,
    redirect: "error",
    signal: AbortSignal.timeout(10000),
  });
  if (!response.ok) {
    throw new Error("OIDC request failed");
  }
  return response.json();
}
async function run() {
  const discovery = await read(`${issuer}/.well-known/openid-configuration`);
  if (discovery.issuer !== issuer) {
    throw new Error("Issuer mismatch");
  }
  const keys = createRemoteJWKSet(trustedURL(discovery.jwks_uri));
  const url = trustedURL(process.env.ACTIONS_ID_TOKEN_REQUEST_URL);
  url.searchParams.set("audience", audience);
  const token = await read(url, {
    Authorization: `Bearer ${process.env.ACTIONS_ID_TOKEN_REQUEST_TOKEN}`,
  });
  await verify(token.value, keys, process.argv[2]);
}
run().catch(() => {
  process.stderr.write("Forgejo workload identity verification failed\n");
  process.exitCode = 1;
});
