import { dailyHost, type DailyPluginApi } from "./index";
import { runTaskHandlers, type TaskContext, type TaskOutcome } from "./tasks";

export type PluginObjectRef = { pluginId: string; kind: string; id: string };
export type CapabilityHandler = (context: TaskContext, args: Record<string, unknown>) => Promise<TaskOutcome>;

export function registerTools(handlers: Record<string, CapabilityHandler>, host: DailyPluginApi = dailyHost()): () => void {
  const token = crypto.randomUUID();
  const stop = runTaskHandlers({
    "daily.capability": async context => {
      const input = context.input as { toolId: string; args: Record<string, unknown> };
      const handle = Object.prototype.hasOwnProperty.call(handlers, input.toolId) ? handlers[input.toolId] : undefined;
      if (!handle) throw new Error("This plugin tool is unavailable.");
      return handle(context, input.args);
    },
  }, console.error, host);
  let publish = Promise.resolve<unknown>(undefined);
  const register = () => {
    publish = publish.catch(() => undefined).then(() => host.tools.ready(token, Object.keys(handlers)));
    void publish.catch(error => console.error("Register plugin tools", error));
  };
  const unsubscribe = host.on("host.ready", register);
  register();
  return () => {
    unsubscribe();
    stop();
    void publish.then(() => host.tools.ready(token, [])).catch(() => undefined);
  };
}

export function completed(result: unknown): TaskOutcome {
  return { status: "completed", result };
}

export function targetId(args: Record<string, unknown>): string {
  const target = args.target as PluginObjectRef | undefined;
  if (!target?.id) throw new Error("Select a plugin object.");
  return target.id;
}

export function argument(args: Record<string, unknown>, field: string): string {
  const value = args[field];
  if (typeof value !== "string" || !value.trim()) throw new Error(`Missing tool argument ${field}.`);
  return value;
}
