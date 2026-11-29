use crate::composer::Composer;
use crate::plugin_host::{valid_component, PluginHost};
use crate::theme::{self, Cat};
use crate::ui;
use chrono::Utc;
use gpui::{div, prelude::*, px, rgb, Context, Entity, SharedString, Window};
use serde::Deserialize;
use serde_json::{json, Value};
use std::future::Future;
use tokio::runtime::Handle;
use uuid::Uuid;

const PROJECT_PREFIX: &str = "studio.project.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Head {
    id: String,
    title: String,
    updated_at: i64,
}

#[derive(Deserialize)]
struct Project {
    id: String,
    title: String,
    episodes: Vec<Episode>,
    production: Option<Production>,
    #[serde(default)]
    proposals: Vec<Proposal>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Proposal {
    id: String,
    kind: String,
    scene_id: String,
    #[serde(default)]
    applied: bool,
    #[serde(default)]
    content: Value,
}

#[derive(Deserialize)]
struct Episode {
    title: String,
    scenes: Vec<Scene>,
}

#[derive(Deserialize)]
struct Scene {
    id: String,
    title: String,
    script: String,
    shots: Vec<Shot>,
}

#[derive(Deserialize)]
struct Shot {
    label: String,
    seconds: f64,
    visual: String,
}

#[derive(Deserialize)]
struct Production {
    stage: String,
    message: String,
    #[serde(default)]
    status: String,
}

enum Outcome {
    Index(Vec<Head>),
    Project(Project, Option<String>),
    Created(Project, Head),
}

pub struct ShortDrama {
    host: PluginHost,
    background: Handle,
    title: Entity<Composer>,
    script: Entity<Composer>,
    heads: Vec<Head>,
    project: Option<Project>,
    selected: Option<String>,
    busy: bool,
    error: Option<String>,
}

impl ShortDrama {
    pub fn new(host: PluginHost, background: Handle, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            host,
            background,
            title: cx.new(|cx| Composer::field(1, "新作品名称", cx)),
            script: cx.new(|cx| Composer::field(16, "场景剧本", cx).on_paper()),
            heads: Vec::new(),
            project: None,
            selected: None,
            busy: false,
            error: None,
        };
        view.refresh(cx);
        view
    }

    fn current_scene(&self) -> Option<&Scene> {
        self.project
            .as_ref()?
            .episodes
            .iter()
            .flat_map(|episode| &episode.scenes)
            .find(|scene| Some(&scene.id) == self.selected.as_ref())
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn has_unsaved_changes(&self, cx: &gpui::App) -> bool {
        self.current_scene()
            .is_some_and(|scene| scene.script != self.script.read(cx).text())
    }

    fn can_leave(&mut self, cx: &mut Context<Self>) -> bool {
        if self.busy {
            return false;
        }
        if self.has_unsaved_changes(cx) {
            self.error = Some("请先保存或放弃当前场景的修改。".into());
            cx.notify();
            return false;
        }
        self.error = None;
        true
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let host = self.host.clone();
        self.run(cx, async move {
            let stored = host.list_storage().await?;
            let mut heads: Vec<Head> = stored
                .into_iter()
                .filter_map(|(key, value)| {
                    let id = key.strip_prefix(PROJECT_PREFIX)?;
                    let head: Head = serde_json::from_value(value).ok()?;
                    (id == head.id && valid_component(id)).then_some(head)
                })
                .collect();
            heads.sort_by_key(|item| std::cmp::Reverse(item.updated_at));
            Ok(Outcome::Index(heads))
        });
    }

    fn open(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.can_leave(cx) {
            return;
        }
        let host = self.host.clone();
        self.run(cx, async move {
            let (_, data) = read_project(&host, &id).await?;
            Ok(Outcome::Project(decode(data)?, None))
        });
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if !self.can_leave(cx) {
            return;
        }
        let title = self.title.read(cx).text().trim().to_owned();
        if title.is_empty() {
            self.error = Some("请输入作品名称。".into());
            cx.notify();
            return;
        }
        let host = self.host.clone();
        self.run(cx, async move {
            let (project, head) = publish(&host, new_project(&title), Value::Null).await?;
            Ok(Outcome::Created(project, head))
        });
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.busy || !self.has_unsaved_changes(cx) {
            return;
        }
        let (Some(project), Some(scene)) = (&self.project, self.current_scene()) else {
            return;
        };
        let project = project.id.clone();
        let scene_id = scene.id.clone();
        let base = scene.script.clone();
        let script = self.script.read(cx).text().to_owned();
        let host = self.host.clone();
        self.run(cx, async move {
            let (head, mut raw) = read_project(&host, &project).await?;
            ensure_production_idle(&host, &mut raw).await?;
            patch_script(&mut raw, &scene_id, &base, &script)?;
            let (project, _) = publish(&host, raw, head).await?;
            Ok(Outcome::Project(project, Some(scene_id)))
        });
    }

    fn run(
        &mut self,
        cx: &mut Context<Self>,
        action: impl Future<Output = Result<Outcome, String>> + Send + 'static,
    ) {
        self.busy = true;
        self.error = None;
        let request = self.background.spawn(action);
        cx.spawn(async move |entity, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = entity.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(Outcome::Index(heads)) => view.heads = heads,
                    Ok(Outcome::Project(project, selected)) => {
                        view.show_project(project, selected, cx)
                    }
                    Ok(Outcome::Created(project, head)) => {
                        view.heads.insert(0, head);
                        view.show_project(project, None, cx);
                        view.title.update(cx, |field, cx| field.clear(cx));
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn show_project(&mut self, project: Project, selected: Option<String>, cx: &mut Context<Self>) {
        self.selected = selected.or_else(|| {
            project
                .episodes
                .iter()
                .flat_map(|episode| &episode.scenes)
                .next()
                .map(|scene| scene.id.clone())
        });
        self.project = Some(project);
        self.reset_editor(cx);
    }

    fn reset_editor(&mut self, cx: &mut Context<Self>) {
        let content = self
            .current_scene()
            .map_or_else(String::new, |scene| scene.script.clone());
        self.script
            .update(cx, |editor, cx| editor.set_text(content, cx));
        self.error = None;
        cx.notify();
    }

    fn run_ai_job(&mut self, kind: &'static str, label: &'static str, cx: &mut Context<Self>) {
        if !self.can_leave(cx) {
            return;
        }
        let (Some(project), Some(scene)) = (&self.project, self.current_scene()) else {
            return;
        };
        let project_id = project.id.clone();
        let scene_id = scene.id.clone();
        let host = self.host.clone();
        self.run(cx, async move {
            host.run_task(
                "studio.job",
                label,
                &project_id,
                Some(&format!("studio:{project_id}")),
                json!({
                    "projectId": project_id,
                    "sceneId": scene_id,
                    "kind": kind,
                }),
            )
            .await?;
            let (_, data) = read_project(&host, &project_id).await?;
            Ok(Outcome::Project(decode(data)?, Some(scene_id)))
        });
    }

    fn run_production(&mut self, cx: &mut Context<Self>) {
        if !self.can_leave(cx) {
            return;
        }
        let Some(project) = &self.project else {
            return;
        };
        let project_id = project.id.clone();
        let selected = self.selected.clone();
        let host = self.host.clone();
        self.run(cx, async move {
            host.run_task(
                "studio.production",
                "自动制片",
                &project_id,
                Some(&format!("studio:{project_id}")),
                json!({
                    "projectId": project_id,
                    "options": { "generateImages": false },
                }),
            )
            .await?;
            let (_, data) = read_project(&host, &project_id).await?;
            Ok(Outcome::Project(decode(data)?, selected))
        });
    }

    fn decide_proposal(&mut self, proposal_id: String, apply: bool, cx: &mut Context<Self>) {
        if !self.can_leave(cx) {
            return;
        }
        let Some(project) = &self.project else {
            return;
        };
        let project_id = project.id.clone();
        let selected = self.selected.clone();
        let host = self.host.clone();
        self.run(cx, async move {
            let (head, mut raw) = read_project(&host, &project_id).await?;
            ensure_production_idle(&host, &mut raw).await?;
            let proposal = raw["proposals"]
                .as_array_mut()
                .and_then(|list| list.iter_mut().find(|item| item["id"] == proposal_id))
                .ok_or("未找到此提案。")?;
            let kind = proposal["kind"].as_str().unwrap_or("").to_owned();
            let scene_id = proposal["sceneId"].as_str().unwrap_or("").to_owned();
            let content = proposal["content"].clone();
            proposal["applied"] = json!(true);
            if apply {
                if let Some(scene) = raw["episodes"]
                    .as_array_mut()
                    .into_iter()
                    .flatten()
                    .filter_map(|ep| ep["scenes"].as_array_mut())
                    .flatten()
                    .find(|scene| scene["id"] == scene_id)
                {
                    if kind == "script" {
                        if let Some(script) = content["script"].as_str() {
                            scene["script"] = json!(script);
                        }
                    } else if kind == "storyboard" {
                        if let Some(staging) = content["staging"].as_str() {
                            scene["staging"] = json!(staging);
                        }
                        if let Some(light) = content["light"].as_str() {
                            scene["light"] = json!(light);
                        }
                        if content["shots"].is_array() {
                            scene["shots"] = content["shots"].clone();
                        }
                    }
                }
            }
            let (project, _) = publish(&host, raw, head).await?;
            Ok(Outcome::Project(project, selected))
        });
    }
}

async fn read_project(host: &PluginHost, id: &str) -> Result<(Value, Value), String> {
    let head = host.storage(&format!("{PROJECT_PREFIX}{id}")).await?;
    let path = head
        .get("path")
        .and_then(Value::as_str)
        .ok_or("找不到此作品。")?;
    if head["id"] != id || !path.starts_with(&format!("projects/{id}/revisions/")) {
        return Err("作品文件索引无效。".into());
    }
    let raw: Value = host.read_json(path).await?;
    if raw["schemaVersion"] != 1 || raw["id"] != id || raw["revision"] != head["revision"] {
        return Err("作品版本与文件索引不匹配。".into());
    }
    Ok((head, raw))
}

async fn ensure_production_idle(host: &PluginHost, raw: &mut Value) -> Result<(), String> {
    let Some(production) = raw.get_mut("production") else {
        return Ok(());
    };
    let status = production["status"].as_str();
    let external = production["waitReason"] == "external";
    if status == Some("running") || (status == Some("waiting") && !external) {
        let task_id = production["taskId"].as_str().ok_or("制片任务缺少 ID。")?;
        let task: Value = host.call("tasks.get", json!({"taskId": task_id})).await?;
        production["status"] = match task["status"].as_str() {
            Some("queued" | "running" | "cancelling" | "waiting_input") => {
                return Err("自动制片正在运行，请先在任务列表中停止后再编辑。".into());
            }
            Some("completed") => json!("completed"),
            _ => json!("failed"),
        };
    }
    Ok(())
}

fn patch_script(raw: &mut Value, scene_id: &str, base: &str, script: &str) -> Result<(), String> {
    let scene = raw["episodes"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter_map(|episode| episode["scenes"].as_array_mut())
        .flatten()
        .find(|scene| scene["id"] == scene_id)
        .ok_or("此场景已被移除，当前草稿仍保留。")?;
    if scene["script"] != base && scene["script"] != script {
        return Err("剧本已在其他窗口更新，当前草稿仍保留。".into());
    }
    scene["script"] = json!(script);
    for segment in raw["segments"].as_array_mut().into_iter().flatten() {
        if segment["sceneId"] == scene_id {
            segment["stale"] = json!(true);
        }
    }
    Ok(())
}

async fn publish(
    host: &PluginHost,
    mut raw: Value,
    previous: Value,
) -> Result<(Project, Head), String> {
    let revision = previous["revision"]
        .as_u64()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or("作品版本号超出有效范围。")?;
    let updated_at = Utc::now().timestamp_millis();
    raw["revision"] = json!(revision);
    raw["updatedAt"] = json!(updated_at);
    let project: Project = decode(raw.clone())?;
    let path = format!(
        "projects/{}/revisions/{revision}-{}.json",
        project.id,
        Uuid::new_v4()
    );
    let head = json!({
        "id": project.id, "title": project.title, "revision": revision, "updatedAt": updated_at, "path": path
    });
    host.write_text(&path, &raw.to_string()).await?;
    let swapped = host
        .compare_and_swap(
            &format!("{PROJECT_PREFIX}{}", project.id),
            previous,
            Some(head.clone()),
        )
        .await?;
    if !swapped {
        let _ = host.remove_file(&path).await;
        return Err("作品刚被其他操作更新，请重试。".into());
    }
    let head = decode(head)?;
    Ok((project, head))
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

fn new_project(title: &str) -> Value {
    json!({
        "schemaVersion": 1, "id": format!("film-{}", Uuid::new_v4()), "title": title, "revision": 0,
        "format": "shortfilm", "aspect": "16:9", "style": "真人写实，自然光线", "brief": "", "budget": null,
        "episodes": [{
            "id": format!("episode-{}", Uuid::new_v4()), "title": "第 1 集",
            "scenes": [{
                "id": format!("scene-{}", Uuid::new_v4()), "title": "场景 1", "script": "",
                "staging": "", "light": "", "shots": []
            }]
        }],
        "assets": [], "segments": [], "takes": [], "selections": {}, "issues": [], "subtitles": [], "proposals": []
    })
}

impl Render for ShortDrama {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let opened = self.project.as_ref().map(|project| project.id.clone());
        let navigation = div()
            .id("drama-navigation")
            .w(px(264.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(16.))
            .px(px(16.))
            .py(px(20.))
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(4.))
                    .child(div().h(px(24.)).pl(px(12.)).child(ui::label("作品 WORKS")))
                    .children(self.heads.iter().map(|head| {
                        let id = head.id.clone();
                        ui::nav_row(
                            SharedString::from(format!("drama-{id}")),
                            opened.as_deref() == Some(id.as_str()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(head.title.clone()),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.open(id.clone(), cx)))
                    })),
            )
            .when(!self.busy, |view| {
                view.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_1().min_w_0().child(self.title.clone()))
                        .child(
                            ui::key("drama-create", "新建作品")
                                .px(px(12.))
                                .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
                        ),
                )
            })
            .when_some(self.project.as_ref(), |view, project| {
                view.child(ui::rule())
                    .children(project.episodes.iter().map(|episode| {
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .gap(px(4.))
                            .child(
                                div()
                                    .h(px(24.))
                                    .pl(px(12.))
                                    .truncate()
                                    .child(ui::label(episode.title.clone())),
                            )
                            .children(episode.scenes.iter().map(|scene| {
                                let id = scene.id.clone();
                                ui::nav_row(
                                    SharedString::from(format!("drama-scene-{id}")),
                                    Some(&id) == self.selected.as_ref(),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(scene.title.clone()),
                                )
                                .child(ui::mono(format!("{}", scene.shots.len())))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if this.can_leave(cx) {
                                            this.selected = Some(id.clone());
                                            this.reset_editor(cx);
                                        }
                                    },
                                ))
                            }))
                    }))
            });
        let content = div()
            .id("drama-script-panel")
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(16.))
            .px(px(24.))
            .py(px(20.))
            .border_l_1()
            .border_color(rgb(t.plate_line))
            .overflow_y_scroll()
            .when(self.busy, |view| {
                view.child(ui::working("drama-busy", "WORKING"))
            })
            .when_some(self.error.clone(), |view, error| {
                view.child(ui::error(error))
            })
            .when_some(
                self.project
                    .as_ref()
                    .and_then(|project| project.production.as_ref()),
                |view, job| {
                    let running = job.status == "running";
                    view.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(ui::cat_square(Cat::Mustard, 12.))
                            .when(running, |row| row.child(ui::led(t.loom_active)))
                            .child(ui::label(format!("制片 · {}", job.stage)))
                            .child(ui::muted(job.message.clone()).flex_1().min_w_0()),
                    )
                },
            )
            .when_some(self.current_scene(), |view, scene| {
                view.child(ui::heading(scene.title.clone()))
                    .when(!self.busy, |view| {
                        view.child(
                            ui::paper()
                                .px(px(32.))
                                .py(px(24.))
                                .text_size(px(15.))
                                .child(self.script.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(8.))
                                .child(
                                    ui::dyed("script-save", "保存剧本")
                                        .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                                )
                                .child(
                                    ui::key("script-reset", "放弃编辑").on_click(
                                        cx.listener(|this, _, _, cx| this.reset_editor(cx)),
                                    ),
                                )
                                .child(ui::key("drama-ai-script", "AI 剧本提案").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.run_ai_job("script", "AI 剧本提案", cx)
                                    }),
                                ))
                                .child(ui::key("drama-ai-board", "AI 分镜提案").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.run_ai_job("storyboard", "AI 分镜提案", cx)
                                    }),
                                ))
                                .child(ui::key("drama-gen-boards", "生成故事板").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.run_ai_job("boards", "生成故事板图片", cx)
                                    }),
                                )),
                        )
                    })
                    .when_some(self.project.as_ref(), |view, project| {
                        let pending: Vec<Proposal> = project
                            .proposals
                            .iter()
                            .filter(|prop| !prop.applied && prop.scene_id == scene.id)
                            .cloned()
                            .collect();
                        if pending.is_empty() {
                            return view;
                        }
                        view.child(ui::label(format!(
                            "待审阅提案 PROPOSALS · {}",
                            pending.len()
                        )))
                        .children(pending.into_iter().map(|proposal| {
                            let apply_id = proposal.id.clone();
                            let dismiss_id = proposal.id.clone();
                            let heading = match proposal.kind.as_str() {
                                "script" => "剧本提案",
                                "storyboard" => "分镜提案",
                                _ => "审片提案",
                            };
                            let preview: String = if proposal.kind == "script" {
                                proposal.content["script"]
                                    .as_str()
                                    .unwrap_or("")
                                    .chars()
                                    .take(240)
                                    .collect()
                            } else if proposal.kind == "storyboard" {
                                let count =
                                    proposal.content["shots"].as_array().map_or(0, Vec::len);
                                format!(
                                    "共 {count} 个镜头 · 站位：{}",
                                    proposal.content["staging"].as_str().unwrap_or("")
                                )
                            } else {
                                let issues =
                                    proposal.content["issues"].as_array().map_or(0, Vec::len);
                                format!("发现 {issues} 项审片意见")
                            };
                            ui::paper()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .px(px(20.))
                                .py(px(16.))
                                .child(
                                    div()
                                        .text_size(px(15.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child(heading),
                                )
                                .child(div().text_size(px(13.)).line_height(px(20.)).child(preview))
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(8.))
                                        .when(
                                            matches!(
                                                proposal.kind.as_str(),
                                                "script" | "storyboard"
                                            ),
                                            |row| {
                                                row.child(
                                                    ui::dyed(
                                                        SharedString::from(format!(
                                                            "drama-apply-{apply_id}"
                                                        )),
                                                        "采用提案",
                                                    )
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.decide_proposal(
                                                            apply_id.clone(),
                                                            true,
                                                            cx,
                                                        )
                                                    })),
                                                )
                                            },
                                        )
                                        .child(
                                            ui::key(
                                                SharedString::from(format!(
                                                    "drama-dismiss-{dismiss_id}"
                                                )),
                                                "忽略",
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    this.decide_proposal(
                                                        dismiss_id.clone(),
                                                        false,
                                                        cx,
                                                    )
                                                }),
                                            ),
                                        ),
                                )
                        }))
                    })
                    .when(!scene.shots.is_empty(), |view| {
                        view.child(ui::label(format!("分镜 SHOTS · {}", scene.shots.len())))
                            .child(div().flex().flex_wrap().gap(px(16.)).children(
                                scene.shots.iter().map(|shot| {
                                    ui::paper()
                                        .w(px(208.))
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .h(px(32.))
                                                .px(px(12.))
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .font_family(theme::MONO)
                                                .text_size(px(11.))
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .text_color(rgb(ui::t().ink_3))
                                                .child(shot.label.clone())
                                                .child(format!("{}s", shot.seconds)),
                                        )
                                        .child(
                                            div()
                                                .px(px(12.))
                                                .pb(px(12.))
                                                .text_size(px(13.))
                                                .line_height(px(20.))
                                                .child(shot.visual.clone()),
                                        )
                                }),
                            ))
                    })
            })
            .when(
                !self.busy && self.project.is_some() && self.current_scene().is_none(),
                |view| view.child(ui::empty("选择一个场景")),
            )
            .when(!self.busy && self.project.is_none(), |view| {
                view.child(ui::empty("选择或新建一部作品"))
            });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                ui::workbench_header(Cat::Mustard, "短剧工坊")
                    .when(self.project.is_some() && !self.busy, |header| {
                        header.child(
                            ui::key("drama-production", "自动制片")
                                .on_click(cx.listener(|this, _, _, cx| this.run_production(cx))),
                        )
                    })
                    .child(
                        ui::key("drama-reload", "刷新作品")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(navigation)
                    .child(content),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_edit_preserves_other_scene_and_rejects_conflicting_script() {
        let mut project = new_project("短片");
        let id = project["episodes"][0]["scenes"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        project["segments"] = json!([
            {"sceneId": id, "stale": false, "prompt": "keep"}, {"sceneId": "other", "stale": false}
        ]);
        patch_script(&mut project, &id, "", "新剧本").unwrap();
        assert_eq!(
            project["segments"][0],
            json!({"sceneId": id, "stale": true, "prompt": "keep"})
        );
        assert_eq!(project["segments"][1]["stale"], false);
        assert!(patch_script(&mut project, &id, "", "冲突版本").is_err());
        assert_eq!(project["episodes"][0]["scenes"][0]["script"], "新剧本");
        assert!(decode::<Project>(project).is_ok());
    }
}
