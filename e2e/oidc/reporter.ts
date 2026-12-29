import type { Reporter, TestCase, TestResult } from "@playwright/test/reporter";
export default class SafeReporter implements Reporter {
  onTestEnd(test: TestCase, result: TestResult) {
    const stage =
      result.annotations.find((a) => a.type === "stage")?.description ?? "browser startup";
    process.stdout.write(`${test.parent.project()?.name} ${result.status} ${stage}\n`);
  }
  onError() {
    process.stderr.write("Hosted login runner failed\n");
  }
}
