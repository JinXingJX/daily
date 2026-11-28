import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const sdk = join(import.meta.dirname, "..", "packages", "plugin-sdk", "src", "methods.generated.ts");
const check = process.argv.includes("--check");
const temporary = check ? mkdtempSync(join(tmpdir(), "daily-protocol-")) : null;
const target = temporary ? join(temporary, "methods.generated.ts") : sdk;

try {
  execFileSync("cargo", ["+1.98.1", "test", "--locked", "-q", "-p", "daily-desktop-runtime", "--features", "ts", "export_bindings_plugin_rpc_methods"], {
    stdio: "inherit",
    env: { ...process.env, DAILY_PLUGIN_METHODS_EXPORT: target },
  });
  if (check && !readFileSync(sdk).equals(readFileSync(target))) {
    throw new Error("Plugin SDK methods are stale. Run npm run gen:protocol.");
  }
} finally {
  if (temporary) rmSync(temporary, { recursive: true });
}
