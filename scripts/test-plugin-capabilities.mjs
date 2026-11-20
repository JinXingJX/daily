import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { CDP, until } from "./fixtures/electron-cdp.mjs";

const repo = resolve(import.meta.dirname, "..");
const root = await mkdtemp(join(tmpdir(), "daily-capabilities-"));
const workspace = join(root, "workspace");
await mkdir(workspace);
const [journal, writer, studio, timeline] = ["local.daily_journal", "daily.writer", "daily.short_drama", "daily.trading_timeline"];
let step = 0;
let scenario;
let modelError;
const named = (tools, suffix) => {
  const definition = tools.find(item => item.function.name.endsWith(suffix));
  assert.ok(definition, `Missing tool ${suffix}`);
  return definition.function.name;
};
function tool(tools, suffix, args) {
  const name = named(tools, suffix);
  return { tool_calls: [{ index: 0, id: `call-${step}`, type: "function", function: { name, arguments: JSON.stringify(args) } }] };
}
const model = createServer(async (req, res) => {
  try {
    let buffer = "";
    for await (const chunk of req) buffer += chunk;
    const { messages, tools = [] } = JSON.parse(buffer);
    const delta = scenario({ messages, tools, step: step++ });
    const finish_reason = delta.tool_calls ? "tool_calls" : "stop";
    res.writeHead(200, { "content-type": "text/event-stream" });
    res.end("data: " + JSON.stringify({ choices: [{ delta, finish_reason }] }) + "\n\ndata: [DONE]\n\n");
  } catch (e) {
    modelError = e;
    res.writeHead(500).end("Test fixture rejected the model request.");
  }
});

function listen(server) {
  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
}
await listen(model);
const probe = createServer();
await listen(probe);
const port = probe.address().port;
await new Promise(resolve => probe.close(resolve));
const electron = createRequire(join(repo, "package.json"))("electron");
const child = spawn(electron, [repo, `--remote-debugging-port=${port}`, `--user-data-dir=${root}/profile`], {
  env: { ...process.env, DAILY_WORKSPACE: workspace, ELECTRON_RENDERER_URL: "", ELECTRON_RUN_AS_NODE: "" },
  cwd: repo, stdio: ["ignore", "pipe", "pipe"],
});
let log = "";
child.stdout.on("data", chunk => { log += chunk; });
child.stderr.on("data", chunk => { log += chunk; });
let page;

try {
  const tab = await until(async () => (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json())
    .find(tab => tab.type === "page" && tab.url.includes("index.html")));
  page = await CDP.connect(tab.webSocketDebuggerUrl);
  const invoke = (command, input = {}) => page.eval(
    `window.dailyDesktop.invoke(${JSON.stringify(command)},{input:${JSON.stringify(input)}}).then(r=>{if(!r.ok)throw Error(r.error.message);return r.result})`,
  );
  const click = async expression => until(() => page.eval(`(()=>{const node=${expression};if(!node)return false;node.click();return true})()`));
  const rpc = (pluginId, method, payload) => invoke("plugin_host_rpc", { pluginId, method, payload });
  const save = async (pluginId, path, content) => {
    await rpc(pluginId, "plugin.files.ensureDir", { path: path.slice(0, path.lastIndexOf("/")) });
    await rpc(pluginId, "plugin.files.writeText", { path, content });
  };
  const provider = {
    id: "test", name: "Test", providerKind: "open_ai_compatible",
    baseUrl: `http://127.0.0.1:${model.address().port}/v1`,
    models: ["test"], defaultModel: "test", apiKey: "test",
  };
  await invoke("save_settings_file_content", {
    scope: "local", content: JSON.stringify({ auth: { selectedAuthConfigId: "test", configs: [provider] }, model: { model: "test" } }),
  });
  await invoke("update_agent_app", { id: 1, name: "Daily", systemPrompt: "Help with the workspace.", model: "test", authConfigId: "test", temperature: 0 });

  // Seed the timeline before activating it, so the scheduled scanner stays idle during this test.
  await mkdir(join(workspace, ".daily"), { recursive: true });
  const names = ["daily-journal-plugin", "daily-writer-plugin", "daily-short-drama-plugin", "trading-timeline-plugin"];
  const manifests = names.map(name => resolve(repo, "..", name, ".daily-plugin", "plugin.json"));
  for (const manifestPath of manifests.slice(0, 3)) await invoke("install_local_dev_plugin", { manifestPath });

  const book = "writer-fixture", chapter = "chapter-fixture", film = "film-fixture", scene = "scene-fixture";
  const now = Date.now();
  await save(writer, `projects/${book}/project.json`, JSON.stringify({
    schemaVersion: 3, id: book, title: "The Paper Key", outline: "The brass key opens the river gate.",
    volumes: [{ id: "volume-1", title: "Part One", rank: 0 }],
    chapters: [{ id: chapter, volumeId: "volume-1", title: "The River Gate", rank: 0 }],
  }));
  await save(writer, `projects/${book}/chapters/${chapter}.md`, "At the river gate, Lin found a brass key.");
  const project = {
    schemaVersion: 1, id: film, title: "River Scene", revision: 0, updatedAt: now, format: "shortfilm", aspect: "16:9", style: "实景",
    brief: "Resolve the river scene.", budget: null, assets: [], segments: [], takes: [], selections: {}, issues: [], subtitles: [], proposals: [],
    episodes: [{ id: "episode-fixture", title: "Opening", scenes: [{ id: scene, title: "River", script: "Lin enters.", staging: "", light: "", shots: [] }] }],
  };
  const projectPath = `projects/${film}/project.json`;
  await save(studio, projectPath, JSON.stringify(project));
  await rpc(studio, "storage.set", { key: `studio.project.${film}`, value: { id: film, title: project.title, path: projectPath, revision: 0, updatedAt: now } });
  const pluginStorage = join(workspace, ".daily", "plugin-storage");
  await mkdir(pluginStorage, { recursive: true });
  await writeFile(join(pluginStorage, timeline + ".json"), JSON.stringify({ "timeline.state.v1": {
    version: 3, nextDiscoveryAt: now + 86_400_000, settings: { sources: [] },
    events: [{ id: "event-test", title: "Synthetic report", scheduledAt: new Date(now + 86_400_000).toISOString(),
      updatedAt: now, status: "scheduled", sourceUrls: ["https://example.invalid/report"] }],
  } }));
  await invoke("install_local_dev_plugin", { manifestPath: manifests[3] });

  const target = (pluginId, kind, id) => ({ pluginId, kind, id });
  const ask = async (text, next, extra = {}) => {
    step = 0;
    scenario = next;
    await invoke("run_session_turn", { sessionId: 1, text, images: [], ...extra });
  };
  const done = reply => until(async () => {
    if (modelError) throw modelError;
    const turn = (await invoke("get_app_snapshot")).activeSession.turns.at(-1);
    if (turn.status === "failed") throw Error(turn.response);
    return turn.status === "completed" && turn.response.includes(reply);
  });
  const runs = () => invoke("capability_runs", { sessionId: 1 });
  const checks = messages => messages.filter(message => message.role === "tool").map(message => message.content).join("\n");

  await ask("帮我写日记吧：我今天要做一件大事", ({ tools, messages, step }) => {
    if (step === 0) return tool(tools, "create_entry", { title: "今天，我要做一件大事", body: "今天有一件大事。\n\n晚上回来补记。" });
    assert.match(checks(messages), /entryId/);
    return { content: "日记已保存。" };
  }, { promptId: `${journal}/write` });
  await done("日记已保存。");
  const journalRun = (await runs()).runs[0];
  assert.equal(journalRun.artifact.target.kind, "entry");
  await click("Array.from(document.querySelectorAll('button')).find(el => el.innerText.includes('今天，我要做一件大事'))");
  await until(() => page.eval(`document.querySelector('[data-plugin-view="${journal}:journal.main"]')?.shadowRoot?.querySelector('textarea')?.value.includes('晚上回来补记')`));
  await click(`Array.from(document.querySelector('[data-plugin-view="${journal}:journal.main"]').shadowRoot.querySelectorAll('button')).find(el => /Chat about this entry|与助手聊这篇日记/.test(el.ariaLabel ?? ""))`);

  const chapterTarget = target(writer, "chapter", `${book}/${chapter}`);
  await ask("请分配一个子 Agent 审查这一章，并保存修订提案。", ({ tools, messages, step }) => {
    if (step === 0) return tool(tools, "agent_create", {
      id: "reviewer", name: "Clause reviewer", instructions: "Review the supplied chapter and propose a minimal revision.",
      tools: ["plugin.daily.writer.read_chapter", "plugin.daily.writer.create_proposal"], objectScope: [chapterTarget],
    });
    if (step === 1) return tool(tools, "subagent_reviewer", { task: "Review this chapter." });
    if (step === 2) {
      assert.equal(tools.length, 2);
      return tool(tools, "read_chapter", { target: target(writer, "chapter", `${book}/forbidden`) });
    }
    if (step === 3) {
      assert.match(checks(messages), /outside the delegated tool scope/);
      return tool(tools, "read_chapter", { target: chapterTarget });
    }
    if (step === 4) {
      const chapter = JSON.parse(messages.findLast(message => message.role === "tool").content);
      assert.match(chapter.text, /brass key/);
      return tool(tools, "create_proposal", { target: chapterTarget, revision: chapter.revision,
        title: "Foreshadowing revision", summary: "Connect the key to the gate.", text: "At the river gate, Lin recognized the brass key." });
    }
    if (step === 5) {
      assert.match(checks(messages), /proposalId/);
      return { content: "The proposal was saved." };
    }
    assert.match(checks(messages), /The proposal was saved/);
    return { content: "审稿提案已保存。" };
  }, { promptId: `${writer}/review` });
  const approval = await until(async () => {
    if (modelError) throw modelError;
    return (await runs()).runs.find(run => run.status === "approval");
  });
  assert.deepEqual(approval.target, chapterTarget);
  assert.equal(approval.taskId, null);
  await page.call("Page.reload");
  await click("Array.from(document.querySelectorAll('button')).find(el => /Allow for this task|允许本次任务/.test(el.innerText))");
  await done("审稿提案已保存。");
  const writerResult = (await runs()).runs.find(run => run.pluginId === writer);
  assert.equal(writerResult.artifact.target.kind, "proposal");
  assert.match(await readFile(join(workspace, ".daily/plugin-files", writer, "projects", book, "proposals.json"), "utf8"), /Foreshadowing revision/);

  await ask("给短剧的河边场景保存剧本提案。", ({ tools, messages, step }) => {
    if (step === 0) return tool(tools, "short_drama_create_proposal", {
      target: target(studio, "scene", `${film}/${scene}`), revision: 0, kind: "script",
      script: "Lin stops by the river and looks back.",
    });
    assert.match(checks(messages), /shortdrama.workbench/);
    return { content: "短剧提案已保存。" };
  });
  await done("短剧提案已保存。");
  assert.equal((await runs()).runs.find(run => run.pluginId === studio).artifact.target.kind, "proposal");

  await ask("把已知证据保存为事件核查。", ({ tools, messages, step }) => {
    if (step === 0) return tool(tools, "read_event", { target: target(timeline, "event", "event-test") });
    if (step === 1) {
      const event = JSON.parse(messages.findLast(message => message.role === "tool").content);
      return tool(tools, "save_analysis", { target: target(timeline, "event", "event-test"), revision: event.revision,
        summary: "The synthetic report is scheduled.", marketReaction: "No observed reaction.", verdict: "neutral", confidence: 60,
        evidence: [{ title: "Test report", url: "https://example.invalid/report" }],
      });
    }
    assert.match(checks(messages), /timeline.dashboard/);
    return { content: "事件分析已保存。" };
  });
  await done("事件分析已保存。");
  assert.equal((await runs()).runs.find(run => run.pluginId === timeline).artifact.target.id, "event-test");
  const currentHead = (await rpc(studio, "storage.get", { key: `studio.project.${film}` })).value;
  const currentProject = JSON.parse((await rpc(studio, "plugin.files.readText", { path: currentHead.path })).content);
  await save(studio, currentHead.path, JSON.stringify({ ...currentProject, model: { authConfigId: "test-missing", model: "missing" } }));
  await ask("启动短剧自动制片。", ({ tools, messages, step }) => {
    if (step === 0) return tool(tools, "start_production", { target: target(studio, "project", film) });
    assert.match(checks(messages), /"status":"queued"/);
    return { content: "已启动后台制片。" };
  });
  await done("已启动后台制片。");
  const waiting = await until(async () => (await runs()).runs.find(run => run.pluginId === studio && run.status === "waiting_input"));
  assert.equal(waiting.result.reason, "configuration");
  assert.equal(waiting.workbench.target.id, film);
  console.log("Passed: four plugin capability flows, object navigation, scoped delegation and approval.", root);
} catch (error) {
  console.error(error, modelError, "model step", step, log.slice(-3000));
  process.exitCode = 1;
} finally {
  page?.ws.close();
  child.kill();
  model.closeAllConnections();
  model.close();
}
