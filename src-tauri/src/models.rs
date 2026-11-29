use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Chapter {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub created_time: u64,
    #[serde(default)]
    pub updated_time: u64,
    /// 日记条目对应的日期（`YYYY-MM-DD`）。普通书章节为空，不写入元数据。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    pub chapters: Vec<Chapter>,
}

fn default_schema_version() -> u32 {
    1
}

/// 书的形态：普通书按章节树组织，日记本按日期组织。
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum BookKind {
    #[default]
    Book,
    Diary,
}

fn is_book_kind(kind: &BookKind) -> bool {
    *kind == BookKind::Book
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BookMeta {
    pub title: String,
    /// 书库格式版本；旧书缺失时按 1 处理，并在下次保存时写回
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 书的形态；旧书缺失时按普通书处理，普通书不写入该字段
    #[serde(default, skip_serializing_if = "is_book_kind")]
    pub kind: BookKind,
    #[serde(default)]
    pub created_time: u64,
    #[serde(default)]
    pub updated_time: u64,
    pub chapters: Vec<Chapter>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BookInfo {
    pub title: String,
    pub path: String,
    #[serde(default)]
    pub kind: BookKind,
    #[serde(default)]
    pub created_time: u64,
    #[serde(default)]
    pub updated_time: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CommitInfo {
    pub hash: String,
    pub short_hash: String,
    pub message: String,
    pub author: String,
    pub email: String,
    pub timestamp: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RepoFileStatus {
    pub path: String,
    pub code: String,
    pub staged: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct RepoState {
    pub initialized: bool,
    pub branch: Option<String>,
    pub detached: bool,
    pub remote_url: Option<String>,
    pub tracking: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub dirty: Vec<RepoFileStatus>,
    pub conflicted: Vec<String>,
    pub head: Option<CommitInfo>,
    pub recent_commits: Vec<CommitInfo>,
    /// 最近一次 fetch 成功的秒级时间戳（取自 `.git/FETCH_HEAD` 的修改时间）。
    pub last_sync_at: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BookIdentity {
    pub local_name: Option<String>,
    pub local_email: Option<String>,
    pub global_name: Option<String>,
    pub global_email: Option<String>,
    pub effective_name: Option<String>,
    pub effective_email: Option<String>,
    /// `book` | `global` | `none`
    pub source: String,
}

#[derive(Debug, Serialize, Clone)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActivityItem {
    Commit {
        hash: String,
        short_hash: String,
        message: String,
        author: String,
        email: String,
        timestamp: u64,
    },
    Event {
        timestamp: u64,
        event: String,
        detail: String,
        result: String,
        code: Option<String>,
    },
}

/// 单个文件相对 HEAD 的文本差异。
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct FileDiff {
    pub path: String,
    pub diff: String,
    pub binary: bool,
    pub truncated: bool,
}

/// 书籍内容诊断问题。
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Problem {
    pub kind: String,
    /// `error` | `warning`
    pub severity: String,
    /// 英文兜底文案；界面按 kind 本地化。
    pub message: String,
    pub detail: Option<String>,
    pub chapter_id: Option<String>,
    pub chapter_title: Option<String>,
    /// 相对书籍根目录的文件路径。
    pub file: Option<String>,
    pub line: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BookProblems {
    pub book_path: String,
    pub book_title: String,
    pub problems: Vec<Problem>,
}

/// 书架卡片用的轻量仓库状态，不读取提交历史。
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RepoSummary {
    pub path: String,
    pub initialized: bool,
    /// 不含冲突的未提交文件数。
    pub dirty: u32,
    pub conflicted: u32,
    pub ahead: u32,
    pub behind: u32,
    pub has_remote: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MigrationItem {
    pub old_id: String,
    pub new_id: String,
    pub title: String,
    pub file: String,
    /// 元数据里的原始 created_time（毫秒）。
    pub created_time: u64,
    /// 生成 UUID v7 实际使用的时间（毫秒）。
    pub used_time: u64,
    pub fallback_time: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MigrationReport {
    pub book_path: String,
    pub dry_run: bool,
    pub items: Vec<MigrationItem>,
    /// created_time 缺失或异常、退回当前时间的旧 id。
    pub fallback_ids: Vec<String>,
    /// 文件缺失、本次无法迁移的旧 id。
    pub skipped_missing_files: Vec<String>,
    pub skipped_v7: usize,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AssetMigrationItem {
    pub old_name: String,
    pub new_name: String,
    pub size: u64,
    /// 文件系统里的原始创建时间（毫秒）。
    pub created_time: u64,
    /// 生成 UUID v7 实际使用的时间（毫秒）。
    pub used_time: u64,
    pub fallback_time: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AssetMigrationReport {
    pub book_path: String,
    pub dry_run: bool,
    pub items: Vec<AssetMigrationItem>,
    /// 时间无法读取、退回当前时间的旧文件名。
    pub fallback_names: Vec<String>,
    pub skipped_v7: usize,
    /// 正文引用被改写的章节文件数
    pub updated_chapters: usize,
}

/// 全局自动提交规则；配置里缺失的字段按默认值处理。
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct AutoCommitSettings {
    /// 自动提交总开关。
    pub enabled: bool,
    /// 定时提交间隔（分钟）；0 表示关闭定时。
    pub interval_minutes: u32,
    /// 切换章节时提交。
    pub on_chapter_switch: bool,
    /// 退出书籍时提交。
    pub on_exit: bool,
    /// 未推送的自动提交是否 amend 到上一条。
    pub amend_unpushed: bool,
}

impl Default for AutoCommitSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_minutes: 10,
            on_chapter_switch: true,
            on_exit: true,
            amend_unpushed: true,
        }
    }
}

impl AutoCommitSettings {
    /// 约束取值范围，避免手工改配置写入异常值。
    pub fn normalized(mut self) -> Self {
        self.interval_minutes = self.interval_minutes.min(120);
        self
    }
}

/// 前后端版本握手信息。
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BackendInfo {
    pub version: String,
    /// 每新增或变更一个命令都要递增，前端据此判断二进制是否过旧。
    pub api_level: u32,
    /// 当前可执行文件的构建时间（Unix 秒）。
    pub built_at: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SearchLine {
    pub line: usize,
    pub text: String,
}

pub fn flatten_chapters(chapters: &[Chapter]) -> Vec<&Chapter> {
    let mut result = Vec::new();
    for ch in chapters {
        result.push(ch);
        result.extend(flatten_chapters(&ch.chapters));
    }
    result
}
