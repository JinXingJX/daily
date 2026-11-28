use daily_app_protocol::{read_protocol_frame, FrameRead};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(20);
const REFRESH_INTERVAL: Duration = Duration::from_secs(120);

pub fn executable() -> Option<PathBuf> {
    let mut paths: Vec<_> = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).collect())
        .unwrap_or_default();
    #[cfg(windows)]
    {
        if let Some(root) = std::env::var_os("LOCALAPPDATA") {
            paths.push(PathBuf::from(root).join("Microsoft/WindowsApps"));
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            paths.push(PathBuf::from(home).join(".local/bin"));
        }
        paths.extend([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ]);
    }
    paths
        .into_iter()
        .map(|dir| dir.join(format!("codex{}", std::env::consts::EXE_SUFFIX)))
        .find(|path| path.is_file())
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    pub used_percent: f64,
    pub window_duration_mins: Option<u64>,
    pub resets_at: Option<u64>,
}

impl QuotaWindow {
    pub fn label(&self) -> String {
        match self.window_duration_mins {
            Some(300) => "5 小时".into(),
            Some(10_080) => "本周".into(),
            Some(minutes) if minutes % 60 == 0 => format!("{} 小时", minutes / 60),
            Some(minutes) => format!("{minutes} 分钟"),
            None => "额度".into(),
        }
    }
}

fn windows(body: &Value) -> Vec<QuotaWindow> {
    let limits = body
        .pointer("/rateLimitsByLimitId/codex")
        .filter(|value| value.is_object())
        .or_else(|| body.get("rateLimits").filter(|value| value.is_object()));
    let Some(limits) = limits else {
        return Vec::new();
    };
    ["primary", "secondary"]
        .into_iter()
        .filter_map(|key| serde_json::from_value::<QuotaWindow>(limits[key].clone()).ok())
        .filter(|window| (0.0..=100.0).contains(&window.used_percent))
        .collect()
}

pub async fn watch(
    executable: &Path,
    cwd: &Path,
    updates: &mpsc::Sender<Result<Vec<QuotaWindow>, String>>,
) -> Result<(), String> {
    let (_child, mut writer, mut reader) = start(executable, cwd)?;
    let (frames, mut incoming) = mpsc::channel(32);
    let reads = tokio::spawn(async move {
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            let result = read_message(&mut reader, &mut buffer).await;
            let stop = result.is_err();
            if frames.send(result).await.is_err() || stop {
                break;
            }
        }
    });
    let result = tokio::select! {
        result = communicate(&mut writer, &mut incoming, updates) => result,
        _ = updates.closed() => Ok(()),
    };
    reads.abort();
    result
}

async fn communicate(
    writer: &mut ChildStdin,
    incoming: &mut mpsc::Receiver<Result<Value, String>>,
    updates: &mpsc::Sender<Result<Vec<QuotaWindow>, String>>,
) -> Result<(), String> {
    send_initialize(writer).await?;
    wait_for_response(incoming, 1, "Codex 额度连接超时").await?;
    send(writer, json!({ "method": "initialized" })).await?;

    let mut interval = tokio::time::interval(REFRESH_INTERVAL);
    let mut id = 1_u64;
    let mut deadline = Box::pin(tokio::time::sleep(RPC_TIMEOUT));
    let mut pending = false;
    loop {
        tokio::select! {
            _ = interval.tick() => {
                id += 1;
                send(writer, json!({ "id": id, "method": "account/rateLimits/read" })).await?;
                deadline.as_mut().reset(tokio::time::Instant::now() + RPC_TIMEOUT);
                pending = true;
            }
            _ = &mut deadline, if pending => return Err("Codex 额度请求超时".into()),
            frame = incoming.recv() => {
                let frame = frame.ok_or("Codex 额度连接已断开")??;
                if frame["id"] == id {
                    pending = false;
                    let data = frame.get("result").map(windows).ok_or_else(|| "Codex 暂未提供账户额度".into());
                    if updates.send(data).await.is_err() { return Ok(()); }
                } else if frame["method"] == "account/rateLimits/updated"
                    && updates.send(Ok(windows(&frame["params"]))).await.is_err()
                {
                    return Ok(());
                }
            }
        }
    }
}

fn start(
    executable: &Path,
    cwd: &Path,
) -> Result<(Child, ChildStdin, BufReader<ChildStdout>), String> {
    let mut command = Command::new(executable);
    command
        .args(["app-server", "--listen", "stdio://"])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动 Codex App Server：{error}"))?;
    let writer = child.stdin.take().ok_or("Codex 未返回输入管道")?;
    let reader = BufReader::new(child.stdout.take().ok_or("Codex 未返回输出管道")?);
    Ok((child, writer, reader))
}

async fn read_message(
    reader: &mut BufReader<ChildStdout>,
    buffer: &mut Vec<u8>,
) -> Result<Value, String> {
    buffer.clear();
    match read_protocol_frame(reader, buffer, MAX_FRAME_BYTES).await {
        Ok(FrameRead::Complete) => {
            serde_json::from_slice(buffer).map_err(|e| format!("Codex 返回了无效数据：{e}"))
        }
        Ok(FrameRead::TooLarge) => Err("Codex 额度响应超过大小限制".into()),
        Ok(FrameRead::Eof) => Err("Codex 额度连接已断开".into()),
        Err(error) => Err(error.to_string()),
    }
}

async fn send_initialize(writer: &mut ChildStdin) -> Result<(), String> {
    send(writer, json!({
        "id": 1, "method": "initialize",
        "params": { "clientInfo": { "name": "daily", "title": "Daily", "version": env!("CARGO_PKG_VERSION") } },
    })).await
}

async fn wait_for_response(
    incoming: &mut mpsc::Receiver<Result<Value, String>>,
    id: u64,
    timeout: &str,
) -> Result<Value, String> {
    tokio::time::timeout(RPC_TIMEOUT, async {
        while let Some(frame) = incoming.recv().await {
            let frame = frame?;
            if frame["id"] == id {
                return frame
                    .get("result")
                    .cloned()
                    .ok_or_else(|| "Codex 拒绝了请求".to_string());
            }
        }
        Err("Codex 连接已断开".into())
    })
    .await
    .map_err(|_| timeout.to_owned())?
}

#[derive(Deserialize)]
pub struct Thread {
    pub id: String,
    pub name: Option<String>,
    #[serde(default)]
    pub preview: String,
}

pub async fn project_threads(cwd: &Path) -> Result<Vec<Thread>, String> {
    let executable = executable().ok_or("未找到 Codex CLI")?;
    let (_child, mut writer, mut reader) = start(&executable, cwd)?;
    let mut buffer = Vec::new();
    tokio::time::timeout(RPC_TIMEOUT, async {
        send_initialize(&mut writer).await?;
        loop {
            let frame = read_message(&mut reader, &mut buffer).await?;
            if frame["id"] == 1 {
                if frame.get("result").is_none() {
                    return Err("Codex 拒绝了历史连接".into());
                }
                break;
            }
        }
        send(&mut writer, json!({ "method": "initialized" })).await?;
        send(
            &mut writer,
            json!({
                "id": 2, "method": "thread/list",
                "params": { "cwd": cwd, "limit": 20, "archived": false },
            }),
        )
        .await?;
        loop {
            let mut frame = read_message(&mut reader, &mut buffer).await?;
            if frame["id"] == 2 {
                let list = frame
                    .pointer_mut("/result/data")
                    .ok_or("Codex 暂未提供项目会话")?;
                return serde_json::from_value(std::mem::take(list))
                    .map_err(|error| error.to_string());
            }
        }
    })
    .await
    .map_err(|_| "读取 Codex 项目会话超时")?
}

async fn send(writer: &mut ChildStdin, message: Value) -> Result<(), String> {
    let mut frame = serde_json::to_vec(&message).map_err(|error| error.to_string())?;
    frame.push(b'\n');
    writer
        .write_all(&frame)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_uses_its_own_bucket_and_keeps_nullable_fields() {
        let result = windows(&json!({
            "rateLimits": { "primary": { "usedPercent": 30 } },
            "rateLimitsByLimitId": {
                "other": { "primary": { "usedPercent": 50 } },
                "codex": {
                    "primary": { "usedPercent": 95, "windowDurationMins": 300, "resetsAt": 123 },
                    "secondary": null
                }
            }
        }));
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].used_percent, 95.0);
        assert_eq!(result[0].resets_at, Some(123));
    }
}
