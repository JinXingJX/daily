import { useCallback, useEffect, useRef, useState } from "react";
import { ArrowUpRight } from "lucide-react";
import type { PluginObjectRef, TaskArtifact, TaskStatus } from "@daily/plugin-sdk";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { t } from "@/i18n";
import { errorMessage } from "@/lib/errors";
import { invoke, onAppEvent } from "@/platform/desktop";
import { workerStatus } from "@/features/workers/WorkerChat";

type CapabilityRunView = {
  id: string;
  turnId: number;
  pluginId: string;
  title: string;
  target: PluginObjectRef | null;
  status: TaskStatus | "approval" | "denied";
  taskId: string | null;
  artifact: TaskArtifact | null;
  workbench: TaskArtifact | null;
  progress: { message?: string } | null;
  result: { reason?: string; pendingMessage?: string } | null;
  error: string | null;
};

export function useCapabilityRuns(sessionId: number | null) {
  const [value, setValue] = useState<{ sessionId: number; runs: CapabilityRunView[]; object: PluginObjectRef | null }>();
  const request = useRef(0);
  const load = useCallback(async () => {
    const generation = ++request.current;
    if (!sessionId) return;
    const next = await invoke<{ runs: CapabilityRunView[]; object: PluginObjectRef | null }>("capability_runs", { input: { sessionId } });
    if (generation === request.current) setValue({ ...next, sessionId });
  }, [sessionId]);
  useEffect(() => {
    const refresh = () => { void load().catch(console.error); };
    refresh();
    return onAppEvent(event => {
      const changed = event.payload as { sessionId?: number } | null;
      if (event.event === "capabilities://changed" && (!changed?.sessionId || changed.sessionId === sessionId)) refresh();
    });
  }, [load, sessionId]);
  return { value: value?.sessionId === sessionId ? value : undefined, load };
}

export function CapabilityRun({ run, onOpen, onChange }: {
  run: CapabilityRunView;
  onOpen: (pluginId: string, artifact: TaskArtifact) => void;
  onChange: () => Promise<void>;
}) {
  const [busy, setBusy] = useState(false);
  const [reply, setReply] = useState("");
  const [error, setError] = useState("");
  const { artifact, workbench } = run;
  async function perform(operation: () => Promise<unknown>) {
    setBusy(true);
    setError("");
    try { await operation(); await onChange(); }
    catch (err) { setError(errorMessage(err)); }
    finally { setBusy(false); }
  }

  return <aside className="my-2 space-y-2 rounded-md border border-[var(--line)] px-3 py-2 text-sm" aria-label={run.title}>
    <div className="flex flex-wrap items-center gap-x-2">
      <strong>{run.title}</strong>
      <span className="text-xs text-[var(--text-muted)]">{run.status === "approval" ? t("Needs your permission") : run.status === "denied" ? t("Permission declined") : workerStatus(run.status)}</span>
    </div>
    {run.progress?.message && <p>{run.progress.message}</p>}
    {(error || run.error) && <p role="alert" className="text-xs text-[var(--danger)]">{error || run.error}</p>}
    {run.status === "approval" && <div className="space-y-2">
      <p>{t("Allow the delegated assistant to use this tool on the selected object?")}</p>
      {run.target && <p className="break-all text-xs text-[var(--text-muted)]">{run.target.id}</p>}
      <div className="flex gap-2">
        <Button size="sm" disabled={busy} onClick={() => void perform(() => invoke("capability_decide", { input: { id: run.id, allow: true } }))}>{t("Allow for this task")}</Button>
        <Button size="sm" variant="ghost" disabled={busy} onClick={() => void perform(() => invoke("capability_decide", { input: { id: run.id, allow: false } }))}>{t("Decline")}</Button>
      </div>
    </div>}
    {run.status === "waiting_input" && run.result?.pendingMessage && <p>{run.result.pendingMessage}</p>}
    {run.status === "waiting_input" && !["external", "configuration", "budget", "project_changed"].includes(run.result?.reason ?? "") &&
      <form className="flex gap-2" onSubmit={event => {
        event.preventDefault();
        void perform(async () => { await invoke("capability_respond", { input: { id: run.id, message: reply } }); setReply(""); });
      }}><Input aria-label={t("Reply to task")} value={reply} onChange={event => setReply(event.target.value)} />
        <Button size="sm" disabled={busy || !reply.trim()} type="submit">{t("Send")}</Button>
      </form>}
    {artifact && <Button size="sm" variant="ghost" onClick={() => onOpen(run.pluginId, artifact)}><ArrowUpRight className="size-4" />{t("Open result: {title}", { title: artifact.title })}</Button>}
    {workbench && <Button size="sm" variant="ghost" onClick={() => onOpen(run.pluginId, workbench)}><ArrowUpRight className="size-4" />{t("Open workbench")}</Button>}
    {run.taskId && <div className="flex gap-2">
      {["failed", "interrupted"].includes(run.status) && <Button size="sm" variant="ghost" disabled={busy}
        onClick={() => void perform(() => invoke("workspace_task", { input: { taskId: run.taskId, action: "retry" } }))}>{t("Retry")}</Button>}
      {["queued", "running", "waiting_input", "interrupted"].includes(run.status) && <Button size="sm" variant="ghost" disabled={busy}
        onClick={() => void perform(() => invoke("workspace_task", { input: { taskId: run.taskId, action: "cancel" } }))}>{t("Stop")}</Button>}
    </div>}
  </aside>;
}
