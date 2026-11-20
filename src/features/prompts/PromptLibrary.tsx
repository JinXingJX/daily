import { useCallback, useEffect, useState } from "react";
import { BookOpen, Copy, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { t } from "@/i18n";
import { errorMessage } from "@/lib/errors";
import { invoke } from "@/platform/desktop";
import { coreRoute, useAppStore } from "@/useAppStore";

export type PromptSummary = { id: string; title: string; summary: string; tags: string[]; version: number; pluginId?: string | null };
type Prompt = PromptSummary & { body: string };

const emptyPrompt = (): Prompt => ({ id: "", title: "", summary: "", tags: [], body: "", version: 0 });

export function usePromptList() {
  const [items, setItems] = useState<PromptSummary[]>([]);
  const [error, setError] = useState("");
  const reload = useCallback(async () => {
    try {
      setItems(await invoke<PromptSummary[]>("prompt_list", { input: {} }));
      setError("");
    } catch (err) {
      setError(errorMessage(err));
    }
  }, []);
  useEffect(() => { void reload(); }, [reload]);
  return { items, error, reload };
}

export function PromptLibrary() {
  const { items, error: listError, reload } = usePromptList();
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<Prompt | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const keyword = query.trim().toLowerCase();
  const filtered = items.filter(item => [item.title, item.summary, ...item.tags].join(" ").toLowerCase().includes(keyword));

  async function run(action: () => Promise<void>) {
    setError("");
    setBusy(true);
    try { await action(); }
    catch (err) { setError(errorMessage(err)); }
    finally { setBusy(false); }
  }

  return <section className="space-y-5" aria-label={t("Prompt templates")}>
    <header className="flex items-start justify-between gap-4">
      <div>
        <h1 className="font-serif text-[28px] text-[var(--text-strong)]">{t("Prompt templates")}</h1>
        <p className="mt-1 text-sm text-[var(--text-muted)]">{t("Save instructions and methods you can reuse in a conversation.")}</p>
      </div>
      <Button variant="secondary" disabled={busy} onClick={() => { setSelected(emptyPrompt()); setError(""); }}><Plus className="size-4" />{t("New template")}</Button>
    </header>
    <div className="grid gap-5 lg:grid-cols-[minmax(11rem,1fr)_minmax(0,2fr)]">
      <div className="space-y-2">
        <Input aria-label={t("Search templates")} value={query} onChange={event => setQuery(event.target.value)} placeholder={t("Search templates")} />
        <div className="divide-y divide-[var(--line)]">
          {filtered.map(item => <button type="button" key={item.id} aria-pressed={selected?.id === item.id} disabled={busy}
            className="block w-full rounded px-3 py-2 text-left hover:bg-[var(--fill-hover)] aria-pressed:bg-[var(--fill-hover)]"
            onClick={() => void run(async () => setSelected(await invoke<Prompt>("prompt_get", { input: { id: item.id } })))}>
            <span className="block text-sm font-medium">{item.title}</span>
            <span className="block truncate text-xs text-[var(--text-muted)]">{item.summary || (item.pluginId ? t("Plugin template") : t("Personal template"))}</span>
          </button>)}
          {!filtered.length && !listError && <p className="px-2 py-3 text-sm text-[var(--text-muted)]">{t("No matching templates")}</p>}
        </div>
      </div>
      {selected ? <form className="space-y-3 border-l border-[var(--line)] pl-5" onSubmit={event => {
        event.preventDefault();
        void run(async () => {
          setSelected(await invoke<Prompt>("prompt_save", { input: selected }));
          await reload();
        });
      }}>
        <label className="block text-sm">{t("Title")}
          <Input className="mt-1" value={selected.title} readOnly={Boolean(selected.pluginId)} required
            onChange={event => setSelected({ ...selected, title: event.target.value })} />
        </label>
        <label className="block text-sm">{t("Description")}
          <Input className="mt-1" value={selected.summary} readOnly={Boolean(selected.pluginId)}
            onChange={event => setSelected({ ...selected, summary: event.target.value })} />
        </label>
        <label className="block text-sm">{t("Tags")}
          <Input className="mt-1" defaultValue={selected.tags.join(", ")} key={selected.id} readOnly={Boolean(selected.pluginId)}
            onChange={event => setSelected({ ...selected, tags: event.target.value.split(/[,，]/).map(tag => tag.trim()).filter(Boolean) })} />
        </label>
        <label className="block text-sm">{t("Instructions")}
          <textarea className="mt-1 min-h-52 w-full resize-y rounded-md border border-[var(--line)] bg-[var(--surface)] p-3 text-sm leading-6"
            value={selected.body} readOnly={Boolean(selected.pluginId)} required onChange={event => setSelected({ ...selected, body: event.target.value })} />
        </label>
        <div className="flex flex-wrap gap-2">
          {selected.id && <Button type="button" variant="secondary" disabled={busy} onClick={() => {
            const store = useAppStore.getState();
            store.setNextPromptId(selected.id);
            store.setActiveRoute(coreRoute("chat"));
          }}>{t("Use in chat")}</Button>}
          {selected.pluginId
            ? <Button type="button" variant="secondary" disabled={busy} onClick={() => setSelected({ ...selected, id: "", version: 0, pluginId: null })}><Copy className="size-4" />{t("Copy to personal templates")}</Button>
            : <>
              <Button type="submit" disabled={busy || !selected.title.trim() || !selected.body.trim()}>{t("Save template")}</Button>
              {selected.id && <Button type="button" variant="ghost" disabled={busy} onClick={() => void run(async () => {
                await invoke("prompt_delete", { input: { id: selected.id, version: selected.version } });
                setSelected(null);
                await reload();
              })}>{t("Delete template")}</Button>}
            </>}
        </div>
      </form> : <p className="flex items-center gap-2 self-start border-l border-[var(--line)] px-5 py-3 text-sm text-[var(--text-muted)]"><BookOpen className="size-4" />{t("Select a template to read its instructions.")}</p>}
    </div>
    {(error || listError) && <p className="text-sm text-[var(--danger)]" role="alert">{error || listError}</p>}
  </section>;
}
