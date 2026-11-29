import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const rpcSource = join(root, "crates", "daily-desktop-runtime", "src", "plugins", "rpc", "mod.rs");
const sdkTarget = join(root, "packages", "plugin-sdk", "src", "methods.generated.ts");
const check = process.argv.includes("--check");

const source = readFileSync(rpcSource, "utf8");
const block = source.match(/const PLUGIN_RPC_METHODS:[\s\S]*?=\s*&\[([\s\S]*?)\];/);
if (!block) {
  throw new Error(`Could not locate PLUGIN_RPC_METHODS in ${rpcSource}`);
}

const bodyWithoutComments = block[1].replace(/\/\/[^\n]*/g, "");
const methods = [...bodyWithoutComments.matchAll(/\(\s*"([^"]+)",\s*spec\(/g)].map((m) => m[1]);
if (methods.length === 0) {
  throw new Error(`Parsed 0 methods from PLUGIN_RPC_METHODS in ${rpcSource}`);
}

const generated =
  "// Generated from daily-desktop-runtime `PLUGIN_RPC_METHODS`. Do not edit; run `npm run gen:protocol`.\n" +
  `export const PLUGIN_RPC_METHODS = [\n${methods.map((name) => `  "${name}",`).join("\n")}\n] as const;\n\n` +
  "export type PluginRpcMethod = (typeof PLUGIN_RPC_METHODS)[number];\n";

if (check) {
  const current = readFileSync(sdkTarget, "utf8");
  if (current !== generated) {
    throw new Error("Plugin SDK methods are stale. Run npm run gen:protocol.");
  }
} else {
  writeFileSync(sdkTarget, generated);
}
