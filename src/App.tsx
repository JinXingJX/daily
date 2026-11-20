import { AlertTriangle, ArrowUpRight, X } from "lucide-react";
import type { PluginViewTarget, TaskArtifact } from "@daily/plugin-sdk";
import {
  startTransition,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type CSSProperties,
  type PointerEvent as ReactPointerEvent,
} from "react";
import {
  APP_EVENT_NAME,
  SIDEBAR_DEFAULT_WIDTH,
  TITLEBAR_COLLAPSED_LEAD,
  clampSidebarWidth,
} from "@/app/constants";
import { useAgentDraft } from "@/app/useAgentDraft";
import { useSettingsDrafts } from "@/app/useSettingsDrafts";
import { useWorkspaceCommands } from "@/app/useWorkspaceCommands";
import { AppRail, Sidebar } from "@/features/workspace/Sidebar";
import { cn } from "@/lib/utils";
import {
  backendDesktop,
  invoke,
  onAppEvent,
  onBackendStatus,
  workspaceDesktop,
  type BackendStatus,
  type DesktopCommand,
  type WorkspaceInfo,
} from "@/platform/desktop";
import { coreRoute, pluginViewRoute, routeIsCore, useAppStore, type AppRoute } from "./useAppStore";
import type { AppEventEnvelope, AppSnapshot, ComposerImage, ContextRootOption, ProviderKind } from "./types";
import { ChatRoute } from "@/app/routes/ChatRoute";
import { SettingsRoute } from "@/app/routes/SettingsRoute";
import { WindowTitlebar } from "@/app/chrome/WindowTitlebar";
import { BackendBanner } from "@/app/chrome/BackendBanner";
import { TaskCenter } from "@/app/chrome/TaskCenter";
import { runtimeHealth } from "@/app/chrome/runtimeHealth";
import { CommandPalette } from "@/app/chrome/CommandPalette";
import { BootstrapState } from "@/app/chrome/BootstrapState";
import { sameRoute } from "@/app/routes/sameRoute";
import { errorMessage } from "@/lib/errors";
import { readLocalPreference, writeLocalPreference } from "@/lib/preferences";
import type { SettingsSection } from "@/features/settings/SettingsPage";
import { displaySessionTitle } from "@/features/workspace/sessionTitle";
import { PluginViews } from "@/features/plugins/PluginViews";
import { forwardPluginEvents, pluginRuntime } from "@/features/plugins/runtime";
import { t } from "@/i18n";

import { WorkerChat, PluginConversations, useWorkerDirectory, workerStatus } from "./features/workers/WorkerChat";

function App() {
  const workspace = useAppStore((state) => state.workspace);
  const agentApps = useAppStore((state) => state.agentApps);
  const pluginManifests = useAppStore((state) => state.pluginManifests);
  const plugins = useAppStore((state) => state.plugins);
  const settings = useAppStore((state) => state.settings);
  const activeRoute = useAppStore((state) => state.activeRoute);
  const selectedAgentId = useAppStore((state) => state.selectedAgentId);
  const selectedScope = useAppStore((state) => state.selectedScope);
  const runtime = useAppStore((state) => state.runtime);
  const activeLatestTurn = useAppStore((state) => state.activeSession?.turns[state.activeSession.turns.length - 1] ?? null);
  const activeSessionAgentId = useAppStore((state) => state.activeSession?.agentAppId ?? null);
  const commandPaletteOpen = useAppStore((state) => state.commandPaletteOpen);
  const setSnapshot = useAppStore((state) => state.setSnapshot);
  const applyAppEvent = useAppStore((state) => state.applyAppEvent);
  const setActiveRoute = useAppStore((state) => state.setActiveRoute);
  const setSelectedAgentId = useAppStore((state) => state.setSelectedAgentId);
  const setSelectedScope = useAppStore((state) => state.setSelectedScope);
  const setCommandPaletteOpen = useAppStore((state) => state.setCommandPaletteOpen);

  const [error, setError] = useState<string | null>(null);
  const [workspaceInfo, setWorkspaceInfo] = useState<WorkspaceInfo | null>(null);
  const [backendStatus, setBackendStatus] = useState<BackendStatus>({
    state: "starting",
    message: "Starting local agent runtime…",
    canRetry: false,
  });
  const workers = useWorkerDirectory(backendStatus.state === "ready");
  const threads = workers.value?.threads ?? [];
  const directory = workers.value?.directory ?? {};
  const [draft, setDraft] = useState("");
  const [composerImages, setComposerImages] = useState<ComposerImage[]>([]);
  const [busyCommands, setBusyCommands] = useState<Set<string>>(() => new Set());
  const [retryMessageId, setRetryMessageId] = useState<number | null>(null);
  const pluginsDirty = useSyncExternalStore(pluginRuntime.subscribe, pluginRuntime.isDirty);
  const [inspectorOpen, setInspectorOpen] = useState(() => {
    if (typeof window === "undefined") return false;
    return readLocalPreference("daily:inspector-open") === "true";
  });
  const [sidebarCollapsed, setSidebarCollapsed] = useState(
    () => typeof window !== "undefined" && readLocalPreference("daily:sidebar-collapsed") === "true",
  );
  const [settingsEntry, setSettingsEntry] = useState<SettingsSection>("general");
  const [sidebarResizing, setSidebarResizing] = useState(false);
  const [sidebarWidth, setSidebarWidth] = useState(() => {
    if (typeof window === "undefined") {
      return SIDEBAR_DEFAULT_WIDTH;
    }
    const savedWidth = Number(readLocalPreference("daily:sidebar-width"));
    return Number.isFinite(savedWidth) && savedWidth > 0
      ? clampSidebarWidth(savedWidth)
      : SIDEBAR_DEFAULT_WIDTH;
  });
  const shortcutsRef = useRef({ newTask: () => {}, openSettings: () => {} });
  const [theme, setTheme] = useState<"light" | "dark">(() => {
    if (typeof window === "undefined") {
      return "dark";
    }
    const savedTheme = readLocalPreference("daily:theme");
    if (savedTheme === "light" || savedTheme === "dark") {
      return savedTheme;
    }
    return window.matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark";
  });

  useEffect(() => {
    let disposed = false;
    const removeAppEvent = onAppEvent((message) => {
      if (message.event !== APP_EVENT_NAME) return;
      const envelope = message.payload as AppEventEnvelope;
      startTransition(() => applyAppEvent(envelope));
    });
    const removeBackendStatus = onBackendStatus((status) => {
      if (!disposed) setBackendStatus(status);
    });

    async function bootstrap() {
      try {
        const [initialSnapshot, currentWorkspace] = await Promise.all([
          invoke<AppSnapshot>("get_app_snapshot"),
          workspaceDesktop.current(),
        ]);
        if (disposed) {
          return;
        }
        startTransition(() => setSnapshot(initialSnapshot));
        setWorkspaceInfo(currentWorkspace);
        setBackendStatus({ state: "ready", message: "Local agent runtime is ready.", canRetry: false });
      } catch (nextError) {
        if (!disposed) {
          setError(nextError instanceof Error ? nextError.message : "Failed to load the workspace.");
        }
      }
    }

    void bootstrap();

    return () => {
      disposed = true;
      removeAppEvent();
      removeBackendStatus();
    };
  }, [applyAppEvent, setSnapshot]);

  useEffect(() => {
    if (backendStatus.state !== "ready") return;
    void Promise.all([invoke<AppSnapshot>("get_app_snapshot"), workspaceDesktop.current()])
      .then(([snapshot, currentWorkspace]) => {
        startTransition(() => setSnapshot(snapshot));
        setWorkspaceInfo(currentWorkspace);
        pluginRuntime.reconnect();
        setError(null);
      })
      .catch(() => undefined);
  }, [backendStatus.state]);

  useEffect(() => {
    if (sidebarCollapsed) {
      return;
    }
    writeLocalPreference("daily:sidebar-width", String(sidebarWidth));
  }, [sidebarCollapsed, sidebarWidth]);

  useEffect(() => {
    writeLocalPreference("daily:sidebar-collapsed", String(sidebarCollapsed));
  }, [sidebarCollapsed]);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    writeLocalPreference("daily:theme", theme);
  }, [theme]);

  useEffect(() => {
    writeLocalPreference("daily:inspector-open", String(inspectorOpen));
  }, [inspectorOpen]);

  useEffect(() => {
    void workspaceDesktop.setDirty(pluginsDirty).catch(() => undefined);
  }, [pluginsDirty]);

  // Plugins run in this window: start the ones that activate at startup, stop the disabled ones.
  useEffect(() => {
    forwardPluginEvents();
    if (plugins) pluginRuntime.sync(plugins.installed);
  }, [plugins]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      // A plugin view that handled the key keeps it.
      if (event.defaultPrevented) return;
      const mod = event.metaKey || event.ctrlKey;
      const key = event.key.toLowerCase();
      if (mod && key === "k") {
        event.preventDefault();
        setCommandPaletteOpen(!useAppStore.getState().commandPaletteOpen);
        return;
      }
      if (event.key === "Escape") {
        setCommandPaletteOpen(false);
        return;
      }
      if (!mod || event.altKey || event.shiftKey) return;
      const shortcut = shortcutsRef.current;
      if (key === "n") {
        event.preventDefault();
        shortcut.newTask();
      } else if (key === "i" && routeIsCore(useAppStore.getState().activeRoute, "chat")) {
        event.preventDefault();
        setInspectorOpen((value) => !value);
      } else if (key === ",") {
        event.preventDefault();
        shortcut.openSettings();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [setCommandPaletteOpen]);

  const setCommandBusy = useCallback((command: string, busy: boolean) => {
    setBusyCommands((current) => {
      const next = new Set(current);
      if (busy) next.add(command);
      else next.delete(command);
      return next;
    });
  }, []);

  const runSnapshotCommand = async <T,>(command: DesktopCommand, args?: T) => {
    setCommandBusy(command, true);
    setError(null);
    try {
      const nextSnapshot = await invoke<AppSnapshot>(command, args as Record<string, unknown> | undefined);
      startTransition(() => setSnapshot(nextSnapshot));
      return nextSnapshot;
    } catch (nextError) {
      setError(nextError instanceof Error ? nextError.message : `Command ${command} failed.`);
      throw nextError;
    } finally {
      setCommandBusy(command, false);
    }
  };

  const busyCommand = Array.from(busyCommands).pop() ?? null;
  const toggleInspector = useCallback(() => setInspectorOpen((value) => !value), []);
  const loadContextRoots = useCallback(() => invoke<ContextRootOption[]>("list_context_roots"), []);
  const runUiAction = (action: Promise<unknown>) => {
    void action.catch((nextError) => setError(errorMessage(nextError)));
  };

  const pluginMainViews = useMemo(
    () =>
      (plugins?.installed ?? []).flatMap((plugin) =>
        plugin.enabled ? plugin.contributes.views.map((view) => ({ plugin, view })) : [],
      ),
    [plugins?.installed],
  );


  const navigateToRoute = useCallback((route: AppRoute) => {
    if (sameRoute(activeRoute, route)) return true;
    if (route.kind === "core" && route.page === "settings") setSettingsEntry("general");
    setActiveRoute(route);
    return true;
  }, [activeRoute, setActiveRoute]);

  const {
    selectedAuthConfig,
    authConfigOptions,
    authConfigIdDraft,
    setAuthConfigIdDraft,
    authProviderDraft,
    antigravityAuthStatus,
    authLoginPending,
    cancelAuthPolling,
    refreshAuthStatusOnOpen,
    scopeDrafts,
    setScopeDrafts,
    codexAuthStatus,
    authNameDraft,
    authBaseUrlDraft,
    authDefaultModelDraft,
    authModelsDraft,
    codexHomeDraft,
    codexFollowDraft,
    setAuthNameDraft,
    setAuthBaseUrlDraft,
    setAuthDefaultModelDraft,
    setAuthModelsDraft,
    setCodexHomeDraft,
    setCodexFollowDraft,
    handleRefreshAuth,
    handleSaveAuthSettings,
    handleStartLogin,
    handleScopeSave,
    apiKeyDraft,
    setApiKeyDraft,
    apiKeyEnvDraft,
    setApiKeyEnvDraft,
    canDeleteProvider,
    handleAddProvider,
    handleDeleteProvider,
  } = useSettingsDrafts({
    settings,
    selectedScope,
    runSnapshotCommand,
    setCommandBusy,
    setError,
  });

  const {
    agentDraft,
    setAgentDraft,
    handleCreateAgent,
    handleSaveAgent,
    handleDeleteAgent,
  } = useAgentDraft({
    agentApps,
    pluginManifests,
    settings,
    selectedAgentId,
    selectedAuthConfig,
    runSnapshotCommand,
    setActiveRoute,
    setSelectedAgentId,
  });

  const {
    currentParentId,
    commandItems,
    handleCreateSession,
    handleOpenSession,
    handleInstallPlugin,
    handleInstallLocalPlugin,
    handleUninstallPlugin,
    handleEnablePlugin,
    handleDisablePlugin,
  } = useWorkspaceCommands({
    workspace,
    pluginMainViews,
    theme,
    runSnapshotCommand,
    setActiveRoute: navigateToRoute,
    setTheme,
    onToggleInspector: toggleInspector,
  });

  shortcutsRef.current = {
    newTask: () => runUiAction(handleCreateSession(currentParentId)),
    openSettings: () => {
      navigateToRoute(coreRoute("settings"));
    },
  };

  function handleSidebarResizeStart(event: ReactPointerEvent<HTMLDivElement>) {
    if (sidebarCollapsed) {
      return;
    }
    event.preventDefault();
    const startX = event.clientX;
    const startWidth = sidebarWidth;
    setSidebarResizing(true);

    const handlePointerMove = (moveEvent: PointerEvent) => {
      setSidebarWidth(clampSidebarWidth(startWidth + moveEvent.clientX - startX));
    };
    const handlePointerUp = () => {
      setSidebarResizing(false);
      window.removeEventListener("pointermove", handlePointerMove);
      window.removeEventListener("pointerup", handlePointerUp);
    };

    window.addEventListener("pointermove", handlePointerMove);
    window.addEventListener("pointerup", handlePointerUp);
  }

  if (!workspace || !settings || !plugins) {
    return (
      <BootstrapState
        error={error}
        backendStatus={backendStatus}
        onRetry={() => runUiAction(backendDesktop.retry())}
      />
    );
  }

  const activePluginView =
    activeRoute.kind === "pluginView"
      ? pluginMainViews.find(
          ({ plugin, view }) => plugin.identifier === activeRoute.pluginId && view.id === activeRoute.viewId,
        ) ?? null
      : null;
  const workerWorkbench = activeRoute.kind === "worker" ? pluginMainViews.find(item => item.plugin.identifier === activeRoute.owner) : undefined;
  const canOpenArtifact = (owner: string, artifact: TaskArtifact) =>
    pluginMainViews.some(({ plugin, view }) => plugin.identifier === owner && view.id === artifact.viewId);
  const openArtifact = (owner: string, artifact: TaskArtifact) => {
    if (canOpenArtifact(owner, artifact)) {
      // Opening a result should focus it again even if this view is already open.
      setActiveRoute(pluginViewRoute(owner, artifact.viewId, { ...artifact.target }, workspace.activeSessionId ?? undefined));
    }
  };
  async function openPluginConversation(pluginId: string, target: PluginViewTarget, message?: string) {
    const object = { pluginId, ...target };
    const sourceSessionId = activeRoute.kind === "pluginView" && activeRoute.pluginId === pluginId
      ? activeRoute.sourceSessionId : undefined;
    const existing = await invoke<number | null>("capability_conversation", { input: { object, sourceSessionId } });
    const sessionId = existing ?? await handleCreateSession(currentParentId);
    if (sessionId == null) return;
    await invoke("capability_focus", { input: { sessionId, object } });
    if (existing != null) await handleOpenSession(existing);
    if (message?.trim()) await runSnapshotCommand("run_session_turn", { input: { sessionId, text: message, object } });
  }
  const activeCorePage = activeRoute.kind === "core" ? activeRoute.page : null;
  const chatOpen = activeCorePage === "chat";
  const delegatedThreads = chatOpen ? threads.filter(thread => thread.parent === workspace.activeSessionId) : [];
  // The sidebar is one global state: expanded on every page, or collapsed to the rail.
  const panelVisible = !sidebarCollapsed;
  const activeSessionNode =
    workspace.activeSessionId != null
      ? workspace.nodes.find((node) => node.sessionId === workspace.activeSessionId) ?? null
      : null;
  const leadWidth = panelVisible ? sidebarWidth : TITLEBAR_COLLAPSED_LEAD;
  const shellStyle = {
    "--panel-width": `${panelVisible ? sidebarWidth : 0}px`,
  } as CSSProperties;
  const activeAgentName =
    agentApps.find((agent) => agent.id === (activeLatestTurn?.agentAppId ?? activeSessionAgentId))?.name ?? null;
  // Sign-in providers known to be signed out; the composer flags a model that depends on one.
  const signedOutProviders: ProviderKind[] = [];
  if (codexAuthStatus && !codexAuthStatus.authenticated) signedOutProviders.push("codex_login");
  if (antigravityAuthStatus && !antigravityAuthStatus.authenticated) signedOutProviders.push("antigravity_login");
  const showRunTurn =
    chatOpen && activeLatestTurn && activeLatestTurn.status !== "completed" ? activeLatestTurn : null;
  const navigation = {
    activeRoute,
    pluginViews: pluginMainViews,
    workerThreads: threads,
    workerOwners: [...new Set([
      ...Object.keys(directory).filter(owner => directory[owner].length),
      ...threads.map(thread => thread.owner),
    ])],
    onRouteChange: navigateToRoute,
    onManagePlugins: () => {
      if (navigateToRoute(coreRoute("settings"))) setSettingsEntry("plugins");
    },
    onCreateSession: () => runUiAction(handleCreateSession(currentParentId)),
    onCommandOpen: () => setCommandPaletteOpen(true),
  };

  return (
    <div
      className="app-shell flex h-[100dvh] min-h-[100dvh] max-h-[100dvh] flex-col overflow-hidden text-[var(--text)]"
      style={shellStyle}
    >
      <WindowTitlebar
        leadWidth={leadWidth}
        panelVisible={panelVisible}
        activeLabel={
          (activeRoute.kind === "worker" ? threads.find(s => s.id === activeRoute.id)?.title ?? t("Worker conversation") : activePluginView?.view.title) ??
          (chatOpen ? displaySessionTitle(activeSessionNode?.name) : t("Settings"))
        }
        runTurn={showRunTurn}
        actions={<TaskCenter ready={backendStatus.state === "ready"} />}
        inspectorAvailable={chatOpen}
        inspectorOpen={inspectorOpen}
        onToggleInspector={() => setInspectorOpen((value) => !value)}
        onTogglePanel={() => setSidebarCollapsed((value) => !value)}
      />
      {backendStatus.state !== "ready" ? (
        <BackendBanner
          status={backendStatus}
          onRetry={() => runUiAction(backendDesktop.retry())}
        />
      ) : null}
      {error ? (
        <div className="border-y border-[var(--danger-line)] bg-[var(--danger-soft)] px-4 py-2" role="alert">
          <div className="flex items-start gap-3 text-[13px] text-[var(--text-strong)]">
            <AlertTriangle className="mt-0.5 size-4 shrink-0 text-[var(--danger)]" />
            <span className="min-w-0 flex-1 break-words">{error}</span>
            <button
              type="button"
              className="rounded-[var(--radius-control)] p-1 text-[var(--text-muted)] hover:bg-[var(--fill-hover)] hover:text-[var(--text-strong)] focus-visible:outline-none focus-visible:shadow-[var(--focus-ring)]"
              aria-label={t("Dismiss error")}
              onClick={() => setError(null)}
            >
              <X className="size-4" />
            </button>
          </div>
        </div>
      ) : null}

      <div
        className={cn(
          "flex min-h-0 flex-1 overflow-hidden",
          sidebarResizing && "cursor-col-resize select-none",
        )}
      >
        {panelVisible ? (
          <div className="flex min-h-0 shrink-0" style={{ width: "var(--panel-width)" }}>
            <Sidebar
              {...navigation}
              resizing={sidebarResizing}
              width={sidebarWidth}
              workspaceName={workspaceInfo?.name ?? t("Workspace")}
              workspacePath={workspaceInfo?.path ?? t("Local workspace")}
              workspaceNodes={workspace.nodes}
              activeSessionId={workspace.activeSessionId}
              activeAgentName={activeAgentName}
              activeLatestTurn={activeLatestTurn}
              runtime={runtime}
              health={runtimeHealth(backendStatus, runtime?.isRunning ?? false)}
              theme={theme}
              onThemeChange={setTheme}
              onResizeStart={handleSidebarResizeStart}
              onResizeBy={(delta) => setSidebarWidth((value) => clampSidebarWidth(value + delta))}
              onOpenSession={(sessionId) => runUiAction(handleOpenSession(sessionId))}
              onOpenWorkspace={() => runUiAction(workspaceDesktop.open())}
            />
          </div>
        ) : (
          <AppRail {...navigation} runtimeIsRunning={runtime?.isRunning ?? false} />
        )}

        <main className="app-main flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
          {delegatedThreads.length > 0 && <nav className="worker-delegates" aria-label={t("Delegated workers")}>
            {delegatedThreads.map(thread => {
              const artifact = thread.latest?.artifact;
              return <div key={thread.id} className="worker-delegate">
                <button onClick={() => navigateToRoute({ kind: "worker", owner: thread.owner, id: thread.id })}>
                  <span>{thread.title}</span>
                  {thread.latest && <small>{workerStatus(thread.latest.status)}{thread.latest.step ? ` · ${thread.latest.step}` : ""}</small>}
                </button>
                {artifact && canOpenArtifact(thread.owner, artifact) && (
                  <button aria-label={t("Open result: {title}", { title: artifact.title })} onClick={() => openArtifact(thread.owner, artifact)}>
                    <ArrowUpRight size={14} aria-hidden="true" />
                    <span>{artifact.title}</span>
                  </button>
                )}
              </div>;
            })}
          </nav>}
          <div className="flex min-h-0 flex-1 overflow-hidden">
            <PluginViews
              views={pluginMainViews}
              active={activeRoute.kind === "pluginView" && activePluginView ? activeRoute : null}
              theme={theme}
              onOpenConversation={openPluginConversation}
            />
            {activePluginView && directory[activePluginView.plugin.identifier]?.length > 0 && <PluginConversations key={activePluginView.plugin.identifier}
              owner={activePluginView.plugin.identifier} threads={threads.filter(s => s.owner === activePluginView.plugin.identifier)} roles={directory[activePluginView.plugin.identifier]}
              onParent={id => runUiAction(handleOpenSession(id))}
              onOpenArtifact={artifact => openArtifact(activePluginView.plugin.identifier, artifact)} />}
            {activeRoute.kind === "worker" ? <WorkerChat key={activeRoute.owner + activeRoute.id} id={activeRoute.id} owner={activeRoute.owner}
              roles={directory[activeRoute.owner] ?? []}
              onOpenArtifact={workerWorkbench && (artifact => openArtifact(activeRoute.owner, artifact))}
              onWorkbench={workerWorkbench && (() => navigateToRoute(pluginViewRoute(workerWorkbench.plugin.identifier, workerWorkbench.view.id)))} onOpen={id => navigateToRoute({...activeRoute,id})} onParent={id => runUiAction(handleOpenSession(id))} /> : activeCorePage === "chat" ? (
              <ChatRoute
                onOpenArtifact={openArtifact}
                draft={draft}
                composerImages={composerImages}
                busyCommand={busyCommand}
                retryMessageId={retryMessageId}
                setDraft={setDraft}
                setComposerImages={setComposerImages}
                setRetryMessageId={setRetryMessageId}
                runSnapshotCommand={runSnapshotCommand}
                onError={setError}
                onCreateSession={() => handleCreateSession(currentParentId)}
                onOpenSettings={(target) => {
                  if (navigateToRoute(coreRoute("settings"))) setSettingsEntry(target);
                }}
                inspectorOpen={inspectorOpen}
                onCloseInspector={() => setInspectorOpen(false)}
                signedOutProviders={signedOutProviders}
              />
            ) : activePluginView ? null : (
              <SettingsRoute
                initialSection={settingsEntry}
                onBackToApp={() => navigateToRoute(coreRoute("chat"))}
                theme={theme}
                workspacePath={workspaceInfo?.path ?? t("Local workspace")}
                busyCommand={busyCommand}
                agentDraft={agentDraft}
                authConfigOptions={authConfigOptions}
                authConfigIdDraft={authConfigIdDraft}
                setAuthConfigIdDraft={setAuthConfigIdDraft}
                authProviderDraft={authProviderDraft}
                antigravityAuthStatus={antigravityAuthStatus}
                authLoginPending={authLoginPending}
                cancelAuthPolling={cancelAuthPolling}
                refreshAuthStatusOnOpen={refreshAuthStatusOnOpen}
                codexAuthStatus={codexAuthStatus}
                authNameDraft={authNameDraft}
                authBaseUrlDraft={authBaseUrlDraft}
                authDefaultModelDraft={authDefaultModelDraft}
                authModelsDraft={authModelsDraft}
                codexHomeDraft={codexHomeDraft}
                codexFollowDraft={codexFollowDraft}
                selectedScope={selectedScope}
                scopeDrafts={scopeDrafts}
                setAgentDraft={setAgentDraft}
                setAuthNameDraft={setAuthNameDraft}
                setAuthBaseUrlDraft={setAuthBaseUrlDraft}
                setAuthDefaultModelDraft={setAuthDefaultModelDraft}
                setAuthModelsDraft={setAuthModelsDraft}
                setCodexHomeDraft={setCodexHomeDraft}
                setCodexFollowDraft={setCodexFollowDraft}
                setSelectedScope={setSelectedScope}
                setScopeDrafts={setScopeDrafts}
                onThemeChange={setTheme}
                onOpenWorkspace={() => runUiAction(workspaceDesktop.open())}
                onCreateAgent={() => runUiAction(handleCreateAgent())}
                onDeleteAgent={() => runUiAction(handleDeleteAgent())}
                onSaveAgent={() => runUiAction(handleSaveAgent())}
                onRefreshAuth={() => runUiAction(handleRefreshAuth())}
                onSaveAuth={() => runUiAction(handleSaveAuthSettings())}
                onStartLogin={() => runUiAction(handleStartLogin())}
                apiProvider={{
                  apiKeyDraft,
                  setApiKeyDraft,
                  apiKeyEnvDraft,
                  setApiKeyEnvDraft,
                  canDelete: canDeleteProvider,
                  onAdd: (kind) => runUiAction(handleAddProvider(kind)),
                  onDelete: () => runUiAction(handleDeleteProvider()),
                }}
                onScopeSave={() => runUiAction(handleScopeSave())}
                onSelectAgent={setSelectedAgentId}
                onReloadPlugins={() =>
                  runUiAction(
                    runSnapshotCommand("reload_plugins").then(async (snapshot) => {
                      await pluginRuntime.reloadChanged();
                      pluginRuntime.sync(snapshot.plugins.installed);
                    }),
                  )
                }
                onInstallPlugin={(pluginId) => runUiAction(handleInstallPlugin(pluginId))}
                onInstallLocalPlugin={(manifestPath, devUrl) =>
                  runUiAction(handleInstallLocalPlugin(manifestPath, devUrl))
                }
                onUninstallPlugin={(plugin) => runUiAction(handleUninstallPlugin(plugin))}
                onEnablePlugin={(pluginId) => runUiAction(handleEnablePlugin(pluginId))}
                onDisablePlugin={(pluginId) => runUiAction(handleDisablePlugin(pluginId))}
                onLoadContextRoots={loadContextRoots}
              />
            )}
          </div>
        </main>
      </div>
      <CommandPalette
        open={commandPaletteOpen}
        items={[...commandItems,...threads.map(s => ({id:"worker-"+s.id,group:"task" as const,label:s.title,detail:s.owner,icon:null,action:()=>navigateToRoute({kind:"worker",owner:s.owner,id:s.id})}))]}
        onClose={() => setCommandPaletteOpen(false)}
      />
    </div>
  );
}


export default App;
