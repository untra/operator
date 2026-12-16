import * as path from "node:path";
import * as v8 from "node:v8";
import Mocha from "mocha";
import { glob } from "glob";

export async function run(): Promise<void> {
  const testsRoot = path.resolve(__dirname, ".");

  const mocha = new Mocha({
    ui: "tdd",
    color: true,
    timeout: 20000,
  });

  const files = await glob("**/**.test.js", { cwd: testsRoot });
  files.forEach((f) => mocha.addFile(path.resolve(testsRoot, f)));

  return new Promise((resolve, reject) => {
    mocha.run((failures) => {
      if (process.env.NODE_V8_COVERAGE) {
        v8.takeCoverage();
      }
      if (failures > 0) {
        reject(new Error(`${failures} tests failed.`));
      } else {
        resolve();
      }
    });
  });
}
