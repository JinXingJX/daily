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
  const idx = source.search(/^#\[cfg\(test\)\]\s+mod\s+\w+\s*\{/m);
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

// 7. Phase 2 governance ratchets (DEC-01..DEC-09)
function checkGovernanceRatchets() {
  // DEC-01, DEC-03, DEC-06, DEC-09: retired paths must not return
  const retiredPaths = [
    "crates/daily-core",
    "crates/daily-agent-providers/src/antigravity",
    "crates/daily-desktop-runtime/src/protocol_exports.rs",
    "crates/daily-desktop-runtime/src/agent/sdk",
    "packages/plugin-sdk/src/workers.ts",
  ];
  for (const rel of retiredPaths) {
    if (fs.existsSync(path.join(root, rel))) {
      fail("retired-surface", `Retired path ${rel} must not exist`);
    }
  }

  // DEC-09: ts-rs must not appear in any Cargo.toml
  const cargoManifests = [
    "Cargo.toml",
    ...fs
      .readdirSync(path.join(root, "crates"), { withFileTypes: true })
      .filter((d) => d.isDirectory())
      .map((d) => path.join("crates", d.name, "Cargo.toml"))
      .filter((rel) => fs.existsSync(path.join(root, rel))),
  ];
  for (const rel of cargoManifests) {
    if (/\bts-rs\b/.test(readText(rel))) {
      fail("retired-surface", `${rel} must not depend on retired ts-rs`);
    }
  }

  // DEC-07: daily-agent-core must stay host-agnostic (no Daily plugin terminology)
  for (const rel of walkRust("crates/daily-agent-core/src")) {
    if (rel.endsWith("tests.rs") || rel.includes("/tests/")) continue;
    const prod = stripTestModule(readText(rel));
    if (/\b(pluginId|plugin_id|object_scope)\b/.test(prod)) {
      fail("agent-core-isolation", `${rel} must not contain Daily-specific plugin/object_scope terms`);
    }
  }

  // DEC-04: SettingsView must serve scopes on demand and ModelAuthConfigView must redact api_key
  const settingsMod = stripTestModule(readText("crates/daily-desktop-runtime/src/settings/mod.rs"));
  const modelTypes = stripTestModule(readText("crates/daily-desktop-runtime/src/model/types.rs"));
  const settingsViewMatch = settingsMod.match(/pub struct SettingsView\s*\{([\s\S]*?)\}/);
  if (!settingsViewMatch) {
    fail("settings-redaction", "Could not locate pub struct SettingsView in settings/mod.rs");
  } else if (/\bpub\s+scopes\s*:/.test(settingsViewMatch[1])) {
    fail("settings-redaction", "SettingsView must not embed raw scopes; use get_settings_scopes on demand");
  }
  const modelViewMatch = modelTypes.match(/pub struct ModelConfigView\s*\{([\s\S]*?)\}/);
  if (!modelViewMatch) {
    fail("settings-redaction", "Could not locate pub struct ModelConfigView in model/types.rs");
  } else if (!modelViewMatch[1].includes("ModelAuthConfigView")) {
    fail("settings-redaction", "ModelConfigView must expose redacted ModelAuthConfigView entries");
  }
  const authViewMatch = modelTypes.match(/pub struct ModelAuthConfigView\s*\{([\s\S]*?)\}/);
  if (!authViewMatch) {
    fail("settings-redaction", "Could not locate pub struct ModelAuthConfigView in model/types.rs");
  } else if (/\bpub\s+api_key\s*:/.test(authViewMatch[1])) {
    fail("settings-redaction", "ModelAuthConfigView must not expose raw api_key");
  }

  // DEC-05: Strict domain SQLite boundaries across tasks / workers / capabilities
  const tasksProd = stripTestModule(readText("crates/daily-desktop-runtime/src/tasks.rs"));
  for (const foreignTable of [
    "worker_threads",
    "worker_messages",
    "worker_outbox",
    "worker_requests",
    "worker_questions",
    "router_inbox",
    "capability_calls",
    "capability_focus",
    "capability_grants",
  ]) {
    if (tasksProd.includes(foreignTable)) {
      fail("sqlite-boundary", `tasks.rs must not reference foreign domain table ${foreignTable}`);
    }
  }
  const domainSqlFiles = [
    "crates/daily-desktop-runtime/src/capabilities.rs",
    ...walkRust("crates/daily-desktop-runtime/src/workers"),
  ];
  for (const rel of domainSqlFiles) {
    if (rel.endsWith("tests.rs")) continue;
    const prod = stripTestModule(readText(rel));
    if (/\.tasks\.(query|transaction)\s*\(/.test(prod) || /\bhandle_rpc\s*\(/.test(prod)) {
      fail("sqlite-boundary", `${rel} must not bypass TaskStore encapsulation via raw SQL or handle_rpc`);
    }
  }
  for (const rel of walkRust("crates/daily-desktop-runtime/src")) {
    if (rel.endsWith("tests.rs")) continue;
    const prod = stripTestModule(readText(rel));
    if (prod.includes("capability_grants")) {
      fail("sqlite-boundary", `${rel} must not reference retired capability_grants table`);
    }
  }

  // DEC-02, DEC-06: Retired commands and RPCs must not be re-registered
  const runtimeMod = readText("crates/daily-desktop-runtime/src/runtime/mod.rs");
  const cmdBlock = runtimeMod.match(/desktop_commands!\s*\{([\s\S]*?)^\}/m)?.[1] ?? "";
  for (const retiredCmd of [
    "get_app_snapshot",
    "plugin_rpc_result",
    "plugin_module",
    "plugin_media_register",
    "plugin_media_source",
  ]) {
    if (cmdBlock.includes(`"${retiredCmd}"`)) {
      fail("retired-surface", `DESKTOP_COMMANDS must not re-expose retired command "${retiredCmd}"`);
    }
  }
  if (/"terminal_[a-z0-9_]+"\s*=>/.test(cmdBlock)) {
    fail("retired-surface", "DESKTOP_COMMANDS must not duplicate terminal_* commands owned by TerminalWorker");
  }
  const rpcMod = readText("crates/daily-desktop-runtime/src/plugins/rpc/mod.rs");
  for (const retiredRpc of [
    "agent.run",
    "workers.register",
    "workers.send",
    "workers.thread",
    "media.pick",
    "media.relink",
    "media.relinkDirectory",
    "media.url",
  ]) {
    if (rpcMod.includes(`"${retiredRpc}"`)) {
      fail("retired-surface", `plugins/rpc/mod.rs must not re-expose retired RPC "${retiredRpc}"`);
    }
  }

  // DEC-08: Image RPC must use unified settings, never bespoke ~/.config/gpt-image-2-6/
  const imageRpc = stripTestModule(readText("crates/daily-desktop-runtime/src/plugins/rpc/image.rs"));
  for (const legacyImageTerm of ["gpt-image-2-6", "IMAGE26_CONFIG_DIR", "credentials.env"]) {
    if (imageRpc.includes(legacyImageTerm)) {
      fail("unified-settings", `plugins/rpc/image.rs must not use retired image config "${legacyImageTerm}"`);
    }
  }
}

checkCrateBoundaries();
checkRuntimeFoundation();
checkGpuiArchitecture();
checkCommandParity();
checkWitParity();
checkPluginSdkCoverage();
checkGovernanceRatchets();

if (errors.length > 0) {
  console.error("Architecture check failed:\n" + errors.map((e) => `  - ${e}`).join("\n"));
  process.exit(1);
}
console.log("Architecture checks passed (crate boundaries, layer acyclicity, GPUI hygiene, command/WIT/SDK parity, domain ratchets).");
