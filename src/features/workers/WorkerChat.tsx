import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  ArrowUp,
  ChevronRight,
  Folder,
  MessagesSquare,
  Plus,
} from "lucide-react";
import type {
  AgentSession,
  AgentSessionSummary,
  TaskArtifact,
  TaskSnapshot,
  WorkerRole,
} from "@daily/plugin-sdk";
import {
  applyAgentEventViewPatches,
  type AgentEventView,
  type AgentProgressEvent,
} from "@daily/plugin-sdk";
import { invoke, onAppEvent } from "@/platform/desktop";
import { t } from "@/i18n";
import { Button } from "@/components/ui/button";

export type WorkerThread = AgentSessionSummary & {
  owner: string;
  parent?: number;
  role?: string;
  latest?: Pick<TaskSnapshot, "id" | "status"> & { step?: string; artifact?: TaskArtifact | null };
};
type WorkerRun = {
  role: string;
  message: string;
  task: TaskSnapshot;
  parent?: number;
};
type WorkerDetail = { session: AgentSession; runs: WorkerRun[] };
type WorkerDirectory = Record<string, WorkerRole[]>;
const statusLabels = {
  queued: "Queued",
  running: "Running",
  cancelling: "Stopping…",
  waiting_input: "Waiting for your reply",
  completed: "Completed",
  cancelled: "Stopped",
  failed: "Failed",
  interrupted: "Interrupted",
} as const;
export function workerStatus(status: TaskSnapshot["status"]) {
  return t(statusLabels[status]);
}

function useRefresh<T>(
  enabled: boolean,
  load: () => Promise<T>,
  interval: number,
  key: string,
) {
  const [value, setValue] = useState<T>();
  const [error, setError] = useState("");
  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    setError("");
    async function refresh() {
      try {
        const next = await load();
        if (!stopped) {
          setValue(next);
          setError("");
        }
      } catch (err) {
        if (!stopped) setError(String(err));
      }
      if (!stopped) timer = setTimeout(refresh, interval);
    }
    if (enabled) void refresh();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [enabled, interval, key]);
  return { value, error };
}

export function useWorkerDirectory(enabled: boolean) {
  return useRefresh(
    enabled,
    async () => {
      const [threads, directory] = await Promise.all([
        invoke<WorkerThread[]>("worker_threads"),
        invoke<WorkerDirectory>("worker_directory"),
      ]);
      return { threads, directory };
    },
    2000,
    "directory",
  );
}

export function WorkerFolder({
  title,
  threads,
  active,
  workbench,
  onOpen,
  onNew,
}: {
  title: string;
  threads: WorkerThread[];
  active?: string;
  workbench?: ReactNode;
  onOpen: (id: string) => void;
  onNew: () => void;
}) {
  const folder = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    if (active && folder.current) folder.current.open = true;
  }, [active]);
  return (
    <details className="worker-folder" ref={folder}>
      <summary className="sidebar-row">
        <ChevronRight className="worker-folder-arrow" size={13} />
        <Folder size={15} />
        <span className="truncate">{title}</span>
      </summary>
      {workbench}
      <button className="sidebar-row" onClick={onNew}>
        <Plus size={14} />
        {t("New conversation")}
      </button>
      {threads.map((thread) => (
        <button
          key={thread.id}
          aria-current={thread.id === active ? "page" : undefined}
          className={
            "sidebar-row " + (thread.id === active ? "sidebar-row-active" : "")
          }
          onClick={() => onOpen(thread.id)}
        >
          <span className="truncate">{thread.title}</span>
          {thread.latest &&
            !["completed", "cancelled"].includes(thread.latest.status) && (
              <small>{workerStatus(thread.latest.status)}</small>
            )}
        </button>
      ))}
    </details>
  );
}

export function WorkerChat({
  owner,
  id,
  roles,
  onOpen,
  onParent,
  onWorkbench,
  onOpenArtifact,
}: {
  owner: string;
  id?: string;
  roles: WorkerRole[];
  onOpen: (id: string) => void;
  onParent: (id: number) => void;
  onWorkbench?: () => void;
  onOpenArtifact?: (artifact: TaskArtifact) => void;
}) {
  const [draft, setDraft] = useState("");
  const [picked, setPicked] = useState("");
  const [scope, setScope] = useState("");
  const [sending, setSending] = useState(false);
  const requestKey = useRef<string | null>(null);
  const transcript = useRef<HTMLDivElement>(null);
  const followBottom = useRef(true);
  const [error, setError] = useState("");
  const [revision, setRevision] = useState(0);
  const { value, error: readError } = useRefresh(
    Boolean(id),
    () =>
      invoke<WorkerDetail>("worker_session", {
        input: { owner, sessionId: id },
      }),
    850,
    owner + "/" + id + "/" + revision,
  );
  const role =
    roles.find((r) => r.id === (value?.runs[0]?.role || picked)) ?? roles[0];
  const order = value?.runs.length ?? 0;
  const entries = value?.session.entries;
  const lastMessage = entries?.[entries.length - 1]?.content;
  useEffect(() => {
    if (followBottom.current && transcript.current)
      transcript.current.scrollTop = transcript.current.scrollHeight;
  }, [order, lastMessage]);
  const [live, setLive] = useState<AgentEventView[]>([]);
  const activeTask = value?.runs.find((r) => r.task.status === "running")?.task
    .id;
  useEffect(() => {
    setLive([]);
    if (!activeTask) return;
    return onAppEvent((event) => {
      if (event.event !== "plugin://agent-progress") return;
      const data = event.payload as AgentProgressEvent;
      if (
        data.pluginId === owner &&
        (data.streamId === activeTask ||
          data.streamId === "studio-production-" + activeTask)
      )
        setLive((previous) =>
          applyAgentEventViewPatches(previous, data.patches),
        );
    });
  }, [owner, activeTask]);
  useEffect(() => {
    if (followBottom.current && transcript.current)
      transcript.current.scrollTop = transcript.current.scrollHeight;
  }, [live]);
  const parent = value?.runs.find((r) => r.parent)?.parent;
  const target =
    scope || (role?.targets.length === 1 ? role.targets[0].id : "");
  async function send() {
    if (!draft.trim() || sending || !role) return;
    setSending(true);
    setError("");
    try {
      const reply = await invoke<{ sessionId: string }>("worker_send", {
        input: {
          owner,
          sessionId: id,
          role: role.id,
          scope: target || undefined,
          fresh: !id,
          message: draft,
          requestKey: (requestKey.current ??= crypto.randomUUID()),
        },
      });
      requestKey.current = null;
      setDraft("");
      if (id) setRevision((v) => v + 1);
      else onOpen(reply.sessionId);
    } catch (err) {
      setError(String(err));
    } finally {
      setSending(false);
    }
  }
  return (
    <section className="worker-chat" aria-label={t("Worker conversation")}>
      <header>
        <h2>{value?.session.title || t("Worker conversation")}</h2>
        {onWorkbench && (
          <Button variant="ghost" onClick={onWorkbench}>
            {t("Open workbench")}
          </Button>
        )}
        {parent && (
          <Button variant="ghost" onClick={() => onParent(parent)}>
            {t("Source conversation")}
          </Button>
        )}
      </header>
      <div
        className="worker-transcript"
        ref={transcript}
        onScroll={(event) => {
          const el = event.currentTarget;
          followBottom.current =
            el.scrollHeight - el.scrollTop - el.clientHeight < 72;
        }}
      >
        {value?.session.entries.map((entry) => (
          <article key={entry.id} data-role={entry.role}>
            <small>
              {entry.role === "user" ? t("You") : role?.name || t("Worker")}
            </small>
            {entry.content && <p>{entry.content}</p>}
            {entry.run?.eventViews
              .filter((v) => !["user_input", "assistant_text"].includes(v.kind))
              .map((v) => (
                <details key={v.id}>
                  <summary>{v.title}</summary>
                  <pre>{v.content}</pre>
                </details>
              ))}
            {entry.run?.toolCalls.map((v, i) => (
              <details key={i}>
                <summary>{v.toolName}</summary>
                <pre>
                  {JSON.stringify(v.input, null, 2)}
                  {"\n"}
                  {v.result}
                </pre>
              </details>
            ))}
            {entry.run?.pendingMessage && <p>{entry.run.pendingMessage}</p>}
            {entry.run?.error && <p role="alert">{entry.run.error}</p>}
          </article>
        ))}
        {live.map((v) => (
          <details key={v.id} open={v.status === "in_progress"}>
            <summary>{v.title}</summary>
            <pre>{v.content}</pre>
          </details>
        ))}
        {[...(value?.runs ?? [])]
          .reverse()
          .filter(
            (r) => r.task.status !== "completed" || r.task.progress != null || r.task.artifact != null,
          )
          .map(({ task: { id, status, error, result, artifact, progress }, message }) => (
            <div key={id} className="worker-run" role="status">
              {workerStatus(status)} · {message}
              {error && <p>{error}</p>}
              {status === "waiting_input" && (
                <WaitingQuestion result={result} />
              )}
              {["queued", "running", "waiting_input"].includes(status) && (
                <Button
                  variant="ghost"
                  onClick={() =>
                    void invoke("workspace_task", {
                      input: { taskId: id, action: "cancel" },
                    }).catch((e) => setError(String(e)))
                  }
                >
                  {t("Stop")}
                </Button>
              )}
              {status === "completed" && <RunResult taskId={id} />}
              {artifact && onOpenArtifact && (
                <Button variant="ghost" onClick={() => onOpenArtifact(artifact)}>
                  {t("Open result: {title}", { title: artifact.title })}
                </Button>
              )}
              {["failed", "cancelled", "interrupted"].includes(status) && (
                <Button
                  variant="ghost"
                  onClick={() =>
                    void invoke("workspace_task", {
                      input: { taskId: id, action: "retry" },
                    }).catch((e) => setError(String(e)))
                  }
                >
                  {t("Continue")}
                </Button>
              )}
              {progress != null && (
                <details>
                  <summary>{t("Progress")}</summary>
                  <pre>{JSON.stringify(progress, null, 2)}</pre>
                </details>
              )}
            </div>
          ))}
      </div>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          void send();
        }}
      >
        {!id && (
          <div className="worker-choices">
            <select
              aria-label={t("Worker")}
              value={role?.id ?? ""}
              onChange={(e) => {
                requestKey.current = null;
                setPicked(e.target.value);
                setScope("");
              }}
            >
              {roles.map((r) => (
                <option key={r.id} value={r.id}>
                  {r.name}
                </option>
              ))}
            </select>
            {owner !== "daily.configured" && (
              <select
                aria-label={t("Business object")}
                value={target}
                onChange={(e) => {
                  requestKey.current = null;
                  setScope(e.target.value);
                }}
              >
                <option value="">{t("Choose an object")}</option>
                {role?.targets.map((o) => (
                  <option key={o.id} value={o.id}>
                    {o.title}
                  </option>
                ))}
              </select>
            )}
          </div>
        )}
        {!id && !roles.length && (
          <p role="status">{t("No worker roles available.")}</p>
        )}
        {!id &&
          owner !== "daily.configured" &&
          role &&
          !role.targets.length && (
            <p role="status">{t("No business objects available.")}</p>
          )}
        {(error || readError) && <p role="alert">{error || readError}</p>}
        <div className="composer-card flex items-end gap-2 p-3">
          <textarea
            value={draft}
            aria-label={t("Message")}
            placeholder={t("Message the worker")}
            onChange={(e) => {
              requestKey.current = null;
              setDraft(e.target.value);
            }}
            onKeyDown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                e.preventDefault();
                e.currentTarget.form?.requestSubmit();
              }
            }}
          />
          <button
            className="composer-send"
            aria-label={t("Send")}
            disabled={
              sending ||
              !draft.trim() ||
              !role ||
              (!id && owner !== "daily.configured" && !target)
            }
          >
            <ArrowUp size={16} />
          </button>
        </div>
      </form>
    </section>
  );
}

export function PluginConversations({
  owner,
  threads,
  roles,
  onParent,
  onOpenArtifact,
}: {
  owner: string;
  threads: WorkerThread[];
  roles: WorkerRole[];
  onParent: (id: number) => void;
  onOpenArtifact: (artifact: TaskArtifact) => void;
}) {
  const [open, setOpen] = useState(false);
  const [id, setId] = useState("");
  return (
    <aside
      className={open ? "plugin-worker-panel open" : "plugin-worker-panel"}
    >
      <button
        className="sidebar-row"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
      >
        <MessagesSquare size={16} />
        {t("Conversations")}
      </button>
      {open && (
        <>
          <select
            aria-label={t("Conversations")}
            value={id}
            onChange={(e) => setId(e.target.value)}
          >
            <option value="">{t("New conversation")}</option>
            {threads.map((s) => (
              <option key={s.id} value={s.id}>
                {s.title}
              </option>
            ))}
          </select>
          <WorkerChat
            key={id}
            owner={owner}
            id={id || undefined}
            roles={roles}
            onOpen={setId}
            onParent={onParent}
            onOpenArtifact={onOpenArtifact}
          />
        </>
      )}
    </aside>
  );
}

function RunResult({ taskId }: { taskId: string }) {
  const [open, setOpen] = useState(false);
  const [result, setResult] = useState("");
  return (
    <details
      open={open}
      onToggle={(event) => {
        const next = event.currentTarget.open;
        setOpen(next);
        if (next && !result)
          void invoke<TaskSnapshot>("workspace_task", {
            input: { taskId, action: "get" },
          })
            .then((task) =>
              setResult(
                typeof task.result === "string"
                  ? task.result
                  : JSON.stringify(task.result, null, 2),
              ),
            )
            .catch((e) => setResult(String(e)));
      }}
    >
      <summary>{t("View result")}</summary>
      <pre>{result}</pre>
    </details>
  );
}

function WaitingQuestion({ result }: { result: unknown }) {
  const waiting = result as {
    pendingMessage?: string;
    interaction?: {
      questions?: {
        id: string;
        question: string;
        options: { id: string; label: string }[];
      }[];
    };
  } | null;
  return (
    <>
      {waiting?.pendingMessage && <p>{waiting.pendingMessage}</p>}
      {waiting?.interaction?.questions?.map((question) => (
        <div key={question.id}>
          <p>{question.question}</p>
          {question.options.map((option) => (
            <span className="worker-question-option" key={option.id}>
              {option.label}
            </span>
          ))}
        </div>
      ))}
    </>
  );
}
