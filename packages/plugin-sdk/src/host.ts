// The runtime half of the SDK: builds the host API object a plugin receives in `activate`.
// The Daily renderer calls it with a transport that forwards to the Rust host; plugin tests can
// pass a fake transport. The typed view of the object is `DailyPluginApi` in `index.ts`.
import type {
  AgentSession,
  AgentSessionEntry,
  AgentSessionSummary,
  AgentTaskResponse,
  BoardDocument,
  BoardListResponse,
  DailyPluginApi,
  HostContext,
  HostListEntry,
  ImageGenerateResponse,
  ImageStatusResponse,
  MediaReference,
  ModelInvokeResponse,
  ModelListResponse,
  NetworkFetchResponse,
} from "./index";
import type { PluginRpcMethod } from "./methods.generated";
import { runTaskHandlers, type TaskClaim, type TaskSnapshot } from "./tasks";
import type { WorkerHandler, WorkerMessage } from "./workers";

/** How the API object reaches its host. */
export type PluginHostTransport = {
  /** Sends one plugin RPC; rejects with an Error whose `code` is the host's error code. */
  request(method: string, payload: unknown): Promise<unknown>;
  /** Subscribes to a host event; returns an unsubscribe function. */
  on(event: string, listener: (payload: unknown) => void): () => void;
  /** Tells the host whether the plugin holds unsaved changes. */
  setDirty(dirty: boolean): void;
};

export function createPluginHost(pluginId: string, transport: PluginHostTransport): DailyPluginApi {
  const rpc = <T>(method: PluginRpcMethod, payload?: unknown): Promise<T> =>
    transport.request(method, payload === undefined ? {} : payload) as Promise<T>;

  const on: DailyPluginApi["on"] = ((event: string, listener: (payload: unknown) => void) =>
    transport.on(event, listener)) as DailyPluginApi["on"];

  const api: DailyPluginApi = {
    pluginId,
    tools: {
      ready: (token, tools) => rpc<void>("tools.ready", { token, tools }),
    },
    workers: {
      handle: (fn: WorkerHandler): (() => void) =>
        runTaskHandlers(
          { "daily.worker.message": (ctx) => fn(ctx, ctx.input as WorkerMessage) },
          console.error,
          api,
        ),
      register: (roles) => rpc<void>("workers.register", roles),
      thread: (role, scope) => rpc<string>("workers.thread", { role, scope }),
      send: (input) => rpc<{ sessionId: string; task: TaskSnapshot }>("workers.send", input),
    },
    media: {
      pick: (options) => rpc<{ items: MediaReference[] }>("media.pick", options ?? {}),
      list: () => rpc<{ items: MediaReference[] }>("media.list"),
      get: (id) => rpc<MediaReference>("media.get", { id }),
      url: (id) => rpc<{ url: string }>("media.url", { id }),
      relink: (id) => rpc<{ items: MediaReference[] }>("media.relink", { id }),
      relinkDirectory: () =>
        rpc<{ linked: MediaReference[]; missing: string[] }>("media.relinkDirectory"),
      registerPluginFile: (path) => rpc<MediaReference>("media.registerPluginFile", { path }),
      registerWorkspaceFile: (path) => rpc<MediaReference>("media.registerWorkspaceFile", { path }),
      readText: (id) =>
        rpc<{ content: string }>("media.readText", { id }).then((r) => r.content),
      prepareImage: (id) => rpc<{ path: string }>("media.prepareImage", { id }),
      copyToWorkspace: (id, to) => rpc<{ bytes: number }>("media.copyToWorkspace", { id, to }),
      remove: (id) => rpc<unknown>("media.remove", { id }),
    },
    request: (method, payload) => rpc<unknown>(method, payload),
    on,
    host: {
      getContext: () => rpc<HostContext>("host.getContext", {}),
      setDirty: (dirty) => {
        transport.setDirty(dirty);
        return Promise.resolve({});
      },
    },
    board: {
      list: () => rpc<BoardListResponse>("board.list", {}),
      read: (id) => rpc<BoardDocument>("board.read", id === undefined ? {} : { id }),
      propose: (payload) => rpc<BoardDocument>("board.propose", payload),
    },
    storage: {
      get: (key) => rpc<{ value: unknown }>("storage.get", { key }).then((result) => result.value),
      set: (key, value) => rpc<unknown>("storage.set", { key, value }),
      compareAndSet: (key, expected, value) =>
        rpc<{ swapped: boolean }>("storage.compareAndSwap", { key, expected, value }).then(
          (result) => result.swapped,
        ),
      compareAndRemove: (key, expected) =>
        rpc<{ swapped: boolean }>("storage.compareAndSwap", {
          key,
          expected,
          remove: true,
        }).then((result) => result.swapped),
      remove: (key) => rpc<unknown>("storage.remove", { key }),
      list: () => rpc<Record<string, unknown>>("storage.list", {}),
    },
    files: {
      readText: (path) =>
        rpc<{ content: string }>("plugin.files.readText", { path }).then((result) => result.content),
      readOptionalText: (path) =>
        rpc<{ content: string | null }>("plugin.files.readText", {
          path,
          allowMissing: true,
        }).then((result) => result.content),
      writeText: (path, content) => rpc<unknown>("plugin.files.writeText", { path, content }),
      readBase64: (path) =>
        rpc<{ base64: string }>("plugin.files.readBase64", { path }).then((result) => result.base64),
      writeBase64: (path, base64) => rpc<unknown>("plugin.files.writeBase64", { path, base64 }),
      remove: (path) => rpc<unknown>("plugin.files.remove", { path }),
      list: (path) => rpc<{ entries: HostListEntry[] }>("plugin.files.list", { path }),
      ensureDir: (path) => rpc<unknown>("plugin.files.ensureDir", { path }),
    },
    workspace: {
      readText: (path) =>
        rpc<{ content: string }>("workspace.readText", { path }).then((result) => result.content),
      list: (path) => rpc<{ entries: HostListEntry[] }>("workspace.list", { path }),
      writeText: (path, content) => rpc<unknown>("workspace.writeText", { path, content }),
      ensureDir: (path) => rpc<unknown>("workspace.ensureDir", { path }),
      removeFile: (path) => rpc<unknown>("workspace.removeFile", { path }),
      copyFromPluginFiles: (from, to) =>
        rpc<unknown>("workspace.copyFromPluginFiles", { from, to }),
    },
    model: {
      invoke: (payload) => rpc<ModelInvokeResponse>("model.invoke", payload),
      list: () => rpc<ModelListResponse>("model.list", {}),
    },
    image: {
      status: () => rpc<ImageStatusResponse>("image.status", {}),
      generate: (payload) => rpc<ImageGenerateResponse>("image.generate", payload),
    },
    network: {
      fetch: (url, options) =>
        rpc<NetworkFetchResponse>("network.fetch", { url, ...(options || {}) }),
    },
    tasks: {
      submit: (payload) => rpc<TaskSnapshot>("tasks.submit", payload),
      get: (taskId) => rpc<TaskSnapshot>("tasks.get", { taskId }),
      list: (filter) =>
        rpc<{ tasks: TaskSnapshot[]; cursor: number }>("tasks.list", filter ?? {}),
      events: (after) =>
        rpc<{ events: { seq: number; task: TaskSnapshot }[]; cursor: number; reset?: boolean }>(
          "tasks.events",
          { after },
        ),
      cancel: (taskId) => rpc<TaskSnapshot>("tasks.cancel", { taskId }),
      retry: (taskId, options) => rpc<TaskSnapshot>("tasks.retry", { ...options, taskId }),
      resume: (taskId, input) => rpc<TaskSnapshot>("tasks.resume", { taskId, input }),
      claim: (kinds) => rpc<TaskClaim | null>("tasks.claim", { kinds }),
      heartbeat: (payload) => rpc<TaskSnapshot>("tasks.heartbeat", payload),
      update: (payload) => rpc<TaskSnapshot>("tasks.update", payload),
      finish: (payload) => rpc<TaskSnapshot>("tasks.finish", payload),
      call: (payload) =>
        rpc<{ status: string; result: unknown; error?: string }>("tasks.call", payload),
    },
    agent: {
      list: () => rpc<unknown>("agent.list", {}),
      run: (payload) => rpc<unknown>("agent.run", payload),
      task: {
        start: (payload) => rpc<AgentTaskResponse>("agent.task.start", payload),
        resume: (payload) => rpc<AgentTaskResponse>("agent.task.resume", payload),
        retry: (payload) => rpc<AgentTaskResponse>("agent.task.retry", payload),
        cancel: (runId) => rpc<{ cancelled: boolean }>("agent.task.cancel", { runId }),
      },
      session: {
        create: (payload) =>
          rpc<{ session: AgentSession }>("agent.session.create", payload || {}).then(
            (result) => result.session,
          ),
        list: (scope) =>
          rpc<{ sessions: AgentSessionSummary[] }>(
            "agent.session.list",
            scope === undefined ? {} : { scope },
          ).then((result) => result.sessions),
        get: (sessionId) =>
          rpc<{ session: AgentSession }>("agent.session.get", { sessionId }).then(
            (result) => result.session,
          ),
        remove: (sessionId) => rpc<unknown>("agent.session.delete", { sessionId }),
        appendMessages: (sessionId, messages) =>
          rpc<{ entries: AgentSessionEntry[] }>("agent.session.appendMessages", {
            sessionId,
            messages,
          }).then((result) => result.entries),
        updateEntry: (sessionId, entryId, patch) =>
          rpc<{ entry: AgentSessionEntry }>("agent.session.updateEntry", {
            sessionId,
            entryId,
            ...(patch || {}),
          }).then((result) => result.entry),
        stop: (sessionId) => rpc<{ stopping: boolean }>("agent.session.stop", { sessionId }),
        removeAgentTool: (sessionId, agentId) =>
          rpc<{ removed: boolean }>("agent.session.removeAgentTool", { sessionId, agentId }),
      },
    },
  };
  return api;
}
