use crate::composer::Composer;
use crate::plugin_host::{valid_component, PluginHost};
use crate::theme::{self, Cat};
use crate::ui;
use gpui::{div, prelude::*, px, rgb, Context, Entity, SharedString, Window};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::sync::LazyLock;
use tokio::runtime::Handle;

pub const ID: &str = "daily.writer";
const LEASE: &str = "writer.mutation.lock.v1";
const BUSY: &str = "另一个 Writer 操作正在保存，请稍后重试。";
const RANK_STEP: f64 = 1024.;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    id: String,
    title: String,
    schema_version: u32,
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    volumes: Vec<Volume>,
    #[serde(default)]
    chapters: Vec<Chapter>,
}

#[derive(Clone, Deserialize)]
struct Volume {
    id: String,
    rank: f64,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chapter {
    id: String,
    title: String,
    volume_id: String,
    rank: f64,
}

#[derive(Clone)]
struct Document {
    project: String,
    chapter: Chapter,
    base: Option<String>,
}

pub struct Writer {
    host: PluginHost,
    background: Handle,
    editor: Entity<Composer>,
    title: Entity<Composer>,
    works: Vec<Project>,
    opened: Option<Project>,
    document: Option<Document>,
    busy: bool,
    error: Option<String>,
}

impl Writer {
    pub fn new(host: PluginHost, background: Handle, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| Composer::field(14, "章节正文", cx).on_paper());
        let title = cx.new(|cx| Composer::field(1, "作品名称", cx));
        let mut writer = Self {
            host,
            background,
            editor,
            title,
            works: Vec::new(),
            opened: None,
            document: None,
            busy: false,
            error: None,
        };
        writer.load(cx);
        writer
    }

    pub fn dirty(&self, cx: &gpui::App) -> bool {
        self.document.as_ref().is_some_and(|document| {
            document.base.as_deref().unwrap_or_default() != self.editor.read(cx).text()
        })
    }

    fn can_leave(&mut self, cx: &mut Context<Self>) -> bool {
        if self.busy {
            return false;
        }
        if self.dirty(cx) {
            self.error = Some("先保存或放弃当前章节的修改。".into());
            cx.notify();
            return false;
        }
        self.error = None;
        true
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if !self.can_leave(cx) {
            return;
        }
        self.busy = true;
        let host = self.host.clone();
        let query = self.background.spawn(async move {
            let mut work = Vec::new();
            let listing = host.directory("projects").await?;
            for batch in listing.entries.chunks(12) {
                let mut pending = tokio::task::JoinSet::new();
                for entry in batch
                    .iter()
                    .filter(|entry| entry.is_directory && valid_component(&entry.name))
                {
                    let host = host.clone();
                    let id = entry.name.clone();
                    pending.spawn(async move {
                        let project = host
                            .read_json::<Project>(&format!("projects/{id}/project.json"))
                            .await
                            .ok()?;
                        (project.id == id).then_some(project)
                    });
                }
                while let Some(project) = pending.join_next().await {
                    if let Ok(Some(project)) = project {
                        work.push(project);
                    }
                }
            }
            work.sort_by_key(|project| std::cmp::Reverse(project.updated_at));
            Ok::<_, String>(work)
        });
        cx.spawn(async move |entity, cx| {
            let result = query
                .await
                .map_err(|e| e.to_string())
                .and_then(|result| result);
            let _ = entity.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(works) => view.works = works,
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open(&mut self, project: Project, cx: &mut Context<Self>) {
        if !self.can_leave(cx) {
            return;
        }
        if project.schema_version != 3 {
            self.error = Some("此作品需要先升级到 Writer v3 格式。".into());
            cx.notify();
            return;
        }
        self.document = None;
        self.opened = Some(project);
        cx.notify();
    }

    fn chapter(&mut self, chapter: Chapter, cx: &mut Context<Self>) {
        if !self.can_leave(cx) || !valid_component(&chapter.id) {
            return;
        }
        let Some(project) = &self.opened else {
            return;
        };
        let project = project.id.clone();
        let host = self.host.clone();
        self.busy = true;
        let request = self.background.spawn(async move {
            let base = chapter_text(&host, &project, &chapter.id).await?;
            Ok::<_, String>(Document {
                project,
                chapter,
                base,
            })
        });
        cx.spawn(async move |entity, cx| {
            let result = request
                .await
                .map_err(|e| e.to_string())
                .and_then(|result| result);
            let _ = entity.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(document) => {
                        let content = document.base.clone().unwrap_or_default();
                        view.editor
                            .update(cx, |editor, cx| editor.set_text(content, cx));
                        view.document = Some(document);
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn create_project(&mut self, cx: &mut Context<Self>) {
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
        self.run_creation(cx, async move {
            host.with_lease(LEASE, 120_000, BUSY, async || {
                let id = format!("writer-{}", uuid::Uuid::new_v4());
                let now = chrono::Utc::now().timestamp_millis();
                let raw = json!({
                    "schemaVersion": 3, "id": id, "slug": id, "title": title,
                    "genre": "长篇小说", "audience": "中文读者", "targetLength": "长篇连载", "language": "中文",
                    "volumes": [{"id": "volume-main", "title": "正文", "rank": RANK_STEP, "summary": ""}],
                    "chapters": [], "createdAt": now / 1000, "updatedAt": now
                });
                let project = write_project(&host, &id, raw).await?;
                // The existing project index repairs itself by scanning directories for projects.
                Ok((project, None))
            }).await
        });
    }

    fn create_chapter(&mut self, cx: &mut Context<Self>) {
        if !self.can_leave(cx) {
            return;
        }
        let Some(project) = &self.opened else {
            return;
        };
        let id = project.id.clone();
        let host = self.host.clone();
        self.run_creation(cx, async move {
            host.with_lease(LEASE, 120_000, BUSY, async || {
                let mut raw = load_project(&host, &id).await?;
                let project: Project = serde_json::from_value(raw.clone()).map_err(|error| error.to_string())?;
                let (volume_id, rank) = next_chapter_rank(&project);
                if project.volumes.is_empty() {
                    raw["volumes"] = json!([{"id": volume_id, "title": "正文", "rank": RANK_STEP, "summary": ""}]);
                }
                if raw["chapters"].is_null() {
                    raw["chapters"] = json!([]);
                }
                let chapters = raw["chapters"].as_array_mut().ok_or("章节目录格式无效。")?;
                if chapters.len() >= 20_000 {
                    return Err("此作品已达到 Writer 的章节数量上限。".into());
                }
                let chapter_id = format!("chapter-{}", uuid::Uuid::new_v4());
                let now = chrono::Utc::now();
                let chapter = json!({
                    "id": chapter_id, "volumeId": volume_id, "title": format!("第 {} 章", chapters.len() + 1),
                    "summary": "", "status": "draft", "rank": rank, "povCharacterId": null, "storyNodeIds": [],
                    "wordCount": 0, "contentHash": derived("").1, "targetWords": 0, "notes": "", "updatedAt": now.timestamp(),
                });
                let selected = serde_json::from_value(chapter.clone()).map_err(|error| error.to_string())?;
                chapters.push(chapter);
                touch_project(&mut raw, now.timestamp_millis());
                let project = write_project(&host, &id, raw).await?;
                Ok((project, Some(Document { project: id, chapter: selected, base: None })))
            }).await
        });
    }

    fn run_creation(
        &mut self,
        cx: &mut Context<Self>,
        action: impl Future<Output = Result<(Project, Option<Document>), String>> + Send + 'static,
    ) {
        self.busy = true;
        let request = self.background.spawn(action);
        cx.spawn(async move |entity, cx| {
            let result = request
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = entity.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok((project, document)) => {
                        view.works.retain(|entry| entry.id != project.id);
                        view.works.insert(0, project.clone());
                        view.opened = Some(project);
                        view.document = document;
                        view.editor.update(cx, |editor, cx| editor.clear(cx));
                        view.title.update(cx, |title, cx| title.clear(cx));
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.busy || !self.dirty(cx) {
            return;
        }
        let Some(document) = self.document.clone() else {
            return;
        };
        let body = self.editor.read(cx).text().to_owned();
        let host = self.host.clone();
        self.busy = true;
        self.error = None;
        let request = self.background.spawn(async move {
            host.with_lease(LEASE, 120_000, BUSY, async || {
                save_chapter(&host, &document, &body).await
            })
            .await?;
            Ok::<_, String>(body)
        });
        cx.spawn(async move |entity, cx| {
            let result = request
                .await
                .map_err(|e| e.to_string())
                .and_then(|result| result);
            let _ = entity.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(body) => {
                        if let Some(document) = &mut view.document {
                            document.base = Some(body);
                        }
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

async fn chapter_text(
    host: &PluginHost,
    project: &str,
    chapter: &str,
) -> Result<Option<String>, String> {
    host.read_optional_text(&format!("projects/{project}/chapters/{chapter}.md"))
        .await
}

async fn load_project(host: &PluginHost, id: &str) -> Result<Value, String> {
    let metadata: Value = host
        .read_json(&format!("projects/{id}/project.json"))
        .await?;
    if metadata["id"] != id || metadata["schemaVersion"] != 3 {
        return Err("Writer 项目格式已变化。".into());
    }
    Ok(metadata)
}

async fn write_project(host: &PluginHost, id: &str, metadata: Value) -> Result<Project, String> {
    let project = serde_json::from_value(metadata.clone()).map_err(|error| error.to_string())?;
    host.write_text(
        &format!("projects/{id}/project.json"),
        &metadata.to_string(),
    )
    .await?;
    Ok(project)
}

fn touch_project(project: &mut Value, timestamp_ms: i64) {
    let previous = project["updatedAt"].as_i64().unwrap_or(0);
    project["updatedAt"] = json!(timestamp_ms.max(previous.saturating_add(1)));
}

async fn save_chapter(host: &PluginHost, document: &Document, body: &str) -> Result<(), String> {
    let project = &document.project;
    let chapter_id = &document.chapter.id;
    let current = chapter_text(host, project, chapter_id).await?;
    if current != document.base && current.as_deref() != Some(body) {
        return Err("章节已在别处修改。请保留当前草稿并重新打开章节。".into());
    }
    let mut metadata = load_project(host, project).await?;
    let chapter = metadata["chapters"]
        .as_array_mut()
        .and_then(|chapters| {
            chapters
                .iter_mut()
                .find(|chapter| chapter["id"] == *chapter_id)
        })
        .ok_or("章节已被移除。当前草稿仍保留。")?;
    let now = chrono::Utc::now();
    let (word_count, hash) = derived(body);
    chapter["wordCount"] = json!(word_count);
    chapter["contentHash"] = json!(hash);
    chapter["updatedAt"] = json!(now.timestamp());
    touch_project(&mut metadata, now.timestamp_millis());
    host.write_text(
        &format!("projects/{project}/chapters/{chapter_id}.md"),
        body,
    )
    .await?;
    // On retry the body may already match even if writing the metadata previously failed.
    write_project(host, project, metadata).await?;
    Ok(())
}

fn ordered_chapters(project: &Project) -> Vec<Chapter> {
    let ranks: HashMap<_, _> = project
        .volumes
        .iter()
        .map(|volume| (&volume.id, volume.rank))
        .collect();
    let volume_rank =
        |chapter: &Chapter| ranks.get(&chapter.volume_id).copied().unwrap_or_default();
    let mut chapters = project.chapters.clone();
    chapters.sort_by(|left, right| {
        volume_rank(left)
            .total_cmp(&volume_rank(right))
            .then_with(|| left.rank.total_cmp(&right.rank))
    });
    chapters
}

fn next_chapter_rank(project: &Project) -> (String, f64) {
    let volume = project
        .volumes
        .iter()
        .max_by(|left, right| left.rank.total_cmp(&right.rank));
    let volume_id = volume.map_or("volume-main", |volume| volume.id.as_str());
    let last_rank = project
        .chapters
        .iter()
        .filter(|chapter| chapter.volume_id == volume_id)
        .map(|chapter| chapter.rank)
        .max_by(f64::total_cmp)
        .unwrap_or_default();
    (
        volume_id.to_owned(),
        (last_rank / RANK_STEP).floor() * RANK_STEP + RANK_STEP,
    )
}

fn derived(body: &str) -> (usize, String) {
    static IMAGES: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?m)^[ \t]*!\[[^\]\n]*\]\(image:[A-Za-z0-9_-]+\)[ \t]*(?:\r?\n|$)")
            .unwrap()
    });
    static CJK: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}]").unwrap()
    });
    static WORDS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[\p{L}\p{N}]+(?:['’_-][\p{L}\p{N}]+)*").unwrap());
    let text = IMAGES.replace_all(body, "");
    let word_count =
        CJK.find_iter(&text).count() + WORDS.find_iter(&CJK.replace_all(&text, " ")).count();
    let (mut h1, mut h2) = (0xdeadbeef_u32, 0x41c6ce57_u32);
    for code in text.encode_utf16() {
        h1 = (h1 ^ u32::from(code)).wrapping_mul(2_654_435_761);
        h2 = (h2 ^ u32::from(code)).wrapping_mul(1_597_334_677);
    }
    h1 = (h1 ^ (h1 >> 16)).wrapping_mul(2_246_822_507)
        ^ (h2 ^ (h2 >> 13)).wrapping_mul(3_266_489_909);
    h2 = (h2 ^ (h2 >> 16)).wrapping_mul(2_246_822_507)
        ^ (h1 ^ (h1 >> 13)).wrapping_mul(3_266_489_909);
    let hash = (u64::from(h2 & 2_097_151) << 32) | u64::from(h1);
    (
        word_count,
        format!(
            "{}{}",
            base36(hash),
            base36(text.encode_utf16().count() as u64)
        ),
    )
}

fn base36(mut number: u64) -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut format = Vec::new();
    loop {
        format.push(char::from(ALPHABET[(number % 36) as usize]));
        number /= 36;
        if number == 0 {
            break;
        }
    }
    format.into_iter().rev().collect()
}

impl Render for Writer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::t();
        let opened_id = self.opened.as_ref().map(|project| project.id.clone());
        let chapter_id = self
            .document
            .as_ref()
            .map(|document| document.chapter.id.clone());
        let navigation = div()
            .id("writer-navigation")
            .w(px(280.))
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
                    .children(self.works.iter().map(|project| {
                        let selected = project.clone();
                        ui::nav_row(
                            SharedString::from(format!("book:{}", project.id)),
                            opened_id.as_deref() == Some(project.id.as_str()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(project.title.clone()),
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.open(selected.clone(), cx)),
                        )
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
                            ui::key("writer-create-work", "新建作品")
                                .px(px(12.))
                                .on_click(cx.listener(|this, _, _, cx| this.create_project(cx))),
                        ),
                )
            })
            .when_some(self.opened.as_ref(), |view, project| {
                view.child(ui::rule()).child(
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
                                .child(ui::label(project.title.clone())),
                        )
                        .children(ordered_chapters(project).into_iter().enumerate().map(
                            |(index, chapter)| {
                                let current = chapter_id.as_deref() == Some(chapter.id.as_str());
                                let title = chapter.title.clone();
                                ui::nav_row(
                                    SharedString::from(format!("chapter:{}", chapter.id)),
                                    current,
                                )
                                .child(
                                    div()
                                        .w(px(24.))
                                        .flex_none()
                                        .font_family(theme::MONO)
                                        .text_size(px(11.))
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(rgb(t.ink_2))
                                        .child((index + 1).to_string()),
                                )
                                .child(div().flex_1().min_w_0().truncate().child(title))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| this.chapter(chapter.clone(), cx),
                                ))
                            },
                        ))
                        .child(
                            div().pl(px(44.)).pt(px(8.)).child(
                                ui::link("writer-create-chapter", "新章节 ›").on_click(
                                    cx.listener(|this, _, _, cx| this.create_chapter(cx)),
                                ),
                            ),
                        ),
                )
            });
        let mut content = div()
            .id("writer-content")
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(16.))
            .px(px(24.))
            .py(px(20.))
            .border_l_1()
            .border_color(rgb(t.plate_line))
            .overflow_y_scroll();
        if let Some(error) = &self.error {
            content = content.child(ui::error(error.clone()));
        }
        if self.busy {
            content = content.child(ui::working("writer-busy", "WORKING"));
        }
        if let Some(document) = &self.document {
            content = content
                .child(
                    ui::paper()
                        .flex()
                        .flex_col()
                        .gap(px(16.))
                        .px(px(48.))
                        .py(px(40.))
                        .child(
                            div()
                                .text_size(px(24.))
                                .line_height(px(32.))
                                .font_weight(gpui::FontWeight::BOLD)
                                .child(document.chapter.title.clone()),
                        )
                        .when(!self.busy, |view| {
                            view.child(div().text_size(px(16.)).child(self.editor.clone()))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(
                            ui::dyed("writer-save", "保存正文")
                                .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                        )
                        .child(ui::key("writer-reset", "放弃编辑").on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(document) =
                                    this.document.as_ref().filter(|_| !this.busy)
                                {
                                    this.editor.update(cx, |editor, cx| {
                                        editor
                                            .set_text(document.base.clone().unwrap_or_default(), cx)
                                    });
                                    this.error = None;
                                    cx.notify();
                                }
                            }),
                        )),
                );
        } else if !self.busy {
            content = content.child(ui::empty("选择或新建一个章节"));
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                ui::workbench_header(Cat::Lilac, "Writer").child(
                    ui::key("writer-reload", "刷新作品")
                        .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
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
    fn chapter_derivations_match_writer_v3() {
        assert_eq!(
            derived("春日🙂\n![图](image:A)\nAI agent’s log"),
            (5, "1m9qp4h4zlj".into())
        );
    }

    #[test]
    fn fractional_ranks_survive_loading_and_determine_chapter_order() {
        let project: Project = serde_json::from_value(json!({
            "id": "book", "title": "Book", "schemaVersion": 3,
            "volumes": [{"id": "first", "rank": 1.5}, {"id": "second", "rank": 1.75}],
            "chapters": [
                {"id": "c", "title": "C", "volumeId": "second", "rank": 1},
                {"id": "b", "title": "B", "volumeId": "first", "rank": 0.25},
                {"id": "a", "title": "A", "volumeId": "first", "rank": 0.125}
            ]
        }))
        .unwrap();
        assert_eq!(
            ordered_chapters(&project)
                .into_iter()
                .map(|chapter| chapter.id)
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert_eq!(next_chapter_rank(&project), ("second".into(), 1024.));
    }
}
