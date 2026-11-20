// End-to-end test using the real Electron host, bundled example plugin and a local model.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createServer } from "node:http";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { CDP, until } from "./fixtures/electron-cdp.mjs";

const repo = resolve(import.meta.dirname, "..");
const root = await mkdtemp(join(tmpdir(), "daily-router-"));
const workspace = join(root, "workspace");
await mkdir(workspace);
let routerCalls = 0;
const model = createServer(async (req, res) => {
  let raw = "";
  for await (const chunk of req) raw += chunk;
  const body = JSON.parse(raw);
  const router = body.tools?.some((t) => t.function.name === "find_workers");
  let delta = {
    content: router
      ? "Router received the worker result."
      : "The plot branches at the river.",
  };
  if (router && routerCalls++ < 4) {
    const step = routerCalls;
    if (step !== 4) {
      const name = step === 1 ? "find_workers" : "invoke_worker";
      const args =
        step === 1
          ? {}
          : step === 2
            ? {
                owner: "local.writer_lab",
                role: "plot",
                scope: "canvas",
                message: "Develop the river scene.",
              }
            : {
                owner: "daily.configured",
                role: "2",
                message: "Review the river scene.",
              };
      delta = {
        tool_calls: [
          {
            index: 0,
            id: "test" + step,
            type: "function",
            function: { name, arguments: JSON.stringify(args) },
          },
        ],
      };
    } else delta = { content: "Delegated to Plot writer." };
  }
  const finish_reason = delta.tool_calls ? "tool_calls" : "stop";
  if (body.stream) {
    res.writeHead(200, { "content-type": "text/event-stream" });
    res.end(
      "data: " +
        JSON.stringify({ choices: [{ delta, finish_reason }] }) +
        "\n\ndata: [DONE]\n\n",
    );
  } else {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ choices: [{ message: delta, finish_reason }] }));
  }
});
const listen = (server) =>
  new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
await listen(model);
const probe = createServer();
await listen(probe);
const port = probe.address().port;
await new Promise((resolve) => probe.close(resolve));
const electron = createRequire(repo + "/package.json")("electron");
const child = spawn(
  electron,
  [
    repo,
    "--remote-debugging-port=" + port,
    "--user-data-dir=" + root + "/profile",
  ],
  {
    cwd: repo,
    env: {
      ...process.env,
      DAILY_WORKSPACE: workspace,
      ELECTRON_RENDERER_URL: "",
      ELECTRON_RUN_AS_NODE: "",
    },
    stdio: ["ignore", "pipe", "pipe"],
  },
);
let log = "";
child.stdout.on("data", (d) => (log += d));
child.stderr.on("data", (d) => (log += d));
let page;
try {
  const tab = await until(async () =>
    (
      await (await fetch("http://127.0.0.1:" + port + "/json/list")).json()
    ).find((p) => p.type === "page" && p.url.includes("index.html")),
  );
  page = await CDP.connect(tab.webSocketDebuggerUrl);
  const invoke = (cmd, input = {}) =>
    page.eval(
      `window.dailyDesktop.invoke(${JSON.stringify(cmd)},{input:${JSON.stringify(input)}}).then(r=>{if(!r.ok)throw Error(r.error.message);return r.result})`,
    );
  await until(() => page.eval("Boolean(window.dailyDesktop)"));
  const provider = {
    id: "qa",
    name: "QA",
    providerKind: "open_ai_compatible",
    baseUrl: "http://127.0.0.1:" + model.address().port + "/v1",
    models: ["qa"],
    defaultModel: "qa",
    apiKey: "test",
  };
  await invoke("save_settings_file_content", {
    scope: "local",
    content: JSON.stringify({
      auth: { selectedAuthConfigId: "qa", configs: [provider] },
      model: { model: "qa" },
    }),
  });
  await invoke("update_agent_app", {
    id: 1,
    name: "Router",
    systemPrompt: "Route user requests.",
    model: "qa",
    authConfigId: "qa",
    temperature: 0,
  });
  await invoke("create_agent_app", {
    name: "Reviewer",
    systemPrompt: "Review the work.",
    model: "qa",
    authConfigId: "qa",
    temperature: 0,
  });
  await invoke("install_local_dev_plugin", {
    manifestPath: join(
      repo,
      "examples/local-writer-plugin/.daily-plugin/plugin.json",
    ),
  });
  await until(
    async () => (await invoke("worker_directory"))["local.writer_lab"]?.length,
  );
  await invoke("run_session_turn", {
    sessionId: 1,
    text: "Ask the plot writer about the river.",
    images: [],
  });
  const thread = await until(async () =>
    (await invoke("worker_threads")).find(
      (t) =>
        t.parent === 1 &&
        t.owner === "local.writer_lab" &&
        t.latest?.status === "completed",
    ),
  );
  await until(async () =>
    (await invoke("worker_threads")).some(
      (t) =>
        t.parent === 1 &&
        t.owner === "daily.configured" &&
        t.latest?.status === "completed",
    ),
  );
  const check = () =>
    invoke("worker_session", { owner: thread.owner, sessionId: thread.id });
  assert.match((await check()).session.entries.at(-1).content, /river/);
  await until(async () =>
    (await invoke("get_app_snapshot")).activeSession.turns.some((t) =>
      t.response.includes("Router received"),
    ),
  );
  const click = async (expression) => {
    await until(() =>
      page.eval(
        `(()=>{const el=${expression}; if(!el)return false;el.click();return true})()`,
      ),
    );
  };
  await click(
    'Array.from(document.querySelectorAll(".worker-folder summary")).find(el=>el.innerText.includes("Writer Lab"))',
  );
  await click(
    'Array.from(document.querySelectorAll(".worker-folder button")).find(el=>el.innerText.includes("Plot writer"))',
  );
  await until(() =>
    page.eval(
      'document.querySelector(".worker-chat")?.innerText.includes("river")',
    ),
  );
  await page.eval('document.querySelector(".worker-chat textarea").focus()');
  await page.call("Input.insertText", { text: "Continue the river scene." });
  await click(
    'document.querySelector(".worker-chat .composer-send:not(:disabled)")',
  );
  await until(
    async () =>
      (await check()).session.entries.length === 4 &&
      (await check()).session.entries.at(-1).content.includes("river"),
  );
  await click("document.querySelector('button[title=\"Writer Lab\"]')");
  await click('document.querySelector(".plugin-worker-panel button")');
  await page.eval(
    `const el=document.querySelector(".plugin-worker-panel > select");el.value=${JSON.stringify(thread.id)};el.dispatchEvent(new Event("change",{bubbles:true}))`,
  );
  await until(() =>
    page.eval(
      'document.querySelector(".plugin-worker-panel")?.innerText.includes("Continue the river scene.")',
    ),
  );
  await page.eval(
    'document.querySelector(".plugin-worker-panel textarea").focus()',
  );
  await page.call("Input.insertText", { text: "Now change the ending." });
  await click(
    'document.querySelector(".plugin-worker-panel .composer-send:not(:disabled)")',
  );
  await until(
    async () =>
      (await check()).session.entries.length === 6 &&
      (await check()).session.entries.at(-1).content.includes("river"),
  );
  const deliveries = async () =>
    (await invoke("get_app_snapshot")).activeSession.turns.filter(
      (turn) => turn.workerEvent != null && turn.status === "completed",
    );
  await until(async () => (await deliveries()).length === 4);
  const received = (await deliveries()).map((turn) => turn.workerEvent);
  assert.equal(new Set(received).size, 4);
  await page.call("Page.reload");
  await until(async () => (await check()).session.entries.length === 6);
  assert.deepEqual(
    (await deliveries()).map((turn) => turn.workerEvent),
    received,
  );
  const screenshot = await page.call("Page.captureScreenshot");
  await writeFile(
    root + "/conversation.png",
    Buffer.from(screenshot.data, "base64"),
  );
  console.log(
    "Worker discovery, background execution, router delivery and both conversation inputs passed.",
    root,
  );
} catch (e) {
  console.error(
    e,
    "Router requests",
    routerCalls,
    await page?.eval("document.body.innerText").catch(() => ""),
    log.slice(-2000),
  );
  process.exitCode = 1;
} finally {
  page?.ws.close();
  child.kill("SIGKILL");
  model.closeAllConnections();
  model.close();
}
