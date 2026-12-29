import type { Reporter, TestCase, TestResult } from "@playwright/test/reporter";
export default class SafeReporter implements Reporter {
  onTestEnd(test: TestCase, result: TestResult) {
    const stage =
      result.annotations.find((a) => a.type === "stage")?.description ?? "browser startup";
    const message = result.error?.message ?? "";
    const reason = [
      ["certificate|self.signed|unable to verify|ERR_TLS", "TLS trust or hostname error"],
      ["ENOTFOUND|EAI_AGAIN", "DNS lookup failed"],
      ["ECONNREFUSED", "connection refused"],
      ["ECONNRESET", "connection reset"],
      ["timeout|timed out", "timeout"],
    ].find(([pattern]) => new RegExp(pattern, "i").test(message))?.[1];
    const detail = reason ? ` (${reason})` : "";
    process.stdout.write(`${test.parent.project()?.name} ${result.status} ${stage}${detail}\n`);
  }
  onError() {
    process.stderr.write("Hosted login runner failed\n");
  }
}
