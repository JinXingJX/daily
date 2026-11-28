#!/usr/bin/env node
// Enforceable architectural invariants for Daily.
// Run via `npm run check:arch`. Fails fast on dependency-layer drift,
// protocol/RPC/WIT desync, or GPUI design-system regressions.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const errors = [];

function fail(rule, message) {
  errors.push(`[${rule}] ${message}`);
}

function readText(relPath) {
  return fs.readFileSync(path.join(root, relPath), "utf8");
}

function walkRust(relDir) {
  const results = [];
  const start = path.join(root, relDir);
  if (!fs.existsSync(start)) return results;
  for (const entry of fs.readdirSync(start, { withFileTypes: true })) {
    const rel = path.join(relDir, entry.name);
    if (entry.isDirectory()) {
      results.push(...walkRust(rel));
    } else if (entry.name.endsWith(".rs")) {
      results.push(rel);
    }
  }
  return results;
}

function stripTestModule(source) {
  const idx = source.search(/^#\[cfg\(test\)\]\s+mod\s+\w+/m);
  return idx >= 0 ? source.slice(0, idx) : source;
}

// 1. Crate dependency boundaries
function checkCrateBoundaries() {
  const rules = [
    {
      manifest: "crates/daily-agent-core/Cargo.toml",
      forbidden: [
        "reqwest",
        "daily-agent-providers",
        "daily-desktop-runtime",
        "daily-app-protocol",
        "rusqlite",
        "wasmtime",
      ],
    },
    {
      manifest: "crates/daily-agent-providers/Cargo.toml",
      forbidden: ["daily-desktop-runtime", "daily-app-protocol", "rusqlite", "wasmtime"],
    },
    {
      manifest: "crates/daily-app-protocol/Cargo.toml",
      forbidden: [
        "daily-desktop-runtime",
        "daily-agent-core",
        "daily-agent-providers",
        "ts-rs",
      ],
    },
    {
      manifest: "crates/daily-desktop-gpui/Cargo.toml",
      forbidden: [
        "daily-desktop-runtime",
        "daily-core",
        "daily-agent-core",
        "daily-agent-providers",
      ],
    },
  ];
  for (const { manifest, forbidden } of rules) {
    const content = readText(manifest);
    for (const dep of forbidden) {
      const re = new RegExp(`^\\s*${dep.replace(/[-/]/g, "\\$&")}\\s*=`, "m");
      if (re.test(content)) {
        fail("crate-boundary", `${manifest} must not depend on ${dep}`);
      }
    }
  }
}

// 2. Backend foundation acyclicity
function checkRuntimeFoundation() {
  const forbiddenHighLayers = [
    "crate::runtime",
    "crate::state",
    "crate::agent",
    "crate::plugins",
    "crate::workers",
    "crate::mcp",
    "crate::harness",
    "crate::capabilities",
    "crate::boards",
  ];
  const foundationFiles = [
    "crates/daily-desktop-runtime/src/limits.rs",
    "crates/daily-desktop-runtime/src/error.rs",
    "crates/daily-desktop-runtime/src/util.rs",
    "crates/daily-desktop-runtime/src/db.rs",
    ...walkRust("crates/daily-desktop-runtime/src/fs_utils"),
    ...walkRust("crates/daily-desktop-runtime/src/net"),
  ];
  for (const rel of foundationFiles) {
    const prod = stripTestModule(readText(rel));
    for (const mod of forbiddenHighLayers) {
      if (prod.includes(mod)) {
        fail("runtime-layer", `${rel} (foundation) must not import ${mod}`);
      }
    }
  }
  const sandbox = stripTestModule(
    readText("crates/daily-desktop-runtime/src/fs_utils/sandbox.rs"),
  );
  if (sandbox.includes("serde_json")) {
    fail("runtime-layer", "fs_utils/sandbox.rs must stay decoupled from serde_json");
  }
}

// 3. GPUI acyclicity & design-system hygiene
function checkGpuiArchitecture() {
  const leafFiles = [
    "crates/daily-desktop-gpui/src/theme.rs",
    "crates/daily-desktop-gpui/src/ui.rs",
    "crates/daily-desktop-gpui/src/log.rs",
    "crates/daily-desktop-gpui/src/text.rs",
    "crates/daily-desktop-gpui/src/plugin_registry.rs",
    "crates/daily-desktop-gpui/src/workspace.rs",
  ];
  const featureViews = [
    "crate::app",
    "crate::journal",
    "crate::writer",
    "crate::timeline",
    "crate::short_drama",
    "crate::settings",
    "crate::project",
    "crate::inbox",
    "crate::extension",
  ];
  for (const rel of leafFiles) {
    const prod = stripTestModule(readText(rel));
    for (const view of featureViews) {
      if (prod.includes(view)) {
        fail("gpui-layer", `${rel} (foundation) must not import ${view}`);
      }
    }
  }

  const boardModel = stripTestModule(
    readText("crates/daily-desktop-gpui/src/canvas/board_model.rs"),
  );
  if (boardModel.includes("crate::surfaces")) {
    fail("gpui-layer", "canvas/board_model.rs must not depend on crate::surfaces");
  }

  for (const rel of walkRust("crates/daily-desktop-gpui/src/app")) {
    const prod = stripTestModule(readText(rel));
    if (prod.includes("crate::open_workspace")) {
      fail("gpui-layer", `${rel} must use WorkspaceOpener instead of crate::open_workspace`);
    }
    if (prod.includes(".unwrap()")) {
      fail("gpui-safety", `${rel} must not use unchecked .unwrap() in production code`);
    }
  }

  const legacyTokens = /\bPAPER_(?:INK|INK_3|LINE|LINE_STRONG|ONLINE|PENDING|ERROR|SIGNAL_INK|TINT_SIGNAL)\b/;
  for (const rel of walkRust("crates/daily-desktop-gpui/src")) {
    const prod = stripTestModule(readText(rel));
    if (legacyTokens.test(prod)) {
      fail("gpui-theme", `${rel} uses banned light-only PAPER_* constant; use ui::t() tokens`);
    }
    if (rel !== "crates/daily-desktop-gpui/src/theme.rs" && /rgb\(0x[0-9a-fA-F]+\)/.test(prod)) {
      fail("gpui-theme", `${rel} hardcodes rgb(0x...) instead of using Theme tokens`);
    }
  }
}

// 4. Desktop command parity between GPUI and backend dispatchers
function checkCommandParity() {
  const runtimeMod = readText("crates/daily-desktop-runtime/src/runtime/mod.rs");
  const blockMatch = runtimeMod.match(/desktop_commands!\s*\{([\s\S]*?)^\}/m);
  if (!blockMatch) {
    fail("command-parity", "Could not locate desktop_commands! in runtime/mod.rs");
    return;
  }
  const commands = new Set();
  for (const m of blockMatch[1].matchAll(/"([a-z0-9_]+)"\s*=>/g)) {
    commands.add(m[1]);
  }
  const termWorker = readText("crates/daily-desktop-runtime/src/terminal_worker.rs");
  for (const m of termWorker.matchAll(/"(terminal_[a-z0-9_]+)"\s*=>/g)) {
    commands.add(m[1]);
  }
  const serverMain = readText("crates/daily-app-server/src/main.rs");
  for (const m of serverMain.matchAll(/request\.method\s*==\s*"([a-z0-9_]+)"/g)) {
    commands.add(m[1]);
  }

  const callPatterns = [
    /\.call(?:_typed)?(?:::<[^()\n]+>)?\(\s*"([a-z0-9_]+)"/g,
    /\.change\(\s*"([a-z0-9_]+)"/g,
  ];
  for (const rel of walkRust("crates/daily-desktop-gpui/src")) {
    const prod = stripTestModule(readText(rel));
    for (const pattern of callPatterns) {
      for (const m of prod.matchAll(pattern)) {
        const cmd = m[1];
        if (!commands.has(cmd)) {
          fail(
            "command-parity",
            `${rel} invokes unknown sidecar command "${cmd}" (not in DESKTOP_COMMANDS or TerminalWorker)`,
          );
        }
      }
    }
  }
}

// 5. Native WIT contract parity
function checkWitParity() {
  const wit = readText("packages/native-plugin-sdk/wit/extension.wit");
  const nativeRs = readText("crates/daily-desktop-runtime/src/plugins/native.rs");
  const pkgMatch = wit.match(/package\s+([a-z0-9:.-]+)@([0-9.]+);/);
  const ifaceMatch = wit.match(/interface\s+([a-z0-9-]+)\s*\{/);
  const exportMatch = wit.match(/export\s+([a-z0-9-]+)\s*:/);
  if (!pkgMatch || !ifaceMatch || !exportMatch) {
    fail("wit-parity", "Could not parse packages/native-plugin-sdk/wit/extension.wit");
    return;
  }
  const expectedInterface = `${pkgMatch[1]}/${ifaceMatch[1]}@${pkgMatch[2]}`;
  const expectedExport = exportMatch[1];
  if (!nativeRs.includes(`"${expectedInterface}"`)) {
    fail(
      "wit-parity",
      `plugins/native.rs does not bind WIT interface "${expectedInterface}"`,
    );
  }
  if (!nativeRs.includes(`"${expectedExport}"`)) {
    fail("wit-parity", `plugins/native.rs does not invoke WIT export "${expectedExport}"`);
  }
}

// 6. Plugin SDK RPC coverage (bidirectional)
function checkPluginSdkCoverage() {
  const generated = readText("packages/plugin-sdk/src/methods.generated.ts");
  const hostTs = readText("packages/plugin-sdk/src/host.ts");
  const generatedMethods = new Set();
  for (const m of generated.matchAll(/"([a-zA-Z0-9_.]+)",/g)) {
    generatedMethods.add(m[1]);
  }
  const hostMethods = new Set();
  for (const m of hostTs.matchAll(/rpc<[^()]+>\(\s*"([a-zA-Z0-9_.]+)"/g)) {
    hostMethods.add(m[1]);
  }
  for (const method of generatedMethods) {
    if (!hostMethods.has(method)) {
      fail(
        "sdk-rpc-coverage",
        `PLUGIN_RPC_METHODS entry "${method}" is not exposed via rpc(...) in packages/plugin-sdk/src/host.ts`,
      );
    }
  }
  for (const method of hostMethods) {
    if (!generatedMethods.has(method)) {
      fail(
        "sdk-rpc-coverage",
        `packages/plugin-sdk/src/host.ts invokes unknown RPC method "${method}" not in PLUGIN_RPC_METHODS`,
      );
    }
  }
  if (hostTs.includes("as unknown as DailyPluginApi")) {
    fail("sdk-typing", "packages/plugin-sdk/src/host.ts must not bypass typing with `as unknown as DailyPluginApi`");
  }
}

checkCrateBoundaries();
checkRuntimeFoundation();
checkGpuiArchitecture();
checkCommandParity();
checkWitParity();
checkPluginSdkCoverage();

if (errors.length > 0) {
  console.error("Architecture check failed:\n" + errors.map((e) => `  - ${e}`).join("\n"));
  process.exit(1);
}
console.log("Architecture checks passed (crate boundaries, layer acyclicity, GPUI hygiene, command/WIT/SDK parity).");
