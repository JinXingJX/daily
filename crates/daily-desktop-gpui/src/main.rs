#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod canvas;
mod codex;
mod composer;
mod execution_trace;
mod extension;
mod inbox;
mod journal;
mod log;
mod plugin_host;
mod plugin_registry;
mod preferences;
mod project;
mod settings;
mod short_drama;
mod sidecar;
mod surfaces;
mod terminal;
mod text;
mod theme;
mod timeline;
mod ui;
mod workspace;
mod writer;

use app::Daily;
use gpui::{px, size, App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions};
use std::path::PathBuf;
use tokio::runtime::Handle;

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("could not initialize Daily's background runtime");
    let background = runtime.handle().clone();
    let initial_workspace = std::env::args_os().nth(1).map(PathBuf::from);

    let application = gpui_platform::application();
    let reopen = background.clone();
    application.on_reopen(move |cx| {
        if cx.windows().is_empty() {
            let saved = preferences::saved_windows().into_iter().next();
            open_workspace(
                reopen.clone(),
                saved.map(|window| window.workspace),
                None,
                cx,
            );
        }
    });
    application.run(move |cx: &mut App| {
        cx.set_global(sidecar::WorkspaceRuntimes::default());
        cx.set_global(preferences::WindowStateSaver::new(&background));
        cx.set_global(app::WorkspaceOpener::new(open_workspace));
        let shutdown = background.clone();
        cx.on_app_quit(move |cx| {
            let workers = cx.global::<sidecar::WorkspaceRuntimes>().clone();
            let saver = cx.global::<preferences::WindowStateSaver>().clone();
            let stopped = shutdown.spawn(async move {
                saver.flush().await;
                workers.shutdown().await;
            });
            async move {
                let _ = stopped.await;
            }
        })
        .detach();
        match initial_workspace {
            Some(path) => open_workspace(background, Some(path), None, cx),
            None => {
                let saved = preferences::saved_windows();
                if saved.is_empty() {
                    open_workspace(background, None, None, cx);
                } else {
                    for window in saved {
                        let bounds = window.bounds(cx);
                        open_workspace(background.clone(), Some(window.workspace), bounds, cx);
                    }
                }
            }
        }
        cx.activate(true);
    });
}

fn open_workspace(
    background: Handle,
    workspace: Option<PathBuf>,
    bounds: Option<WindowBounds>,
    cx: &mut App,
) {
    let canonical = workspace.as_ref().and_then(|path| path.canonicalize().ok());
    let workspace = canonical.or(workspace);
    let bounds = bounds.unwrap_or_else(|| {
        WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(820.)), cx))
    });
    let title = workspace
        .as_ref()
        .and_then(|path| path.file_name())
        .map_or_else(
            || "Daily".into(),
            |name| format!("{} · Daily", name.to_string_lossy()),
        );
    if let Err(error) = cx.open_window(
        WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                ..Default::default()
            }),
            window_bounds: Some(bounds),
            ..Default::default()
        },
        move |window, cx| {
            let window_saver = cx.global::<preferences::WindowStateSaver>().clone();
            let entity = cx.new(|cx| {
                if let Some(path) = &workspace {
                    window_saver.schedule(path.clone(), window.window_bounds());
                }
                let bounds_saver = window_saver.clone();
                cx.observe_window_bounds(window, move |view: &mut Daily, window, _| {
                    if let Some(path) = view.workspace() {
                        bounds_saver.schedule(path.to_path_buf(), window.window_bounds());
                    }
                })
                .detach();
                Daily::new(background, workspace, cx)
            });
            let view = entity.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                view.update(cx, |view, cx| view.confirm_close(window, cx))
                    .unwrap_or(true)
            });
            entity
        },
    ) {
        log::error("window", "Could not open Daily window", error);
    }
}
