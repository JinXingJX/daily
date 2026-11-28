import { dailyHost, type AgentTaskResponse } from "./index";
import type { TaskContext, TaskOutcome } from "./tasks";

export type WorkerTarget = { id: string; title: string };
export type WorkerRole = {
  id: string;
  name: string;
  description: string;
  targets: WorkerTarget[];
};
export type WorkerMessage = {
  delegateId?: string;
  scope: string;
  role: string;
  message: string;
  sessionId: string;
};
export type WorkerHandler = (
  context: TaskContext,
  input: WorkerMessage,
) => Promise<TaskOutcome>;

/** Resolve the shared thread for a business object when work starts inside a plugin. */
export function workerThread(role: string, scope: string): Promise<string> {
  return dailyHost().workers.thread(role, scope);
}

export function startWorkersForPlugin(
  roles: () => Promise<WorkerRole[]>,
  handle: WorkerHandler,
  publishRoles = true,
) {
  const host = dailyHost();
  let stopped = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const publish = async () => {
    try {
      const catalog = await roles();
      if (!stopped) await host.workers.register(catalog);
    } catch (error) {
      if (!stopped) console.error("Worker directory", error);
    } finally {
      if (!stopped) timer = setTimeout(publish, 10000);
    }
  };
  if (publishRoles) void publish();
  const stop = host.workers.handle(handle);
  return () => {
    stopped = true;
    if (timer !== undefined) clearTimeout(timer);
    stop();
  };
}

/** Let a role answer from the thread, or request its business operation explicitly. */
export async function runWorkerAction(
  context: TaskContext,
  input: WorkerMessage,
  description: string,
  source: unknown,
  execute: (context: TaskContext) => Promise<TaskOutcome>,
): Promise<TaskOutcome> {
  type SavedAction = {
    source: string;
    domain?: unknown;
    result?: { value: unknown };
  };
  const prior = (context.checkpoint as { workerAction?: SavedAction } | null)
    ?.workerAction;
  const action: SavedAction = prior ?? {
    source: (JSON.stringify(source) ?? "null").slice(0, 60000),
  };
  const save = () => context.update({ checkpoint: { workerAction: action } });
  if (!prior) await save();
  const domain: TaskContext = {
    ...context,
    checkpoint: action.domain ?? null,
    async update(patch) {
      if ("checkpoint" in patch) {
        action.domain = patch.checkpoint;
        domain.checkpoint = patch.checkpoint;
        await save();
      }
      if ("progress" in patch)
        await context.update({ progress: patch.progress });
    },
  };
  const first = await context.call<AgentTaskResponse>(
    "choose-action",
    "agent.task.start",
    {
      sessionId: input.sessionId,
      streamId: context.task.id,
      userPrompt: input.message,
      systemPrompt:
        "Answer questions using the workspace object and conversation. Call perform when the user requests this business operation. Report outcomes accurately.",
      context: [{ title: "Workspace object", content: action.source }],
      tools: [
        {
          id: "perform",
          name: "Perform task",
          description,
          inputSchema: { type: "object", properties: {} },
          execution: { type: "async", pendingMessage: description },
        },
      ],
      maxIterations: 2,
    },
  );
  if (first.status === "completed")
    return { status: "completed", result: first.text };
  if (!action.result) {
    const performed = await execute(domain);
    if (performed.status === "waiting_input") return performed;
    action.result = { value: performed.result };
    await save();
  }
  const final = await context.call<AgentTaskResponse>(
    "finish-action",
    "agent.task.resume",
    {
      runId: first.runId,
      result: action.result.value,
      streamId: context.task.id,
    },
  );
  if (final.status !== "completed")
    throw new Error(
      "Worker did not finish after receiving the operation result.",
    );
  return { status: "completed", result: final.text };
}
