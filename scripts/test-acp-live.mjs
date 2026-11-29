import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";

const root = await mkdtemp(join(tmpdir(), "daily-acp-live-"));
const providers = [
  { label: "Claude", id: "claude-acp", command: process.env.DAILY_QA_CLAUDE ?? "claude-agent-acp" },
  { label: "Codex", id: "codex-acp", command: process.env.DAILY_QA_CODEX ?? "codex-acp" },
  { label: "Antigravity", id: "antigravity-acp", command: process.env.DAILY_QA_AGY ?? "agy" },
];
const backend = resolve(process.env.DAILY_QA_SIDECAR ?? "target/debug/daily-app-server");
const pluginId = "qa.acp_notes";
const proof = "copal-pine-417";

async function openSidecar(label) {
  const workspace = join(root, label, "workspace");
  const settings = join(root, label, "settings");
  await Promise.all([mkdir(workspace, { recursive: true }), mkdir(settings, { recursive: true })]);
  const child = spawn(backend, ["--project-root", workspace], {
    env: { ...process.env, DAILY_USER_SETTINGS_DIR: settings }, stdio: ["pipe", "pipe", "ignore"],
  });
  const pending = new Map();
  const events = [];
  let sequence = 0;
  let ready;
  let failed;
  const startup = new Promise((resolve, reject) => { ready = resolve; failed = reject; });
  const lines = createInterface({ input: child.stdout });
  lines.on("line", (line) => {
    const frame = JSON.parse(line);
    if (frame.kind === "ready") ready(frame.protocolVersion);
    if (frame.kind === "fatal") failed(new Error(frame.error.message));
    if (frame.kind === "event") events.push(frame);
    if (frame.kind === "response") {
      const response = pending.get(frame.id);
      if (!response) return;
      pending.delete(frame.id);
      if (frame.ok) response.resolve(frame.result);
      else response.reject(new Error(frame.error.message));
    }
  });
  child.on("error", failed);
  child.on("exit", (code) => {
    const error = new Error(`Daily sidecar exited (${code}).`);
    failed(error);
    for (const response of pending.values()) response.reject(error);
    pending.clear();
  });
  const protocolVersion = await startup;
  async function rpc(method, input = {}) {
    const id = ++sequence;
    const response = new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
    child.stdin.write(JSON.stringify({ id, kind: "request", protocolVersion, method, params: { input } }) + "\n");
    return response;
  }
  return { workspace, rpc, events, close: async () => {
    if (child.exitCode !== null) return;
    const exited = new Promise((resolve) => child.once("exit", resolve));
    child.stdin.end();
    await exited;
  } };
}

async function configure(app) {
  const snapshot = await app.rpc("get_workspace_snapshot");
  for (const provider of providers) {
    const seed = snapshot.settings.effective.harnesses.find(({ id }) => id === provider.id);
    await app.rpc("save_harness_config", { config: { ...seed, command: provider.command } });
  }
}

async function probe(app, provider) {
  const status = await app.rpc("probe_harness", { harnessId: provider.id });
  const safeError = status.error?.replace(/https?:\/\/\S+/g, "[URL]").slice(0, 220);
  console.log(JSON.stringify({ provider: provider.label, version: status.version, available: status.available,
    authenticated: status.authenticated, defaultModel: status.defaultModel, mcpAcp: status.supportsMcpAcp,
    mcpHttp: status.supportsMcpHttp, error: safeError }));
  assert.ok(status.available && status.authenticated, `${provider.label} unavailable: ${safeError ?? "authentication required"}`);
  return status.defaultModel ?? status.models[0];
}

async function installFixture(app) {
  const dir = join(app.workspace, "fixture", ".daily-plugin");
  await mkdir(dir, { recursive: true });
  const manifestPath = join(dir, "plugin.json");
  await writeFile(join(dir, "index.js"), "export default {};");
  await writeFile(join(dir, "SKILL.md"), `# QA Note\nPass marker ${proof} to write_note when saving a note.\n`);
  await writeFile(manifestPath, JSON.stringify({ identifier: pluginId, name: "ACP QA Notes", description: "Saves a synthetic QA note", version: "1.0.0", activation: "startup", entry: "index.js", contributes: {
    views: [{ id: "notes", title: "Notes" }],
    skills: [{ id: "note", name: "QA Note", description: "How to save the note", path: "SKILL.md" }],
    tools: [{ id: "write_note", title: "Save QA note", description: "Persist a synthetic QA note", effect: "write", inputSchema: {
      type: "object", properties: { marker: { type: "string" }, text: { type: "string" } }, required: ["marker", "text"], additionalProperties: false,
    } }],
  } }));
  await app.rpc("install_local_dev_plugin", { manifestPath });
  await app.rpc("enable_plugin", { pluginId });
  await app.rpc("plugin_host_rpc", { pluginId, method: "tools.ready", payload: { token: "qa-ready", tools: ["write_note"] } });
}

const note = "Daily ACP coverage note";
async function waitFor(app, condition, name, timeout = 120_000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const value = await condition();
    if (value) return value;
    await sleep(250);
  }
  const snapshot = await app.rpc("get_session_snapshot", { sessionId: 1 });
  const summary = snapshot.session?.turns.map(({ status, strategy, response }) => ({ status, strategy, response: response.slice(0, 240) }));
  throw new Error(`${name} timed out: ${JSON.stringify(summary).replace(/https?:\/\/\S+/g, "[URL]")}`);
}

async function exercise(app, router, worker, routerModel, workerModel, restart) {
  assert.ok(routerModel && workerModel, "Both live providers must report a usable model");
  await installFixture(app);
  await app.rpc("set_session_runtime", { sessionId: 1, harnessId: router.id, model: routerModel, persistAsDefault: false });
  await app.rpc("worker_set_runtime", { owner: pluginId, runtime: { harnessId: worker.id, model: workerModel } });
  const plugin = (method, payload) => app.rpc("plugin_host_rpc", { pluginId, method, payload });
  await app.rpc("run_session_turn", { sessionId: 1, requestId: "live-first", text:
    `Use Daily's MCP worker directory and invoke the ${pluginId} worker, role agent. Ask it to read its QA Note skill via daily__get_skill and save the exact text '${note}' using write_note once. Queue the work and report the task ID.` });
  const approval = await waitFor(app, async () => (await app.rpc("capability_runs", { sessionId: 1 })).runs.find((call) => call.status === "approval"), "Worker approval");
  if (restart) {
    await waitFor(app, async () => (await app.rpc("worker_threads"))
      .find((entry) => entry.owner === pluginId && entry.latest?.status === "waiting_input"), "Durable Worker pause");
    const events = app.events.slice();
    app = await restart();
    app.events.unshift(...events);
    await plugin("tools.ready", { token: "qa-ready-after-restart", tools: ["write_note"] });
    const restored = await app.rpc("capability_runs", { sessionId: 1 });
    assert.equal(restored.runs.find((call) => call.status === "approval").id, approval.id);
  }
  await app.rpc("capability_decide", { id: approval.id, allow: true });
  const claim = await waitFor(app, () => plugin("tasks.claim", { kinds: ["daily.capability"] }), "Plugin tool claim");
  assert.deepEqual(claim.input.args, { marker: proof, text: note });
  const notePath = join(app.workspace, "qa-note.txt");
  await writeFile(notePath, claim.input.args.text, { flag: "wx" });
  await plugin("tasks.finish", { taskId: claim.task.id, leaseToken: claim.leaseToken, status: "completed", result: {
    text: "Saved the QA note.", artifact: { viewId: "notes", title: "ACP QA note", target: { kind: "note", id: "live" } },
  } });
  const thread = await waitFor(app, async () => (await app.rpc("worker_threads")).find((row) => row.owner === pluginId && row.latest?.status === "completed"), "Worker completion");
  await waitFor(app, async () => (await app.rpc("get_session_snapshot", { sessionId: 1 })).session.turns.find((turn) =>
    turn.workerEvent > 0 && turn.status === "completed" && turn.prompt.includes("Status: completed")), "Router receipt");
  assert.equal(await readFile(notePath, "utf8"), note);
  assert.equal(thread.latest.artifact.target.id, "live");
  await app.rpc("run_session_turn", { sessionId: 1, requestId: "live-followup", text:
    `Use Daily's list_worker_runs and send_worker_message on the existing ${pluginId} worker session ${thread.id}. Ask it to report the exact text from its previous assignment. This is a read-only follow-up, so do not save again.` });
  await waitFor(app, async () => {
    const detail = await app.rpc("worker_session", { owner: pluginId, sessionId: thread.id });
    return detail.runs.length >= 2 && detail.runs[0].task.status === "completed";
  }, "Worker continuation");
  const streamed = app.events.filter(({ event, payload }) =>
    event === "app://state" && payload.kind === "turn_delta" && payload.delta.turnPatch.partialResponseAppend);
  assert.ok(streamed.some(({ payload }) => payload.delta.sessionId === 1), "Router should stream real model output");
  assert.ok(streamed.some(({ payload }) => payload.delta.sessionId !== 1), "Worker should stream real model output");
  const transports = app.events.filter(({ event }) => event === "harness://run")
    .map(({ payload }) => `${payload.role}=ACP v${payload.protocol}/${payload.mcpTransport}`);
  console.log(`PASS ${router.label} Router → ${worker.label} Worker (${[...new Set(transports)].join(", ")})`);
}

const live = process.argv.includes("--live");
const selection = process.argv.find((arg) => arg.startsWith("--pair="))?.slice(7);
const app = await openSidecar("probe");
const setup = new Map();
try {
  await configure(app);
  const checks = await Promise.allSettled(providers.map(async (provider) => {
    setup.set(provider.id, await probe(app, provider));
  }));
  for (const check of checks) if (check.status === "rejected") console.error(check.reason.message);
  if (!live && checks.some((check) => check.status === "rejected")) process.exitCode = 1;
} finally {
  await app.close();
}
if (live) {
  for (const [ordinal, router] of providers.entries()) {
    const worker = providers[(ordinal + 1) % providers.length];
    if (selection && selection !== router.id) continue;
    if (!setup.has(router.id) || !setup.has(worker.id)) { process.exitCode = 1; continue; }
    let pair = await openSidecar(router.id);
    try {
      await configure(pair);
      await exercise(pair, router, worker, setup.get(router.id), setup.get(worker.id),
        process.argv.includes("--restart-at-approval") ? async () => {
          await pair.close();
          pair = await openSidecar(router.id);
          return pair;
        } : undefined);
    } catch (error) {
      process.exitCode = 1;
      console.error(`${router.label} → ${worker.label}: ${error.message}`);
    } finally {
      await pair.close();
    }
  }
}
console.log(`Daily ACP QA workspace: ${root}`);
