import { createRemoteJWKSet, errors } from "jose";
import { verify, issuer, audience, IdentityError } from "./verify.mjs";

let stage = "issuer discovery";

function trustedURL(value) {
  const url = new URL(value);
  if (url.origin !== new URL(issuer).origin) {
    throw new IdentityError("unexpected origin");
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
    throw new IdentityError(`HTTP ${response.status}`);
  }
  return response.json();
}

async function run() {
  const discovery = await read(`${issuer}/.well-known/openid-configuration`);
  if (discovery.issuer !== issuer) {
    throw new IdentityError("issuer mismatch");
  }
  stage = "signing key endpoint";
  const keys = createRemoteJWKSet(trustedURL(discovery.jwks_uri));
  stage = "runner OIDC configuration";
  const { ACTIONS_ID_TOKEN_REQUEST_URL: endpoint, ACTIONS_ID_TOKEN_REQUEST_TOKEN: secret } =
    process.env;
  if (!endpoint || !secret) {
    throw new IdentityError(
      "missing ACTIONS_ID_TOKEN_REQUEST_URL or ACTIONS_ID_TOKEN_REQUEST_TOKEN",
    );
  }
  const url = trustedURL(endpoint);
  url.searchParams.set("audience", audience);
  stage = "job token request";
  const token = await read(url, { Authorization: `Bearer ${secret}` });
  if (typeof token?.value !== "string") {
    throw new IdentityError("missing token value");
  }
  stage = "signing key lookup and JWT verification";
  await verify(token.value, keys, process.argv[2]);
}

function reason(error) {
  if (error instanceof IdentityError) {
    return error.message;
  }
  if (
    error instanceof errors.JWTClaimValidationFailed &&
    ["iss", "aud", "exp", "nbf"].includes(error.claim)
  ) {
    return `invalid ${error.claim} claim`;
  }
  if (error instanceof errors.JOSEError) {
    return error.code;
  }
  if (error instanceof SyntaxError) {
    return "invalid JSON response";
  }
  const code = error.cause?.code ?? error.code;
  if (
    [
      "ENOTFOUND",
      "EAI_AGAIN",
      "ECONNREFUSED",
      "ECONNRESET",
      "ETIMEDOUT",
      "SELF_SIGNED_CERT_IN_CHAIN",
      "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
      "CERT_HAS_EXPIRED",
      "ERR_TLS_CERT_ALTNAME_INVALID",
      "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
      "ERR_INVALID_URL",
    ].includes(code)
  ) {
    return code;
  }
  return error.name === "TimeoutError" ? "timeout" : "request failed";
}

run().catch((error) => {
  process.stderr.write(`Forgejo workload identity failed during ${stage} (${reason(error)})\n`);
  process.exitCode = 1;
});
