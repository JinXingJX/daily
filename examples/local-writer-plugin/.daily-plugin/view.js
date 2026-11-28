let sdk;
export default {
  async activate(host) {
    sdk = host;
    await host.workers.register([{ id: "plot", name: "Plot writer", description: "Develop branching plot directions", targets: [{ id: "canvas", title: "Branch Canvas" }] }]);
    return host.workers.handle(async (context, message) => {
      const reply = await context.call("reply", "agent.task.start", {
        sessionId: message.sessionId, streamId: context.task.id, systemPrompt: "Help the author develop branching plots.",
        userPrompt: message.message,
      });
      return { status: "completed", result: reply.text };
    });
  },
  views: {
    "writer-lab.canvas": { mount(root, view) {
  let draft = "";
  let busy = false;
  let output = "Open this canvas from the Daily sidebar.";

  root.innerHTML = `
    <main class="shell">
      <aside class="rail pw-shell">
        <div class="kicker pw-band-lilac">Writer Lab</div>
        <h1>Branch Canvas</h1>
        <button id="save" class="pw-raised">Save Draft</button>
        <button id="agent" class="pw-dyed">Develop Plot</button>
      </aside>
      <section class="canvas pw-shell">
        <div class="branch pw-paper">
          <span class="pw-band-lilac">Worldview</span>
          <strong>Generate setting, rules, factions, and central conflict.</strong>
        </div>
        <div class="branch alt pw-paper">
          <span class="pw-band-olive">Storyline</span>
          <strong>Expand branches, compare choices, then turn one branch into chapters.</strong>
        </div>
        <div class="branch pw-paper">
          <span class="pw-band-mustard">Sample</span>
          <strong>Draft the first scene and revise it through the host bridge.</strong>
        </div>
      </section>
      <section class="editor pw-shell">
        <textarea id="draft" class="pw-well" aria-label="Story idea" placeholder="Describe the story you want to build..."></textarea>
        <pre id="output" class="pw-paper" role="status" aria-live="polite"></pre>
      </section>
    </main>
    <style>
      * { box-sizing: border-box; }
      :host { color: var(--pw-ink); background: var(--pw-shell); font: 14px/1.6 var(--pw-font-sans); }
      .shell { display: grid; grid-template-columns: 220px minmax(0,1fr) 340px; gap: 14px; padding: 14px; height: 100cqh; overflow: hidden; background: var(--pw-shell); }
      .rail { padding: 20px 16px; display: flex; flex-direction: column; }
      .kicker { display: inline-block; align-self: flex-start; padding: 3px 9px; font: 700 10px/1.4 var(--pw-font-mono); letter-spacing: 0.12em; text-transform: uppercase; }
      h1 { margin: 10px 0 22px; font: 700 22px/1.3 var(--pw-font-sans); color: var(--pw-ink); }
      button { display: flex; align-items: center; justify-content: center; width: 100%; min-height: 36px; margin: 6px 0; border: 0; border-radius: var(--pw-radius-pill); padding: 6px 14px; cursor: pointer; font: 600 13px/20px var(--pw-font-sans); }
      :focus-visible{outline:0;box-shadow:var(--pw-shadow-focus)}
      .canvas { padding: 20px; overflow: auto; display: flex; flex-direction: column; gap: 14px; }
      .branch { padding: 14px; }
      .branch span { display: inline-block; padding: 2px 8px; font: 700 10px/1.4 var(--pw-font-mono); letter-spacing: 0.1em; text-transform: uppercase; }
      .branch strong { display: block; margin-top: 8px; font-weight: 600; line-height: 1.5; color: var(--pw-paper-ink); }
      .editor { display: grid; min-height:0; grid-template-rows: minmax(160px,1fr) minmax(160px,1fr); gap: 12px; padding: 14px; }
      textarea { width: 100%; min-width:0; height:100%; resize:none; border:0; border-radius: var(--pw-radius-control); padding:16px; font:400 14px/1.6 var(--pw-font-sans); }
      pre { margin:0; overflow:auto; white-space:pre-wrap; overflow-wrap:anywhere; padding:16px; color:var(--pw-paper-ink); font:400 14.5px/1.65 var(--pw-font-sans); }
      @container daily-view (max-width:900px) { .shell { grid-template-columns:200px minmax(0,1fr); }.canvas{display:none} }
      @container daily-view (max-width:530px) { .shell { grid-template-columns:1fr;grid-template-rows:auto minmax(0,1fr); }.rail{padding:14px}h1{font-size:20px;margin:6px 0 12px}.rail button{display:inline-flex;width:auto;margin:0 4px 0 0} }
    </style>
  `;

  const draftEl = root.querySelector("#draft");
  const outputEl = root.querySelector("#output");

  function render() {
    draftEl.value = draft;
    outputEl.textContent = output;
    root.querySelectorAll("button").forEach(button => { button.disabled = busy || (button.id !== "save" && !draft.trim()); });
  }

  async function boot() {
    try {
      draft = (await sdk.storage.get("draft")) || "";
      output = "Use Develop Plot to open the plugin agent.";
    } catch (error) {
      output = error.message;
    }
    render();
  }

  draftEl.addEventListener("input", function () {
    draft = draftEl.value;
    void sdk.host.setDirty(true);
    render();
  });

  root.querySelector("#save").addEventListener("click", async function () {
    try {
      await sdk.storage.set("draft", draft);
      await sdk.host.setDirty(false);
      output = "Draft saved to plugin-private project storage.";
    } catch (error) {
      output = error.message;
    }
    render();
  });

  root.querySelector("#agent").addEventListener("click", async function () {
    if (busy || !draft.trim()) return;
    busy = true;
    output = "Opening the plugin agent…";
    render();
    try {
      await view.openConversation({ kind: "canvas", id: "branch-canvas" }, draft);
      output = "Continue in the Plugin agents tab.";
    } catch (error) {
      output = error.message;
    }
    busy = false;
    render();
  });

  boot();
    return () => root.replaceChildren();
    } },
  },
};
