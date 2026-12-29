import { defineConfig } from "@playwright/test";

if (
  (process.env.CI && process.env.OPERATOR_FORGEJO_AUTH !== "1") ||
  process.env.DEBUG ||
  process.env.PWDEBUG
) {
  throw new Error(
    "Live browser login requires Keychain or the trusted Forgejo runner with debugging disabled",
  );
}

export default defineConfig({
  preserveOutput: "never",
  outputDir: "./test-results/oidc",
  testDir: "./oidc",
  workers: 1,
  retries: 0,
  timeout: 60000,
  forbidOnly: true,
  reporter: "./oidc/reporter.ts",
  use: {
    baseURL: "https://operator.kube.untra.casa",
    trace: "off",
    screenshot: "off",
    video: "off",
    serviceWorkers: "block",
  },
  projects: [{ name: "keycloak" }, { name: "authentik" }],
});
