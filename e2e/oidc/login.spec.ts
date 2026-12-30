import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { test, expect, type APIRequestContext, type Page } from "@playwright/test";

const operator = "https://operator.kube.untra.casa";
const auth = "/api/v1/auth";
const session = `${auth}/session`;
const keycloakId = "7daa5604-fea4-4a86-96ed-9721a2bb9be4";
const admin = "2708b375-39b1-463e-affd-4556d55f1ea7";
const account = "operator-admin";

async function signIn(page: Page, origin: string, authentik: boolean) {
  const user = page
    .locator(authentik ? 'input[name="uid"],input[name="username"]' : "#username")
    .first();
  await user.waitFor();
  expect(new URL(page.url()).origin).toBe(origin);
  await user.fill(account);
  if (authentik) {
    await user.press("Enter");
  }
  const password = page.locator('input[type="password"]').first();
  await password.waitFor();
  expect(new URL(page.url()).origin).toBe(origin);
  const secret = process.env.CI
    ? readFileSync(authentik ? "/run/oidc/authentik" : "/run/oidc/keycloak", "utf8")
    : execFileSync(
        "/usr/bin/security",
        ["find-generic-password", "-s", new URL(origin).hostname, "-a", account, "-w"],
        { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"], timeout: 15000 },
      ).replace(/\n$/, "");
  if (!secret) {
    throw new Error("Empty password");
  }
  await password.fill(secret);
  await password.press("Enter");
}

async function readUsers(api: APIRequestContext) {
  const users: {
    id: string;
    enabled: boolean;
    connection_id: string;
    issuer: string;
    subject: string;
  }[] = [];
  for (;;) {
    const response = await api.get(`${auth}/users?offset=${users.length}`);
    expect(response.status()).toBe(200);
    const batch = await response.json();
    users.push(...batch);
    if (batch.length < 50) {
      return users;
    }
  }
}

async function login(
  page: Page,
  provider: string,
  id: string,
  expected: string,
  stage: (message: string) => void,
  check?: (api: APIRequestContext) => Promise<void>,
) {
  const context = page.context();
  const api = context.request;
  const origin = `https://${provider}.kube.untra.casa`;
  const authentik = provider === "authentik";
  await context.route("**/*", (route) => {
    const url = new URL(route.request().url());
    return [operator, origin].includes(url.origin) ? route.continue() : route.abort();
  });
  try {
    stage("check hosted login link");
    await page.goto("/");
    const link = page.locator(`a[href$="/auth/oidc/login/${id}"]`);
    await expect(link).toBeVisible();
    stage("check authorization code and PKCE redirect");
    const pending = page.waitForRequest(
      (r) => new URL(r.url()).origin === origin && r.isNavigationRequest(),
    );
    await link.click();
    const url = new URL((await pending).url());
    for (const [name, value] of Object.entries({
      client_id: "operator",
      response_type: "code",
      redirect_uri: `${operator}${auth}/oidc/callback`,
      code_challenge_method: "S256",
      max_age: "0",
    })) {
      expect(url.searchParams.get(name)).toBe(value);
    }
    for (const name of ["state", "nonce", "code_challenge"]) {
      expect(url.searchParams.get(name)).toBeTruthy();
    }
    stage("provider login and credential access");
    await signIn(page, origin, authentik);
    stage("complete callback for approved identity");
    await page.waitForURL(`${operator}/#/connections`);
    stage("check session and cookie");
    const cookie = (await context.cookies(operator)).find(
      (c) => c.name === "__Host-operator_session",
    );
    expect(cookie).toMatchObject({ secure: true, httpOnly: true, sameSite: "Strict", path: "/" });
    for (let i = 0; i < 2; i++) {
      if (i) {
        await page.reload();
      }
      const response = await api.get(session);
      expect(response.status()).toBe(200);
      expect(await response.json()).toMatchObject({ principal_kind: "session", subject: expected });
    }
    await check?.(api);
    stage("logout and session cleanup");
  } finally {
    if ((await context.cookies(operator)).some((c) => c.name === "__Host-operator_session")) {
      const { csrf_token } = await (await api.get(`${auth}/csrf`)).json();
      const logout = await api.post(`${auth}/logout`, {
        headers: { origin: operator, "x-operator-csrf": csrf_token },
      });
      expect(logout.ok()).toBeTruthy();
    }
  }
  expect((await api.get(session)).status()).toBe(401);
  stage("complete");
}

test("hosted browser identity", async ({ page, context, browser }, info) => {
  const provider = info.project.name;
  const authentik = provider === "authentik";

  const stage = (description: string) => {
    info.annotations.splice(0, info.annotations.length, { type: "stage", description });
  };
  stage("request public provider list");
  const api = context.request;
  const providers = await api.get(`${auth}/oidc/providers`, { maxRedirects: 0, timeout: 10000 });
  stage(`provider endpoint HTTP ${providers.status()}`);
  expect(providers.status()).toBe(200);
  stage("decode provider list");
  const entries: { provider: string; id: string }[] = await providers.json();
  const enabled = entries.filter((p) => p.provider === provider);
  stage(`expected enabled provider, found ${enabled.length}`);
  expect(enabled.length).toBeGreaterThan(0);
  const matches = enabled.filter((p) => authentik || p.id === keycloakId);
  stage(authentik ? "expected one Authentik connection" : "expected pinned Keycloak connection ID");
  expect(matches).toHaveLength(1);
  const id = matches[0].id;
  let expected = admin;
  const subject = process.env.OPERATOR_AUTHENTIK_SUBJECT;
  if (authentik) {
    stage("set OPERATOR_AUTHENTIK_SUBJECT to the verified hashed subject");
    expect(subject).toBeTruthy();
  }
  const check = async (client: APIRequestContext) => {
    stage("check administrator mapping");
    const connections = await (await client.get(`${auth}/oidc/connections`)).json();
    const connection = connections.find((c: { id: string }) => c.id === keycloakId);
    expect(new URL(connection.issuer).origin).toBe("https://keycloak.kube.untra.casa");
    expect(connection.client_id).toBe("operator");
    const users = await readUsers(client);
    expect(users).toContainEqual(
      expect.objectContaining({
        id: admin,
        administrator: true,
        enabled: true,
        connection_id: keycloakId,
        issuer: connection.issuer,
        subject: "c36e9402-f717-438d-98e5-704b3ba39d46",
      }),
    );

    if (authentik) {
      stage("check approved Authentik identity");
      const other = connections.find((c: { id: string }) => c.id === id);
      expect(new URL(other.issuer).origin).toBe("https://authentik.kube.untra.casa");
      expect(other.client_id).toBe("operator");
      const user = users.find(
        (u) =>
          u.enabled && u.connection_id === id && u.issuer === other.issuer && u.subject === subject,
      );
      if (!user) {
        throw new Error("Expected approved Authentik identity");
      }
      expected = user.id;
      expect(expected).not.toBe(admin);
    }
  };
  if (authentik) {
    const lookup = await browser.newContext({ baseURL: operator, serviceWorkers: "block" });
    try {
      await login(await lookup.newPage(), "keycloak", keycloakId, admin, stage, check);
    } finally {
      await lookup.close();
    }
  }
  await login(page, provider, id, expected, stage, authentik ? undefined : check);
});
