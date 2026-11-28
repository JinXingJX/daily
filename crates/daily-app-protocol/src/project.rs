//! Canonical project file-tree and Git inspection wire DTOs shared by
//! `daily-desktop-runtime` and `daily-desktop-gpui`.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectFileEntry {
    pub name: String,
    pub relative_path: String,
    pub is_dir: bool,
    #[serde(default)]
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDirectoryView {
    #[serde(default)]
    pub root_path: String,
    pub relative_path: String,
    pub entries: Vec<ProjectFileEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectFileContentView {
    pub path: String,
    pub content: String,
    pub truncated: bool,
    #[serde(default)]
    pub bytes: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectGitFileChange {
    pub path: String,
    pub status: String,
    pub staged: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectGitChangesView {
    pub is_repo: bool,
    #[serde(default)]
    pub root_path: String,
    pub branch: Option<String>,
    pub files: Vec<ProjectGitFileChange>,
    pub diff: String,
    pub truncated: bool,
}
