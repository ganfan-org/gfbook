use std::fs;
use std::path::{Path, PathBuf};

use tauri::{Emitter, Manager};
use uuid::Uuid;

use crate::book_fs::{
    chapter_file_path, create_chapter_file, current_timestamp, delete_chapter_file, load_meta,
    move_chapter as move_chapter_in_tree, move_chapter_down as move_chapter_down_in_tree,
    move_chapter_up as move_chapter_up_in_tree, read_chapter_file, remove_chapter_tree, save_meta, slugify,
    sort_diary_entries, validate_date, validate_diary_chapters, with_book_lock, write_chapter_file, CHAPTERS_DIR,
    META_FILE,
};
use crate::error::AppError;
use crate::models::{
    flatten_chapters, ActivityItem, AssetMigrationReport, AutoCommitSettings, BackendInfo, BookIdentity, BookInfo,
    BookKind, BookMeta, BookProblems, Chapter, CommitInfo, FileDiff, MigrationReport, RepoState, RepoSummary,
};

/// 前端要求的后端契约版本。新增或变更命令时递增。
pub const BACKEND_API_LEVEL: u32 = 10;
use crate::repo;

const CONFIG_FILE: &str = "gfbook-config.json";
/// 全局自动提交规则在配置文件中的键名。
const AUTO_COMMIT_CONFIG_KEY: &str = "auto_commit";
/// HTTPS 远程认证信息在配置文件中的键名。
const HTTPS_CONFIG_KEY: &str = "git_https";
/// Keychain 中的服务名与账号名。
const HTTPS_KEYCHAIN_SERVICE: &str = "org.ganfan.app.gfbook";
const HTTPS_KEYCHAIN_ACCOUNT: &str = "git_https_token";

/// 返回给前端的 HTTPS 凭据状态；不回传 token 本身。
#[derive(serde::Serialize)]
pub struct GitHttpsCredentialInfo {
    pub username: String,
    pub has_token: bool,
}

/// 从配置读取用户名和旧版明文 token（用于迁移到 Keychain）。
fn https_credential_from_config(config: &serde_json::Value) -> (String, String) {
    let section = config.get(HTTPS_CONFIG_KEY);
    let username = section
        .and_then(|value| value.get("username"))
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let token = section
        .and_then(|value| value.get("token"))
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    (username, token)
}

fn keychain_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(HTTPS_KEYCHAIN_SERVICE, HTTPS_KEYCHAIN_ACCOUNT)
        .map_err(|e| format!("Failed to open Keychain entry: {}", e))
}

fn keychain_get_token() -> Result<Option<String>, String> {
    match keychain_entry()?.get_password() {
        Ok(token) if !token.is_empty() => Ok(Some(token)),
        Ok(_) => Ok(None),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("Failed to read token from Keychain: {}", e)),
    }
}

fn keychain_set_token(token: &str) -> Result<(), String> {
    keychain_entry()?
        .set_password(token)
        .map_err(|e| format!("Failed to save token to Keychain: {}", e))
}

fn keychain_delete_token() -> Result<(), String> {
    match keychain_entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("Failed to delete token from Keychain: {}", e)),
    }
}

/// 启动时把 HTTPS 凭据载入进程内缓存，供 libgit2 回调使用。
/// 旧版本存在配置文件里的明文 token 会在这里迁移到 Keychain。
pub(crate) fn load_https_credential(app_handle: &tauri::AppHandle) -> Option<repo::HttpsCredential> {
    let mut config = load_config(app_handle).ok()?;
    let (username, legacy_token) = https_credential_from_config(&config);

    let token = match keychain_get_token() {
        Ok(Some(token)) => Some(token),
        Ok(None) if !legacy_token.is_empty() => {
            // 迁移旧配置：写入 Keychain 后从 JSON 中移除明文 token
            if keychain_set_token(&legacy_token).is_ok() {
                if let Some(section) = config.get_mut(HTTPS_CONFIG_KEY).and_then(|value| value.as_object_mut()) {
                    section.remove("token");
                    let _ = save_config(app_handle, &config);
                }
            }
            Some(legacy_token)
        }
        _ => None,
    }?;

    Some(repo::HttpsCredential {
        username: if username.is_empty() {
            "x-access-token".to_string()
        } else {
            username
        },
        token,
    })
}

fn load_auto_commit_settings(app_handle: &tauri::AppHandle) -> AutoCommitSettings {
    let config = load_config(app_handle).unwrap_or_default();
    config
        .get(AUTO_COMMIT_CONFIG_KEY)
        .and_then(|value| serde_json::from_value::<AutoCommitSettings>(value.clone()).ok())
        .unwrap_or_default()
        .normalized()
}

fn get_config_path(app_handle: &tauri::AppHandle) -> Result<PathBuf, String> {
    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data dir: {}", e))?;
    Ok(data_dir.join(CONFIG_FILE))
}

fn load_config(app_handle: &tauri::AppHandle) -> Result<serde_json::Value, String> {
    let config_path = get_config_path(app_handle)?;
    if config_path.exists() {
        let content = fs::read_to_string(&config_path).map_err(|e| format!("Failed to read config: {}", e))?;
        serde_json::from_str(&content).map_err(|e| format!("Failed to parse config: {}", e))
    } else {
        Ok(serde_json::json!({}))
    }
}

fn save_config(app_handle: &tauri::AppHandle, config: &serde_json::Value) -> Result<(), String> {
    let config_path = get_config_path(app_handle)?;
    // app_data_dir 首次使用时并不存在，必须先创建，否则 fs::write 会报 ENOENT
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {}", e))?;
    }
    let content = serde_json::to_string_pretty(config).map_err(|e| format!("Failed to serialize config: {}", e))?;
    fs::write(&config_path, &content).map_err(|e| format!("Failed to write config: {}", e))?;
    // 配置里可能含 HTTPS token，限制为仅当前用户可读写
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&config_path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn default_books_dir() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    // 开发构建使用独立书库，避免调试时的增删改污染日常使用的正式书库。
    if cfg!(debug_assertions) {
        let dir = PathBuf::from(home).join("gfbooks-dev");
        if let Err(err) = fs::create_dir_all(&dir) {
            eprintln!("Failed to create dev books dir {}: {}", dir.display(), err);
        }
        dir
    } else {
        PathBuf::from(home).join("gfbooks")
    }
}

fn read_book_list(app_handle: &tauri::AppHandle) -> Result<Vec<BookInfo>, String> {
    let config = load_config(app_handle).unwrap_or_default();
    let paths: Vec<String> = config
        .get("books")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();

    let mut books: Vec<BookInfo> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for p in &paths {
        let meta_path = PathBuf::from(p).join(META_FILE);
        if !meta_path.exists() {
            continue;
        }
        if let Ok(meta) = load_meta(p) {
            seen.insert(p.clone());
            books.push(BookInfo {
                title: meta.title,
                path: p.clone(),
                kind: meta.kind,
                created_time: meta.created_time,
                updated_time: meta.updated_time,
            });
        }
    }

    // Also scan default dir for any books not yet in config
    let default_dir = default_books_dir();
    if default_dir.exists() {
        if let Ok(entries) = fs::read_dir(&default_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let path_str = path.to_string_lossy().to_string();
                if seen.contains(&path_str) {
                    continue;
                }
                let meta_path = path.join(META_FILE);
                if !meta_path.exists() {
                    continue;
                }
                if let Ok(meta) = load_meta(&path_str) {
                    books.push(BookInfo {
                        title: meta.title,
                        path: path_str.clone(),
                        kind: meta.kind,
                        created_time: meta.created_time,
                        updated_time: meta.updated_time,
                    });
                    seen.insert(path_str);
                }
            }
        }
    }

    books.sort_by(|a, b| b.updated_time.cmp(&a.updated_time));
    Ok(books)
}

fn add_to_book_list(app_handle: &tauri::AppHandle, path: &str) -> Result<(), String> {
    let mut config = load_config(app_handle).unwrap_or_default();
    let mut books: Vec<String> = config
        .get("books")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    if !books.iter().any(|b| b == path) {
        books.push(path.to_string());
    }
    config["books"] = serde_json::json!(books);
    save_config(app_handle, &config)
}

fn remove_from_book_list(app_handle: &tauri::AppHandle, path: &str) -> Result<(), String> {
    let mut config = load_config(app_handle).unwrap_or_default();
    let mut books: Vec<String> = config
        .get("books")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    books.retain(|b| b != path);
    config["books"] = serde_json::json!(books);
    save_config(app_handle, &config)
}

#[tauri::command]
pub fn get_books_dir_info(_app_handle: tauri::AppHandle) -> Result<String, String> {
    let dir = default_books_dir();
    fs::create_dir_all(&dir).ok();
    Ok(dir.to_string_lossy().to_string())
}

#[tauri::command]
pub fn set_books_dir(app_handle: tauri::AppHandle, dir: String) -> Result<String, String> {
    let path = PathBuf::from(&dir);
    if !path.is_absolute() {
        return Err("Path must be absolute".to_string());
    }
    let mut config = load_config(&app_handle)?;
    config["books_dir"] = serde_json::json!(dir);
    save_config(&app_handle, &config)?;
    fs::create_dir_all(&path).map_err(|e| format!("Failed to create directory: {}", e))?;
    crate::logger::log_event(
        &app_handle,
        "set_books_dir",
        &format!("changed books directory to {}", dir),
    );
    Ok("".to_string())
}

#[tauri::command]
pub fn list_books(app_handle: tauri::AppHandle) -> Result<Vec<BookInfo>, String> {
    read_book_list(&app_handle)
}

/// 批量读取书架仓库状态。放到阻塞线程执行，避免 Git 扫描卡住界面。
#[tauri::command]
pub async fn get_repo_summaries(book_paths: Vec<String>) -> Vec<RepoSummary> {
    tauri::async_runtime::spawn_blocking(move || {
        book_paths.iter().map(|path| crate::repo::repo_summary(path)).collect()
    })
    .await
    .unwrap_or_default()
}

/// 扫描全库问题。目录来源与书架一致，但包含元数据解析失败的书籍。
#[tauri::command]
pub fn scan_library_problems(app_handle: tauri::AppHandle) -> Vec<BookProblems> {
    let mut result: Vec<BookProblems> = library_book_paths(&app_handle)
        .iter()
        .map(|path| crate::diagnostics::scan_book(path))
        .filter(|book| !book.problems.is_empty())
        .collect();
    result.sort_by(|a, b| a.book_title.to_lowercase().cmp(&b.book_title.to_lowercase()));
    result
}

#[tauri::command]
pub fn scan_book_problems(book_path: String) -> BookProblems {
    crate::diagnostics::scan_book(&book_path)
}

/// 前后端版本握手。前端通过 api_level 判断当前二进制是否与界面匹配。
#[tauri::command]
pub fn get_backend_info() -> BackendInfo {
    let built_at = std::env::current_exe()
        .and_then(|path| path.metadata())
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    BackendInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        api_level: BACKEND_API_LEVEL,
        built_at,
    }
}

fn library_book_paths(app_handle: &tauri::AppHandle) -> Vec<String> {
    let config = load_config(app_handle).unwrap_or_default();
    let mut paths: Vec<String> = config
        .get("books")
        .and_then(|value| value.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|value| value.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let default_dir = default_books_dir();
    if default_dir.exists() {
        if let Ok(entries) = fs::read_dir(&default_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && path.join(META_FILE).exists() {
                    paths.push(path.to_string_lossy().to_string());
                }
            }
        }
    }

    let mut seen = std::collections::HashSet::new();
    paths.retain(|path| Path::new(path).join(META_FILE).exists() && seen.insert(path.clone()));
    paths
}

fn validate_folder_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("Folder name is empty".to_string());
    }
    if name.contains(|c: char| {
        c.is_ascii_control()
            || c == '/'
            || c == '\\'
            || c == ':'
            || c == '*'
            || c == '?'
            || c == '"'
            || c == '<'
            || c == '>'
            || c == '|'
    }) {
        return Err("Folder name contains invalid characters".to_string());
    }
    if name.starts_with('.') || name.ends_with('.') {
        return Err("Folder name cannot start or end with a dot".to_string());
    }
    if name.len() > 255 {
        return Err("Folder name too long".to_string());
    }
    Ok(())
}

#[tauri::command]
pub fn new_book(
    title: String,
    app_handle: tauri::AppHandle,
    book_dir: Option<String>,
    kind: Option<BookKind>,
) -> Result<BookInfo, String> {
    let folder_name = slugify(&title);
    let book_path = match &book_dir {
        Some(dir) => {
            let p = PathBuf::from(dir);
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                validate_folder_name(name)?;
            }
            p
        }
        None => default_books_dir().join(&folder_name),
    };

    if book_path.exists() {
        return Err(format!("Book '{}' already exists", title));
    }

    let path_str = book_path.to_string_lossy().to_string();

    let now = current_timestamp();
    let kind = kind.unwrap_or_default();
    let meta = BookMeta {
        title: title.clone(),
        schema_version: 1,
        kind,
        created_time: now,
        updated_time: now,
        chapters: vec![],
    };

    with_book_lock(&path_str, || {
        fs::create_dir_all(&book_path).map_err(|e| crate::error::io_error("Failed to create book directory", e))?;

        let meta_content = serde_yaml::to_string(&meta)
            .map_err(|e| AppError::new("E_META", "Failed to serialize meta").with_detail(e.to_string()))?;
        fs::write(book_path.join(META_FILE), &meta_content)
            .map_err(|e| crate::error::io_error("Failed to write meta file", e))?;

        fs::create_dir_all(book_path.join(CHAPTERS_DIR))
            .map_err(|e| crate::error::io_error("Failed to create chapters dir", e))?;
        Ok(())
    })?;

    // 新建书不自动初始化 Git；版本管理由用户在书籍设置中确认身份后启用。
    // 书已经落盘，登记失败不应让创建整体失败（默认目录会被 list_books 扫描到）
    if let Err(e) = add_to_book_list(&app_handle, &path_str) {
        eprintln!("Warning: failed to add book to config: {}", e);
    }

    crate::logger::log_book_event(&app_handle, "create_book", &format!("created '{}'", title), &path_str);

    Ok(BookInfo {
        title,
        path: path_str,
        kind,
        created_time: now,
        updated_time: now,
    })
}

#[tauri::command]
pub fn delete_book(book_path: String, app_handle: tauri::AppHandle) -> Result<(), String> {
    with_book_lock(&book_path, || {
        remove_from_book_list(&app_handle, &book_path)
            .map_err(|e| AppError::new("E_CONFIG", "Failed to update book list").with_detail(e))?;
        let path = PathBuf::from(&book_path);
        if path.exists() {
            fs::remove_dir_all(&path).map_err(|e| crate::error::io_error("Failed to delete book", e))?;
        }
        Ok(())
    })?;
    crate::logger::log_book_event(
        &app_handle,
        "delete_book",
        &format!("deleted '{}'", book_path),
        &book_path,
    );
    Ok(())
}

#[tauri::command]
pub fn rename_book(book_path: String, new_title: String, app_handle: tauri::AppHandle) -> Result<BookInfo, String> {
    let (meta, old_title) = with_book_lock(&book_path, || {
        let mut meta = load_meta(&book_path)?;
        let old_title = meta.title.clone();
        meta.title = new_title.clone();
        save_meta(&book_path, &meta)?;
        Ok((meta, old_title))
    })?;

    crate::logger::log_book_event(
        &app_handle,
        "rename_book",
        &format!("renamed '{}' to '{}'", old_title, meta.title),
        &book_path,
    );

    let path_str = PathBuf::from(&book_path).to_string_lossy().to_string();
    Ok(BookInfo {
        title: meta.title.clone(),
        path: path_str,
        kind: meta.kind,
        created_time: meta.created_time,
        updated_time: meta.updated_time,
    })
}

/// 把配置里的书籍路径从旧路径替换为新路径。
fn replace_book_path(app_handle: &tauri::AppHandle, old_path: &str, new_path: &str) -> Result<(), String> {
    let mut config = load_config(app_handle)?;
    if let Some(books) = config.get_mut("books").and_then(|value| value.as_array_mut()) {
        for entry in books.iter_mut() {
            if entry.as_str() == Some(old_path) {
                *entry = serde_json::json!(new_path);
            }
        }
    }
    save_config(app_handle, &config)
}

/// 重命名书籍在本地磁盘上的文件夹；只允许在同一父目录内改名。
#[tauri::command]
pub fn rename_book_folder(
    book_path: String,
    new_name: String,
    app_handle: tauri::AppHandle,
) -> Result<BookInfo, String> {
    let new_name = new_name.trim().to_string();
    validate_folder_name(&new_name)?;

    let old_path = PathBuf::from(&book_path);
    let parent = old_path
        .parent()
        .ok_or_else(|| "Cannot resolve book folder".to_string())?;
    let current_name = old_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string();

    if new_name == current_name {
        let meta = load_meta(&book_path)?;
        return Ok(BookInfo {
            title: meta.title,
            path: book_path,
            kind: meta.kind,
            created_time: meta.created_time,
            updated_time: meta.updated_time,
        });
    }

    let new_path = parent.join(&new_name);
    let new_path_str = new_path.to_string_lossy().to_string();
    if new_path.exists() {
        return Err(format!("Folder '{}' already exists", new_name));
    }

    with_book_lock(&book_path, || {
        if !old_path.join(META_FILE).exists() {
            return Err(AppError::new("E_NOT_BOOK", "Not a book directory"));
        }
        fs::rename(&old_path, &new_path).map_err(|e| crate::error::io_error("Failed to rename book folder", e))?;
        if let Err(error) = replace_book_path(&app_handle, &book_path, &new_path_str) {
            // 配置没写成功就把目录改回去，避免列表指向不存在的路径
            let _ = fs::rename(&new_path, &old_path);
            return Err(AppError::new("E_CONFIG", "Failed to update book list").with_detail(error));
        }
        Ok(())
    })
    .map_err(String::from)?;

    let meta = load_meta(&new_path_str)?;
    crate::logger::log_book_event(
        &app_handle,
        "rename_book_folder",
        &format!("renamed folder '{}' to '{}'", current_name, new_name),
        &new_path_str,
    );

    Ok(BookInfo {
        title: meta.title,
        path: new_path_str,
        kind: meta.kind,
        created_time: meta.created_time,
        updated_time: meta.updated_time,
    })
}

/// 校验日记本的条目结构：顶层章节必须带合法日期，且不再嵌套子章节。
/// 同一天可以有多条，因此这里不再校验日期唯一。
#[tauri::command]
pub fn import_book(folder_path: String, app_handle: tauri::AppHandle) -> Result<BookInfo, String> {
    let path = PathBuf::from(&folder_path);
    if !path.exists() {
        return Err("Path does not exist".to_string());
    }
    let meta_path = path.join(META_FILE);
    if !meta_path.exists() {
        return Err(format!("No gfbook.yaml found in '{}'", path.to_string_lossy()));
    }
    let path_str = path.to_string_lossy().to_string();
    let meta = with_book_lock(&path_str, || {
        let mut meta = load_meta(&path_str)?;
        if meta.kind == BookKind::Diary {
            validate_diary_chapters(&meta.chapters)?;
            // 规范化：顶层条目按日期倒序、同一天按创建时间正序写回，保证外部导入后时间线顺序稳定
            let sorted = {
                let mut chapters = meta.chapters.clone();
                sort_diary_entries(&mut chapters);
                chapters
            };
            if sorted.iter().map(|c| &c.id).ne(meta.chapters.iter().map(|c| &c.id)) {
                meta.chapters = sorted;
                save_meta(&path_str, &meta)?;
                meta.updated_time = current_timestamp();
            }
        }
        Ok(meta)
    })?;

    // 导入不自动初始化 Git；已有仓库保持原状，版本管理由用户确认身份后启用。
    add_to_book_list(&app_handle, &path_str)?;
    crate::logger::log_book_event(
        &app_handle,
        "import_book",
        &format!("imported '{}'", meta.title),
        &path_str,
    );

    Ok(BookInfo {
        title: meta.title,
        path: path_str,
        kind: meta.kind,
        created_time: meta.created_time,
        updated_time: meta.updated_time,
    })
}

#[tauri::command]
pub fn get_book_meta(book_path: String) -> Result<BookMeta, String> {
    load_meta(&book_path).map_err(String::from)
}

// ═══════════════════════════════════════════
// Markdown 目录导入
// ═══════════════════════════════════════════
const MARKDOWN_EXTS: &[&str] = &["md", "markdown"];
const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "avif", "tif", "tiff"];

#[derive(serde::Serialize)]
pub struct MdScanFile {
    pub path: String,
    pub title: String,
    pub is_index: bool,
}

#[derive(serde::Serialize)]
pub struct MdScanDir {
    pub path: String,
    pub name: String,
    pub files: Vec<MdScanFile>,
    pub children: Vec<MdScanDir>,
    /// 含子目录的累计数量
    pub md_count: usize,
    pub image_count: usize,
}

#[derive(serde::Serialize)]
pub struct MdScan {
    pub root_name: String,
    pub root_path: String,
    pub md_count: usize,
    pub image_count: usize,
    pub tree: MdScanDir,
}

fn is_markdown_file(path: &PathBuf) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| MARKDOWN_EXTS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

fn is_image_file(path: &PathBuf) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| IMAGE_EXTS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

fn is_index_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower == "index.md" || lower == "readme.md" || lower == "index.markdown" || lower == "readme.markdown"
}

fn is_ignored_dir_name(name: &str) -> bool {
    name.starts_with('.') || name == "node_modules"
}

fn file_name_of(path: &PathBuf) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn natural_key(name: &str) -> (u64, String) {
    let digits: String = name.chars().take_while(|c| c.is_ascii_digit()).collect();
    let num = digits.parse::<u64>().unwrap_or(u64::MAX);
    (num, name.to_lowercase())
}

/// 去掉文件名开头的序号（如 `01-`、`2.`、`3_`），得到更干净的标题
fn tidy_title(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .trim_start_matches(|c: char| c == '-' || c == '_' || c == '.' || c == '、' || c.is_whitespace());
    let title = if stripped.is_empty() { trimmed } else { stripped };
    title.trim().to_string()
}

/// 取 Markdown 第一个 H1 作为标题，跳过 YAML front matter
fn extract_md_title(content: &str) -> Option<String> {
    let mut in_front_matter = false;
    for (index, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if index == 0 && trimmed == "---" {
            in_front_matter = true;
            continue;
        }
        if in_front_matter {
            if trimmed == "---" {
                in_front_matter = false;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let title = rest.trim().trim_end_matches('#').trim();
            if !title.is_empty() {
                return Some(title.to_string());
            }
        }
    }
    None
}

fn sorted_md_files(dir: &PathBuf) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && is_markdown_file(p))
                .collect()
        })
        .unwrap_or_default();
    files.sort_by(|a, b| {
        let an = file_name_of(a);
        let bn = file_name_of(b);
        is_index_name(&bn)
            .cmp(&is_index_name(&an))
            .then_with(|| natural_key(&an).cmp(&natural_key(&bn)))
    });
    files
}

fn raw_subdirs(dir: &PathBuf) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir() && !is_ignored_dir_name(&file_name_of(p)))
                .collect()
        })
        .unwrap_or_default();
    dirs.sort_by(|a, b| natural_key(&file_name_of(a)).cmp(&natural_key(&file_name_of(b))));
    dirs
}

/// 目录（含子目录）里是否有 Markdown；纯图片目录不生成章节
fn dir_has_markdown(dir: &PathBuf) -> bool {
    if !sorted_md_files(dir).is_empty() {
        return true;
    }
    raw_subdirs(dir).iter().any(|sub| dir_has_markdown(sub))
}

fn sorted_subdirs(dir: &PathBuf) -> Vec<PathBuf> {
    raw_subdirs(dir)
        .into_iter()
        .filter(|sub| dir_has_markdown(sub))
        .collect()
}

fn join_rel(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        format!("{}/{}", rel, name)
    }
}

fn scan_dir_recursive(dir: &PathBuf, rel: &str) -> Result<MdScanDir, String> {
    let name = file_name_of(dir);
    let mut image_count = fs::read_dir(dir)
        .map(|entries| entries.flatten().filter(|e| is_image_file(&e.path())).count())
        .unwrap_or(0);
    let mut files = Vec::new();
    for file in sorted_md_files(dir) {
        let content = fs::read_to_string(&file).unwrap_or_default();
        let stem = file
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        files.push(MdScanFile {
            path: join_rel(rel, &file_name_of(&file)),
            title: extract_md_title(&content).unwrap_or_else(|| tidy_title(&stem)),
            is_index: is_index_name(&file_name_of(&file)),
        });
    }

    let mut children = Vec::new();
    let mut md_count = files.len();
    for sub in raw_subdirs(dir) {
        let sub_name = file_name_of(&sub);
        let child = scan_dir_recursive(&sub, &join_rel(rel, &sub_name))?;
        md_count += child.md_count;
        image_count += child.image_count;
        // 纯图片目录不出现在目录树里，但图片数仍然计入
        if child.md_count > 0 {
            children.push(child);
        }
    }

    Ok(MdScanDir {
        path: rel.to_string(),
        name,
        files,
        children,
        md_count,
        image_count,
    })
}

/// 预览一个普通 Markdown 目录：统计篇数/图片数并返回目录树
#[tauri::command]
pub fn scan_markdown_dir(source_path: String) -> Result<MdScan, String> {
    let root = PathBuf::from(&source_path);
    if !root.is_dir() {
        return Err("目录不存在".to_string());
    }
    let tree = scan_dir_recursive(&root, "")?;
    Ok(MdScan {
        root_name: file_name_of(&root),
        root_path: source_path,
        md_count: tree.md_count,
        image_count: tree.image_count,
        tree,
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(value) = u8::from_str_radix(hex, 16) {
                    out.push(value);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn sanitize_asset_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-').to_string();
    if trimmed.is_empty() || trimmed == "." {
        "image".to_string()
    } else {
        trimmed
    }
}

struct ImportAssets {
    root: PathBuf,
    assets_dir: PathBuf,
    used: std::collections::HashSet<String>,
    copied: std::collections::HashMap<String, String>,
}

impl ImportAssets {
    fn new(root: &PathBuf, assets_dir: &PathBuf) -> Self {
        Self {
            root: root.clone(),
            assets_dir: assets_dir.clone(),
            used: std::collections::HashSet::new(),
            copied: std::collections::HashMap::new(),
        }
    }

    fn copy_image(&mut self, path: &PathBuf) -> Option<String> {
        let canonical = path.canonicalize().ok()?;
        let key = canonical.to_string_lossy().to_string();
        if let Some(existing) = self.copied.get(&key) {
            return Some(existing.clone());
        }
        let file_name = sanitize_asset_name(&file_name_of(&canonical));
        let (stem, ext) = match file_name.rfind('.') {
            Some(dot) if dot > 0 => (file_name[..dot].to_string(), file_name[dot..].to_string()),
            _ => (file_name.clone(), String::new()),
        };
        let mut name = file_name;
        let mut n = 2;
        while !self.used.insert(name.to_lowercase()) {
            name = format!("{}-{}{}", stem, n, ext);
            n += 1;
        }
        fs::create_dir_all(&self.assets_dir).ok()?;
        fs::copy(&canonical, self.assets_dir.join(&name)).ok()?;
        let rel = format!("assets/{}", name);
        self.copied.insert(key, rel.clone());
        Some(rel)
    }

    /// 把 Markdown 中的图片引用复制到 assets/ 并返回新的相对路径
    fn resolve_href(&mut self, href: &str, base_dir: &PathBuf) -> Option<String> {
        let href = href.trim();
        if href.is_empty() {
            return None;
        }
        let lower = href.to_lowercase();
        if lower.starts_with("http:")
            || lower.starts_with("https:")
            || lower.starts_with("data:")
            || lower.starts_with("mailto:")
            || lower.starts_with("//")
            || lower.starts_with('#')
        {
            return None;
        }
        let clean = href.split('#').next().unwrap_or("").split('?').next().unwrap_or("");
        if clean.is_empty() {
            return None;
        }
        let decoded = percent_decode(clean);
        let relative = decoded.trim_start_matches("./");
        if relative.starts_with('/') || relative.starts_with('\\') {
            return None;
        }
        let candidates = [base_dir.join(relative), self.root.join(relative)];
        for candidate in candidates.iter() {
            if candidate.is_file() && is_image_file(candidate) {
                return self.copy_image(candidate);
            }
        }
        None
    }
}

/// 改写 Markdown 图片语法 `![alt](src)` 中的 src
fn rewrite_md_img_syntax(tail: &str, base_dir: &PathBuf, assets: &mut ImportAssets) -> Option<(String, usize)> {
    let close_bracket = tail.find(']')?;
    if !tail[close_bracket + 1..].starts_with('(') {
        return None;
    }
    let inner_start = close_bracket + 2;
    let close_paren = inner_start + tail[inner_start..].find(')')?;
    let inner = &tail[inner_start..close_paren];
    let leading = inner.len() - inner.trim_start().len();
    let trimmed = inner.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    let (href_start, href_end) = if trimmed.starts_with('<') {
        let end = trimmed.find('>')?;
        (inner_start + leading + 1, inner_start + leading + end)
    } else {
        let end = trimmed.find(|c: char| c.is_whitespace()).unwrap_or(trimmed.len());
        (inner_start + leading, inner_start + leading + end)
    };
    let href = &tail[href_start..href_end];
    let replaced = assets.resolve_href(href, base_dir)?;
    let mut piece = String::with_capacity(close_paren + 1);
    piece.push_str(&tail[..href_start]);
    piece.push_str(&replaced);
    piece.push_str(&tail[href_end..=close_paren]);
    Some((piece, close_paren + 1))
}

/// 改写 HTML `<img src="...">` 中的 src
fn rewrite_html_img_tag(tail: &str, base_dir: &PathBuf, assets: &mut ImportAssets) -> Option<(String, usize)> {
    let gt = tail.find('>')?;
    let tag = &tail[..gt];
    let src_pos = tag.to_lowercase().find("src=")?;
    let after = &tag[src_pos + 4..];
    let first = after.chars().next()?;
    let (value_start, value_end) = if first == '"' || first == '\'' {
        let rest = &after[first.len_utf8()..];
        let end = rest.find(first)?;
        (src_pos + 4 + first.len_utf8(), src_pos + 4 + first.len_utf8() + end)
    } else {
        let end = after
            .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .unwrap_or(after.len());
        (src_pos + 4, src_pos + 4 + end)
    };
    let href = &tag[value_start..value_end];
    let replaced = assets.resolve_href(href, base_dir)?;
    let mut piece = String::with_capacity(gt + 1);
    piece.push_str(&tail[..value_start]);
    piece.push_str(&replaced);
    piece.push_str(&tail[value_end..=gt]);
    Some((piece, gt + 1))
}

fn rewrite_md_images(content: &str, base_dir: &PathBuf, assets: &mut ImportAssets) -> String {
    let mut out = String::with_capacity(content.len());
    let mut rest = content;
    loop {
        let next = match (rest.find("!["), rest.find("<img")) {
            (None, None) => {
                out.push_str(rest);
                break;
            }
            (Some(a), None) => (a, false),
            (None, Some(b)) => (b, true),
            (Some(a), Some(b)) => {
                if a <= b {
                    (a, false)
                } else {
                    (b, true)
                }
            }
        };
        let (pos, is_html) = next;
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let rewritten = if is_html {
            rewrite_html_img_tag(tail, base_dir, assets)
        } else {
            rewrite_md_img_syntax(tail, base_dir, assets)
        };
        match rewritten {
            Some((piece, consumed)) => {
                out.push_str(&piece);
                rest = &tail[consumed..];
            }
            None => {
                let ch = tail.chars().next().unwrap_or('\u{fffd}');
                out.push(ch);
                rest = &tail[ch.len_utf8()..];
            }
        }
    }
    out
}

fn write_imported_chapter(book_path: &PathBuf, id: &str, content: &str) -> Result<(), String> {
    let dir = book_path.join(CHAPTERS_DIR);
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create chapters dir: {}", e))?;
    fs::write(dir.join(format!("{}.md", id)), content).map_err(|e| format!("Failed to write chapter: {}", e))
}

fn make_chapter_from_file(
    book_path: &PathBuf,
    file: &PathBuf,
    base_dir: &PathBuf,
    now: u64,
    assets: &mut ImportAssets,
) -> Result<Chapter, String> {
    let raw = fs::read_to_string(file).map_err(|e| format!("Failed to read {}: {}", file.display(), e))?;
    let stem = file
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let title = extract_md_title(&raw).unwrap_or_else(|| tidy_title(&stem));
    let mut content = rewrite_md_images(&raw, base_dir, assets);
    if !content.ends_with('\n') {
        content.push('\n');
    }
    let id = Uuid::now_v7().to_string();
    write_imported_chapter(book_path, &id, &content)?;
    Ok(Chapter {
        id,
        title,
        created_time: now,
        updated_time: now,
        date: None,
        chapters: vec![],
    })
}

fn import_markdown_tree(
    book_path: &PathBuf,
    src_dir: &PathBuf,
    is_root: bool,
    now: u64,
    assets: &mut ImportAssets,
) -> Result<Vec<Chapter>, String> {
    let md_files = sorted_md_files(src_dir);
    let mut chapters = Vec::new();

    if is_root {
        for file in &md_files {
            chapters.push(make_chapter_from_file(book_path, file, src_dir, now, assets)?);
        }
    } else {
        let dir_title = tidy_title(&file_name_of(src_dir));
        let index_file = md_files.iter().find(|f| is_index_name(&file_name_of(f))).cloned();

        let (title, mut content) = match &index_file {
            Some(file) => {
                let raw = fs::read_to_string(file).unwrap_or_default();
                let title = extract_md_title(&raw).unwrap_or_else(|| dir_title.clone());
                (title, rewrite_md_images(&raw, src_dir, assets))
            }
            None => (dir_title.clone(), format!("# {}\n", dir_title)),
        };
        if !content.ends_with('\n') {
            content.push('\n');
        }
        let id = Uuid::now_v7().to_string();
        write_imported_chapter(book_path, &id, &content)?;
        let mut group = Chapter {
            id,
            title,
            created_time: now,
            updated_time: now,
            date: None,
            chapters: vec![],
        };

        for file in &md_files {
            if Some(file) == index_file.as_ref() {
                continue;
            }
            group
                .chapters
                .push(make_chapter_from_file(book_path, file, src_dir, now, assets)?);
        }
        for sub in sorted_subdirs(src_dir) {
            group
                .chapters
                .extend(import_markdown_tree(book_path, &sub, false, now, assets)?);
        }
        chapters.push(group);
    }

    if is_root {
        for sub in sorted_subdirs(src_dir) {
            chapters.extend(import_markdown_tree(book_path, &sub, false, now, assets)?);
        }
    }

    Ok(chapters)
}

/// 把普通 Markdown 目录导入为新书：每个 .md 成为一个章节，子目录成为分组章节，图片复制到 assets/
#[tauri::command]
pub fn import_markdown_dir(
    source_path: String,
    title: Option<String>,
    app_handle: tauri::AppHandle,
) -> Result<BookInfo, String> {
    let src = PathBuf::from(&source_path);
    if !src.is_dir() {
        return Err("目录不存在".to_string());
    }
    if src.join(META_FILE).exists() {
        return Err("该目录已经是一本书（含 gfbook.yaml），请使用「导入书」".to_string());
    }

    let scan = scan_dir_recursive(&src, "")?;
    if scan.md_count == 0 {
        return Err("目录中没有找到 Markdown 文件".to_string());
    }

    let book_title = title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            let name = file_name_of(&src);
            if name.is_empty() {
                "Imported Book".to_string()
            } else {
                name
            }
        });

    let mut slug = slugify(&book_title);
    if slug.is_empty() {
        slug = format!("book-{}", current_timestamp());
    }
    let book_path = default_books_dir().join(&slug);
    if book_path.exists() {
        return Err(format!("书库中已存在同名目录：{}", slug));
    }

    let path_str = book_path.to_string_lossy().to_string();
    let now = current_timestamp();

    with_book_lock(&path_str, || {
        fs::create_dir_all(book_path.join(CHAPTERS_DIR))
            .map_err(|e| crate::error::io_error("Failed to create chapters dir", e))?;
        fs::create_dir_all(book_path.join("assets"))
            .map_err(|e| crate::error::io_error("Failed to create assets dir", e))?;

        let mut assets = ImportAssets::new(&src, &book_path.join("assets"));

        // 导入中途失败时清理半成品目录，便于用户修正后重试
        let mut build_book = || -> Result<(), String> {
            let chapters = import_markdown_tree(&book_path, &src, true, now, &mut assets)?;
            let meta = BookMeta {
                title: book_title.clone(),
                schema_version: 1,
                kind: BookKind::Book,
                created_time: now,
                updated_time: now,
                chapters,
            };
            let meta_content = serde_yaml::to_string(&meta).map_err(|e| format!("Failed to serialize meta: {}", e))?;
            fs::write(book_path.join(META_FILE), &meta_content)
                .map_err(|e| format!("Failed to write meta file: {}", e))?;
            Ok(())
        };
        if let Err(error) = build_book() {
            fs::remove_dir_all(&book_path).ok();
            return Err(AppError::new("E_IMPORT", "Failed to import markdown").with_detail(error));
        }
        Ok(())
    })?;

    // 导入不自动初始化 Git，版本管理由用户在书籍设置中确认身份后启用。
    add_to_book_list(&app_handle, &path_str)?;
    crate::logger::log_book_event(
        &app_handle,
        "import_markdown",
        &format!("imported {} markdown files from {}", scan.md_count, source_path),
        &path_str,
    );

    Ok(BookInfo {
        title: book_title,
        path: path_str,
        kind: BookKind::Book,
        created_time: now,
        updated_time: now,
    })
}

#[tauri::command]
pub fn read_chapter(book_path: String, chapter_id: String) -> Result<String, String> {
    read_chapter_file(&book_path, &chapter_id).map_err(String::from)
}

#[tauri::command]
pub fn write_chapter(book_path: String, chapter_id: String, content: String) -> Result<(), String> {
    with_book_lock(&book_path, || {
        write_chapter_file(&book_path, &chapter_id, &content)?;

        let mut meta = load_meta(&book_path)?;
        if let Some(chapter) = crate::book_fs::find_chapter_mut(&mut meta.chapters, &chapter_id) {
            chapter.updated_time = current_timestamp();
        }
        save_meta(&book_path, &meta)
    })
    .map_err(String::from)
}

#[tauri::command]
pub fn new_chapter(
    book_path: String,
    parent_id: Option<String>,
    title: String,
    app_handle: tauri::AppHandle,
) -> Result<Chapter, String> {
    let title_for_log = title.clone();
    let chapter = with_book_lock(&book_path, || {
        let now = current_timestamp();
        let id = Uuid::now_v7().to_string();
        let chapter = Chapter {
            id: id.clone(),
            title: title.clone(),
            created_time: now,
            updated_time: now,
            date: None,
            chapters: vec![],
        };

        let mut meta = load_meta(&book_path)?;
        if let Some(pid) = &parent_id {
            if let Some(parent) = crate::book_fs::find_chapter_mut(&mut meta.chapters, pid) {
                parent.chapters.push(chapter.clone());
            } else {
                return Err(AppError::new("E_NOT_FOUND", "Parent chapter not found"));
            }
        } else {
            meta.chapters.push(chapter.clone());
        }
        save_meta(&book_path, &meta)?;

        create_chapter_file(&book_path, &id)?;
        Ok(chapter)
    })?;

    crate::logger::log_book_event(
        &app_handle,
        "create_chapter",
        &format!("created '{}'", title_for_log),
        &book_path,
    );

    Ok(chapter)
}

/// 在日记本中新建某一天的条目；同一天允许多条。
#[tauri::command]
pub fn new_diary_entry(book_path: String, date: String, app_handle: tauri::AppHandle) -> Result<Chapter, String> {
    validate_date(&date)?;

    let chapter = with_book_lock(&book_path, || {
        let mut meta = load_meta(&book_path)?;
        if meta.kind != BookKind::Diary {
            return Err(AppError::new("E_NOT_DIARY", "Book is not a diary"));
        }

        let now = current_timestamp();
        let id = Uuid::now_v7().to_string();
        let chapter = Chapter {
            id: id.clone(),
            title: date.clone(),
            created_time: now,
            updated_time: now,
            date: Some(date.clone()),
            chapters: vec![],
        };
        meta.chapters.push(chapter.clone());
        sort_diary_entries(&mut meta.chapters);
        save_meta(&book_path, &meta)?;

        create_chapter_file(&book_path, &id)?;
        Ok(chapter)
    })?;

    crate::logger::log_book_event(
        &app_handle,
        "create_diary_entry",
        &format!("created diary entry {}", date),
        &book_path,
    );

    Ok(chapter)
}

/// 把非 v7 的章节 / 日记 id 一次性迁移为 UUID v7。
/// `dry_run` 只返回变更计划，不落盘。
#[tauri::command]
pub fn migrate_chapter_ids(
    book_path: String,
    dry_run: bool,
    app_handle: tauri::AppHandle,
) -> Result<MigrationReport, String> {
    let report = with_book_lock(&book_path, || {
        crate::migration::migrate(&book_path, dry_run, current_timestamp())
    })
    .map_err(String::from)?;

    if !dry_run {
        crate::logger::log_book_event(
            &app_handle,
            "migrate_chapter_ids",
            &format!("migrated {} chapter ids", report.items.len()),
            &book_path,
        );
    }

    Ok(report)
}

/// 把非 v7 的附件文件名迁移为 UUID v7，并改写章节正文中的引用。
/// `dry_run` 只返回变更计划，不落盘。
#[tauri::command]
pub fn migrate_asset_ids(
    book_path: String,
    dry_run: bool,
    app_handle: tauri::AppHandle,
) -> Result<AssetMigrationReport, String> {
    let report = with_book_lock(&book_path, || {
        crate::migration::migrate_assets(&book_path, dry_run, current_timestamp())
    })
    .map_err(String::from)?;

    if !dry_run {
        crate::logger::log_book_event(
            &app_handle,
            "migrate_asset_ids",
            &format!(
                "migrated {} assets, updated {} chapters",
                report.items.len(),
                report.updated_chapters
            ),
            &book_path,
        );
    }

    Ok(report)
}

/// 重命名日记条目；只改 title，不动 date。正文首行是旧标题/旧日期时会同步。
#[tauri::command]
pub fn rename_diary_entry(
    book_path: String,
    chapter_id: String,
    new_title: String,
    app_handle: tauri::AppHandle,
) -> Result<Chapter, String> {
    let title = new_title.trim().to_string();
    if title.is_empty() {
        return Err("Title cannot be empty".to_string());
    }

    let chapter = with_book_lock(&book_path, || {
        let mut meta = load_meta(&book_path)?;
        if meta.kind != BookKind::Diary {
            return Err(AppError::new("E_NOT_DIARY", "Book is not a diary"));
        }

        let chapter = {
            let chapter = crate::book_fs::find_chapter_mut(&mut meta.chapters, &chapter_id)
                .ok_or_else(|| AppError::new("E_NOT_FOUND", "Diary entry not found"))?;
            chapter.title = title.clone();
            chapter.updated_time = current_timestamp();
            chapter.clone()
        };
        save_meta(&book_path, &meta)?;
        Ok(chapter)
    })?;

    crate::logger::log_book_event(
        &app_handle,
        "rename_diary_entry",
        &format!("renamed diary entry {}", chapter_id),
        &book_path,
    );
    Ok(chapter)
}

/// 修改日记条目的日期；日期与标题互不改写，只有默认标题（等于旧日期）会跟随日期更新。
#[tauri::command]
pub fn update_diary_date(
    book_path: String,
    chapter_id: String,
    date: String,
    app_handle: tauri::AppHandle,
) -> Result<Chapter, String> {
    validate_date(&date)?;

    let chapter = with_book_lock(&book_path, || {
        let mut meta = load_meta(&book_path)?;
        if meta.kind != BookKind::Diary {
            return Err(AppError::new("E_NOT_DIARY", "Book is not a diary"));
        }

        let chapter = {
            let chapter = crate::book_fs::find_chapter_mut(&mut meta.chapters, &chapter_id)
                .ok_or_else(|| AppError::new("E_NOT_FOUND", "Diary entry not found"))?;
            let uses_default_title = chapter.title == chapter.date.clone().unwrap_or_default();
            if uses_default_title {
                chapter.title = date.clone();
            }
            chapter.date = Some(date.clone());
            chapter.updated_time = current_timestamp();
            chapter.clone()
        };
        sort_diary_entries(&mut meta.chapters);
        save_meta(&book_path, &meta)?;
        Ok(chapter)
    })?;

    crate::logger::log_book_event(
        &app_handle,
        "update_diary_date",
        &format!("moved diary entry {} to {}", chapter_id, date),
        &book_path,
    );
    Ok(chapter)
}

#[tauri::command]
pub fn delete_chapter(book_path: String, chapter_id: String, app_handle: tauri::AppHandle) -> Result<(), String> {
    with_book_lock(&book_path, || {
        let mut meta = load_meta(&book_path)?;
        let ids_to_delete = remove_chapter_tree(&mut meta.chapters, &chapter_id)?;
        for id in &ids_to_delete {
            delete_chapter_file(&book_path, id)?;
        }
        save_meta(&book_path, &meta)
    })?;

    crate::logger::log_book_event(
        &app_handle,
        "delete_chapter",
        &format!("deleted chapter {}", chapter_id),
        &book_path,
    );

    Ok(())
}

#[tauri::command]
pub fn rename_chapter(
    book_path: String,
    chapter_id: String,
    new_title: String,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    with_book_lock(&book_path, || {
        let mut meta = load_meta(&book_path)?;
        let chapter = crate::book_fs::find_chapter_mut(&mut meta.chapters, &chapter_id)
            .ok_or_else(|| AppError::new("E_NOT_FOUND", "Chapter not found"))?;
        chapter.title = new_title;
        chapter.updated_time = current_timestamp();
        save_meta(&book_path, &meta)
    })?;
    crate::logger::log_book_event(
        &app_handle,
        "rename_chapter",
        &format!("renamed chapter {}", chapter_id),
        &book_path,
    );
    Ok(())
}

#[tauri::command]
pub fn move_chapter(
    book_path: String,
    chapter_id: String,
    target_id: Option<String>,
    position: String,
) -> Result<(), String> {
    with_book_lock(&book_path, || {
        let mut meta = load_meta(&book_path)?;
        move_chapter_in_tree(&mut meta.chapters, &chapter_id, target_id.as_deref(), &position)?;
        save_meta(&book_path, &meta)
    })
    .map_err(String::from)
}

#[tauri::command]
pub fn move_chapter_up(book_path: String, chapter_id: String) -> Result<(), String> {
    with_book_lock(&book_path, || {
        let mut meta = load_meta(&book_path)?;
        move_chapter_up_in_tree(&mut meta.chapters, &chapter_id)?;
        save_meta(&book_path, &meta)
    })
    .map_err(String::from)
}

#[tauri::command]
pub fn move_chapter_down(book_path: String, chapter_id: String) -> Result<(), String> {
    with_book_lock(&book_path, || {
        let mut meta = load_meta(&book_path)?;
        move_chapter_down_in_tree(&mut meta.chapters, &chapter_id)?;
        save_meta(&book_path, &meta)
    })
    .map_err(String::from)
}

#[tauri::command]
pub fn git_status(book_path: String) -> Result<String, String> {
    repo::git_status(&book_path).map_err(String::from)
}

#[tauri::command]
pub fn git_commit(book_path: String, message: String, app_handle: tauri::AppHandle) -> Result<(), String> {
    with_book_lock(&book_path, || repo::git_commit(&book_path, &message))?;
    crate::logger::log_book_event(&app_handle, "commit", &format!("committed: {}", message), &book_path);
    Ok(())
}

/// 自动提交：未推送的自动提交会被 amend，避免每次保存都产生新提交。
#[tauri::command]
pub fn git_auto_commit(book_path: String, message: String, app_handle: tauri::AppHandle) -> Result<(), String> {
    let settings = load_auto_commit_settings(&app_handle);
    if !settings.enabled {
        return Ok(());
    }
    with_book_lock(&book_path, || {
        repo::git_auto_commit(&book_path, &message, settings.amend_unpushed)
    })
    .map_err(String::from)
}

#[tauri::command]
pub fn git_log(book_path: String, max_count: Option<u32>) -> Result<Vec<CommitInfo>, String> {
    repo::git_log(&book_path, max_count.unwrap_or(20)).map_err(String::from)
}

#[tauri::command]
pub fn git_remote_url(book_path: String) -> Result<Option<String>, String> {
    repo::git_remote_url(&book_path).map_err(String::from)
}

#[tauri::command]
pub fn git_remote_set_url(book_path: String, url: String, app_handle: tauri::AppHandle) -> Result<(), String> {
    repo::git_remote_set_url(&book_path, &url)?;
    crate::logger::log_book_event(
        &app_handle,
        "set_remote_url",
        &format!("set remote url to {}", url),
        &book_path,
    );
    Ok(())
}

fn run_git_and_emit<F>(app_handle: tauri::AppHandle, op_type: &'static str, book_path: String, f: F)
where
    F: FnOnce() -> Result<String, String> + Send + 'static,
{
    crate::logger::log_book_event(&app_handle, op_type, "started", &book_path);
    let book_path_clone = book_path.clone();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Timeout after 30 seconds using a separate thread
            let (tx, rx) = std::sync::mpsc::channel();
            let handle = std::thread::spawn(move || {
                let _ = tx.send(f());
            });
            match rx.recv_timeout(std::time::Duration::from_secs(120)) {
                Ok(Ok(msg)) => {
                    crate::logger::log_book_event(&app_handle, op_type, &format!("ok: {}", msg), &book_path_clone);
                    let _ = app_handle.emit(
                        "git:done",
                        serde_json::json!({"type": op_type, "ok": true, "message": msg, "book_path": book_path_clone}),
                    );
                }
                Ok(Err(e)) => {
                    crate::logger::log_book_event(&app_handle, op_type, &format!("failed: {}", e), &book_path_clone);
                    let _ = app_handle.emit(
                        "git:done",
                        serde_json::json!({"type": op_type, "ok": false, "message": e, "book_path": book_path_clone}),
                    );
                }
                Err(_) => {
                    crate::logger::log_book_event(&app_handle, op_type, "timed out (120s)", &book_path_clone);
                    let _ = app_handle.emit("git:done", serde_json::json!({"type": op_type, "ok": false, "message": "Operation timed out (120s)", "book_path": book_path_clone}));
                }
            }
            let _ = handle.join();
        }));
        if result.is_err() {
            crate::logger::log_book_event(&app_handle, op_type, "crashed", &book_path_clone);
            let _ = app_handle.emit("git:done", serde_json::json!({"type": op_type, "ok": false, "message": "Internal error: operation crashed", "book_path": book_path_clone}));
        }
    });
}

#[tauri::command]
pub fn git_fetch(book_path: String, app_handle: tauri::AppHandle) -> Result<String, String> {
    let bp = book_path.clone();
    run_git_and_emit(app_handle, "fetch", book_path, move || {
        repo::git_fetch(&bp).map_err(String::from)
    });
    Ok("started".to_string())
}

#[tauri::command]
pub fn git_pull(book_path: String, app_handle: tauri::AppHandle) -> Result<String, String> {
    let bp = book_path.clone();
    run_git_and_emit(app_handle, "pull", book_path, move || {
        with_book_lock(&bp, || repo::git_pull(&bp)).map_err(String::from)
    });
    Ok("started".to_string())
}

#[tauri::command]
pub fn git_push(book_path: String, app_handle: tauri::AppHandle) -> Result<String, String> {
    let bp = book_path.clone();
    run_git_and_emit(app_handle, "push", book_path, move || {
        repo::git_push(&bp).map_err(String::from)
    });
    Ok("started".to_string())
}

#[tauri::command]
pub fn git_ahead_behind(book_path: String) -> Result<(u32, u32), String> {
    repo::git_ahead_behind(&book_path).map_err(String::from)
}

#[tauri::command]
pub fn get_repo_state(book_path: String) -> Result<RepoState, AppError> {
    repo::repo_state(&book_path)
}

/// 读取单个改动文件相对 HEAD 的差异。
#[tauri::command]
pub fn get_file_diff(book_path: String, path: String) -> Result<FileDiff, AppError> {
    let relative = safe_relative_path(&path).map_err(|e| AppError::new("E_INVALID_PATH", e))?;
    repo::file_diff(&book_path, &relative.to_string_lossy())
}

#[tauri::command]
pub fn get_book_identity(book_path: String) -> Result<BookIdentity, AppError> {
    repo::get_book_identity(&book_path)
}

#[tauri::command]
pub fn set_book_identity(
    book_path: String,
    name: String,
    email: String,
    app_handle: tauri::AppHandle,
) -> Result<(), AppError> {
    repo::set_book_identity(&book_path, &name, &email)?;
    let detail = if name.trim().is_empty() {
        "cleared book Git identity".to_string()
    } else {
        format!("set book Git identity: {} <{}>", name.trim(), email.trim())
    };
    crate::logger::log_book_event(&app_handle, "set_book_identity", &detail, &book_path);
    Ok(())
}

/// 启用版本管理：先校验并写入本书提交身份，再初始化 Git 仓库，不自动创建提交。
#[tauri::command]
pub fn enable_version_control(
    book_path: String,
    name: String,
    email: String,
    app_handle: tauri::AppHandle,
) -> Result<RepoState, AppError> {
    let created = with_book_lock(&book_path, || repo::enable_version_control(&book_path, &name, &email))?;
    if created {
        crate::logger::log_book_event(
            &app_handle,
            "enable_version_control",
            "initialized Git repository",
            &book_path,
        );
    }
    repo::repo_state(&book_path)
}

/// 合并提交历史与应用事件，按时间倒序返回，供「操作记录」使用。
#[tauri::command]
pub fn get_book_activity(
    book_path: String,
    limit: Option<u32>,
    app_handle: tauri::AppHandle,
) -> Result<Vec<ActivityItem>, AppError> {
    let limit = limit.unwrap_or(50).clamp(1, 500);
    let mut items = Vec::new();

    if repo::is_repo(&book_path) {
        for commit in repo::git_log(&book_path, limit.saturating_mul(2)).unwrap_or_default() {
            items.push(ActivityItem::Commit {
                hash: commit.hash,
                short_hash: commit.short_hash,
                message: commit.message,
                author: commit.author,
                email: commit.email,
                timestamp: commit.timestamp,
            });
        }
    }

    let events = crate::logger::read_book_logs(&app_handle, (limit * 4) as usize, &book_path);
    for value in events {
        let timestamp = value
            .get("t")
            .and_then(|v| v.as_str())
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .map(|time| time.timestamp().max(0) as u64)
            .unwrap_or(0);
        let detail = value.get("d").and_then(|v| v.as_str()).unwrap_or("").to_string();
        // 旧日志没有单独的 result 字段，用明细前缀推断成功或失败
        let result = value
            .get("r")
            .and_then(|v| v.as_str())
            .map(|v| v.to_string())
            .unwrap_or_else(|| {
                let failed = detail.starts_with("failed:") || detail.starts_with("timed out") || detail == "crashed";
                if failed {
                    "failed".to_string()
                } else {
                    "ok".to_string()
                }
            });
        items.push(ActivityItem::Event {
            timestamp,
            event: value.get("e").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            detail,
            result,
            code: value.get("c").and_then(|v| v.as_str()).map(|v| v.to_string()),
        });
    }

    items.sort_by_key(|item| match item {
        ActivityItem::Commit { timestamp, .. } | ActivityItem::Event { timestamp, .. } => std::cmp::Reverse(*timestamp),
    });
    items.truncate(limit as usize);
    Ok(items)
}

#[tauri::command]
pub fn read_file_base64(path: String) -> Result<String, String> {
    let p = PathBuf::from(&path);
    let canonical = p.canonicalize().map_err(|e| format!("Invalid path: {}", e))?;
    let home = std::env::var("HOME")
        .ok()
        .map(PathBuf::from)
        .ok_or_else(|| "Cannot determine home directory".to_string())?;
    if !canonical.starts_with(&home) {
        return Err("Access denied: path is outside home directory".to_string());
    }
    let data = fs::read(&canonical).map_err(|e| format!("Failed to read file: {}", e))?;
    Ok(base64_encode(&data))
}

#[tauri::command]
pub fn get_asset_url(book_path: String, rel_path: String) -> Result<String, String> {
    let book_canonical = PathBuf::from(&book_path)
        .canonicalize()
        .map_err(|e| format!("Invalid book path: {}", e))?;
    let full_path = PathBuf::from(&book_path).join(&rel_path);
    let canonical = full_path
        .canonicalize()
        .map_err(|e| format!("Invalid image path: {}", e))?;
    if !canonical.starts_with(&book_canonical) {
        return Err("Access denied: image path is outside book directory".to_string());
    }
    Ok(canonical.to_string_lossy().to_string())
}

fn base64_encode(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::new();
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        result.push(CHARS[((triple >> 18) & 0x3F) as usize] as char);
        result.push(CHARS[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            result.push(CHARS[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            result.push('=');
        }
        if chunk.len() > 2 {
            result.push(CHARS[(triple & 0x3F) as usize] as char);
        } else {
            result.push('=');
        }
    }
    result
}

#[tauri::command]
pub fn path_exists(path: String) -> Result<bool, String> {
    Ok(PathBuf::from(&path).exists())
}

#[tauri::command]
pub fn reveal_in_finder(path: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["-R", &path])
            .spawn()
            .map_err(|e| format!("Failed to open: {}", e))?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .args(["/select,", &path])
            .spawn()
            .map_err(|e| format!("Failed to open: {}", e))?;
    }
    #[cfg(target_os = "linux")]
    {
        // Open parent directory
        if let Some(parent) = std::path::Path::new(&path).parent() {
            std::process::Command::new("xdg-open")
                .arg(parent)
                .spawn()
                .map_err(|e| format!("Failed to open: {}", e))?;
        }
    }
    Ok(())
}

#[tauri::command]
pub fn download_image_url(book_path: String, url: String, app_handle: tauri::AppHandle) -> Result<String, String> {
    let assets_dir = PathBuf::from(&book_path).join("assets");
    fs::create_dir_all(&assets_dir).map_err(|e| format!("Failed to create assets dir: {}", e))?;

    let response = reqwest::blocking::get(&url).map_err(|e| format!("Failed to download image: {}", e))?;

    // Determine extension from content-type or URL (before consuming response)
    let ext = {
        let ct_hint = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        if let Some(ct) = ct_hint {
            match ct.as_str() {
                s if s.contains("png") => "png".to_string(),
                s if s.contains("jpeg") || s.contains("jpg") => "jpg".to_string(),
                s if s.contains("gif") => "gif".to_string(),
                s if s.contains("webp") => "webp".to_string(),
                s if s.contains("svg") => "svg".to_string(),
                _ => "png".to_string(),
            }
        } else if let Ok(parsed) = url::Url::parse(&url) {
            let path = parsed.path().to_string();
            PathBuf::from(&path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("png")
                .to_lowercase()
        } else {
            "png".to_string()
        }
    };

    let bytes = response
        .bytes()
        .map_err(|e| format!("Failed to read image data: {}", e))?;

    let filename = format!("{}.{}", Uuid::now_v7(), ext);
    let dest = assets_dir.join(&filename);
    fs::write(&dest, &bytes).map_err(|e| format!("Failed to write image: {}", e))?;

    crate::logger::log_book_event(
        &app_handle,
        "download_image",
        &format!("downloaded from {}", url),
        &book_path,
    );
    Ok(format!("assets/{}", filename))
}

#[tauri::command]
pub fn save_image_data(
    book_path: String,
    data_base64: String,
    ext: String,
    app_handle: tauri::AppHandle,
) -> Result<String, String> {
    let assets_dir = PathBuf::from(&book_path).join("assets");
    fs::create_dir_all(&assets_dir).map_err(|e| format!("Failed to create assets dir: {}", e))?;

    let filename = format!("{}.{}", Uuid::now_v7(), ext);
    let dest = assets_dir.join(&filename);

    let bytes = base64_decode(&data_base64)?;
    fs::write(&dest, &bytes).map_err(|e| format!("Failed to write image: {}", e))?;

    crate::logger::log_book_event(
        &app_handle,
        "paste_image",
        &format!("saved pasted image {}", filename),
        &book_path,
    );
    Ok(format!("assets/{}", filename))
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let clean: String = input.chars().filter(|c| *c != '=' && !c.is_whitespace()).collect();
    let mut result = Vec::new();
    let bytes: Vec<u8> = clean.bytes().collect();
    for chunk in bytes.chunks(4) {
        if chunk.len() < 4 {
            break;
        }
        let mut val = 0u32;
        for &b in chunk {
            if let Some(pos) = CHARS.iter().position(|&c| c == b) {
                val = (val << 6) | pos as u32;
            }
        }
        let shift = (4 - chunk.len()) * 6;
        val >>= shift;
        result.push((val >> 16) as u8);
        if chunk.len() > 2 {
            result.push((val >> 8) as u8);
        }
        if chunk.len() > 3 {
            result.push(val as u8);
        }
    }
    Ok(result)
}

#[tauri::command]
pub fn save_image_to_book(
    book_path: String,
    source_path: String,
    app_handle: tauri::AppHandle,
) -> Result<String, String> {
    let assets_dir = PathBuf::from(&book_path).join("assets");
    fs::create_dir_all(&assets_dir).map_err(|e| format!("Failed to create assets dir: {}", e))?;

    let ext = PathBuf::from(&source_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_lowercase();
    let filename = format!("{}.{}", Uuid::now_v7(), ext);
    let dest = assets_dir.join(&filename);

    fs::copy(&source_path, &dest).map_err(|e| format!("Failed to copy image: {}", e))?;

    crate::logger::log_book_event(
        &app_handle,
        "import_image",
        &format!("imported image {}", filename),
        &book_path,
    );
    Ok(format!("assets/{}", filename))
}

#[tauri::command]
pub fn git_get_proxy(book_path: String) -> Result<String, String> {
    repo::git_get_proxy(&book_path).map_err(String::from)
}

#[tauri::command]
pub fn git_set_proxy(book_path: String, proxy: String, app_handle: tauri::AppHandle) -> Result<(), String> {
    repo::git_set_proxy(&book_path, &proxy)?;
    crate::logger::log_book_event(&app_handle, "set_proxy", &format!("set proxy to {}", proxy), &book_path);
    Ok(())
}

#[tauri::command]
pub fn git_user_config(book_path: String) -> Result<(String, String), String> {
    repo::git_user_config(&book_path).map_err(String::from)
}

#[tauri::command]
pub fn git_set_user_config(
    book_path: String,
    name: String,
    email: String,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    repo::git_set_user_config(&book_path, &name, &email)?;
    crate::logger::log_book_event(
        &app_handle,
        "set_git_config",
        &format!("set user: {} <{}>", name, email),
        &book_path,
    );
    Ok(())
}

#[tauri::command]
pub fn get_global_git_user() -> Result<(String, String), String> {
    repo::global_user_config().map_err(String::from)
}

#[tauri::command]
pub fn set_global_git_user(name: String, email: String, app_handle: tauri::AppHandle) -> Result<(), String> {
    repo::set_global_user_config(&name, &email).map_err(String::from)?;
    crate::logger::log_event(
        &app_handle,
        "set_global_git_user",
        &format!("set Git user: {} <{}>", name, email),
    );
    Ok(())
}

#[tauri::command]
pub fn get_proxy_setting(app_handle: tauri::AppHandle) -> Result<String, String> {
    let config = load_config(&app_handle).unwrap_or_default();
    Ok(config.get("proxy").and_then(|v| v.as_str()).unwrap_or("").to_string())
}

#[tauri::command]
pub fn set_proxy_setting(app_handle: tauri::AppHandle, proxy: String) -> Result<(), String> {
    let mut config = load_config(&app_handle).unwrap_or_default();
    if proxy.is_empty() {
        config.as_object_mut().map(|m| m.remove("proxy"));
        // Also remove from git global config
        let _ = repo::set_global_proxy("");
    } else {
        config["proxy"] = serde_json::json!(proxy);
        // Also set in git global config so git2-rs picks it up
        let _ = repo::set_global_proxy(&proxy);
    }
    save_config(&app_handle, &config)?;
    crate::logger::log_event(
        &app_handle,
        "set_proxy_setting",
        &format!("proxy set to '{}'", if proxy.is_empty() { "none" } else { &proxy }),
    );
    Ok(())
}

#[tauri::command]
pub fn get_git_https_credential(app_handle: tauri::AppHandle) -> Result<GitHttpsCredentialInfo, String> {
    let config = load_config(&app_handle).unwrap_or_default();
    let (username, legacy_token) = https_credential_from_config(&config);
    let has_keychain_token = keychain_get_token().map(|token| token.is_some()).unwrap_or(false);
    Ok(GitHttpsCredentialInfo {
        username: if username.is_empty() {
            "x-access-token".to_string()
        } else {
            username
        },
        has_token: has_keychain_token || !legacy_token.is_empty(),
    })
}

/// 保存 HTTPS token 到 Keychain。`token` 为空表示保留已有 token，只更新用户名。
#[tauri::command]
pub fn set_git_https_credential(
    app_handle: tauri::AppHandle,
    username: String,
    token: Option<String>,
) -> Result<(), String> {
    let mut config = load_config(&app_handle)?;
    let (_, legacy_token) = https_credential_from_config(&config);
    let username = if username.trim().is_empty() {
        "x-access-token".to_string()
    } else {
        username.trim().to_string()
    };
    let token = match token {
        Some(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
        _ => match keychain_get_token()? {
            Some(existing) => Some(existing),
            None if !legacy_token.is_empty() => Some(legacy_token),
            None => None,
        },
    };
    let token = token.ok_or_else(|| "Token cannot be empty".to_string())?;

    keychain_set_token(&token)?;
    // 配置文件只保留用户名，token 不再落盘
    config[HTTPS_CONFIG_KEY] = serde_json::json!({ "username": username });
    save_config(&app_handle, &config)?;
    repo::set_https_credential(Some(repo::HttpsCredential {
        username: username.clone(),
        token,
    }));
    crate::logger::log_event(
        &app_handle,
        "set_git_https_credential",
        &format!("HTTPS token saved to Keychain for user '{}'", username),
    );
    Ok(())
}

#[tauri::command]
pub fn clear_git_https_credential(app_handle: tauri::AppHandle) -> Result<(), String> {
    keychain_delete_token()?;
    let mut config = load_config(&app_handle)?;
    if let Some(map) = config.as_object_mut() {
        map.remove(HTTPS_CONFIG_KEY);
    }
    save_config(&app_handle, &config)?;
    repo::set_https_credential(None);
    crate::logger::log_event(
        &app_handle,
        "clear_git_https_credential",
        "HTTPS token removed from Keychain",
    );
    Ok(())
}

#[tauri::command]
pub fn git_list_conflicted(book_path: String) -> Result<Vec<String>, String> {
    repo::git_list_conflicted(&book_path).map_err(String::from)
}

/// 读取全局自动提交规则。
#[tauri::command]
pub fn get_auto_commit_settings(app_handle: tauri::AppHandle) -> AutoCommitSettings {
    load_auto_commit_settings(&app_handle)
}

/// 保存全局自动提交规则，返回归一化后的结果。
#[tauri::command]
pub fn set_auto_commit_settings(
    settings: AutoCommitSettings,
    app_handle: tauri::AppHandle,
) -> Result<AutoCommitSettings, String> {
    let settings = settings.normalized();
    let mut config = load_config(&app_handle)?;
    config[AUTO_COMMIT_CONFIG_KEY] =
        serde_json::to_value(&settings).map_err(|e| format!("Failed to serialize settings: {}", e))?;
    save_config(&app_handle, &config)?;
    crate::logger::log_event(
        &app_handle,
        "set_auto_commit_settings",
        &format!(
            "auto commit: enabled={}, interval={}m, switch={}, exit={}, amend={}",
            settings.enabled,
            settings.interval_minutes,
            settings.on_chapter_switch,
            settings.on_exit,
            settings.amend_unpushed
        ),
    );
    Ok(settings)
}

#[tauri::command]
pub fn attempt_merge(book_path: String, app_handle: tauri::AppHandle) -> Result<String, String> {
    let bp = book_path.clone();
    run_git_and_emit(app_handle, "merge", book_path, move || {
        let conflicted = with_book_lock(&bp, || repo::git_attempt_merge(&bp)).map_err(String::from)?;
        if conflicted.is_empty() {
            Ok("Merged successfully.".to_string())
        } else {
            Ok(format!("conflicts:{}", conflicted.join(",")))
        }
    });
    Ok("started".to_string())
}

#[tauri::command]
pub fn resolve_conflict(book_path: String, file_path: String, use_theirs: bool) -> Result<String, String> {
    repo::git_resolve_conflict(&book_path, &file_path, use_theirs).map_err(String::from)
}

#[tauri::command]
pub fn read_logs(limit: usize, app_handle: tauri::AppHandle) -> Vec<serde_json::Value> {
    crate::logger::read_logs(&app_handle, limit)
}

#[tauri::command]
pub fn read_book_logs(limit: usize, book_path: String, app_handle: tauri::AppHandle) -> Vec<serde_json::Value> {
    crate::logger::read_book_logs(&app_handle, limit, &book_path)
}

#[tauri::command]
pub fn start_search(book_paths: Vec<String>, query: String, app_handle: tauri::AppHandle) -> Result<String, String> {
    std::thread::spawn(move || {
        for book_path in &book_paths {
            // Read meta
            let meta = match load_meta(book_path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            for chapter in flatten_chapters(&meta.chapters) {
                let query_lower = query.to_lowercase();
                let mut matches = Vec::new();

                // Check chapter title
                if chapter.title.to_lowercase().contains(&query_lower) {
                    matches.push(crate::models::SearchLine {
                        line: 0,
                        text: format!("# {}", chapter.title),
                    });
                }

                // Check content
                let file_path = chapter_file_path(book_path, &chapter.id);
                if file_path.exists() {
                    if let Ok(content) = std::fs::read_to_string(&file_path) {
                        for (line_no, line) in content.lines().enumerate() {
                            if line.to_lowercase().contains(&query_lower) {
                                matches.push(crate::models::SearchLine {
                                    line: line_no + 1,
                                    text: line.trim().to_string(),
                                });
                            }
                        }
                    }
                }

                if !matches.is_empty() {
                    let _ = app_handle.emit(
                        "search:progress",
                        serde_json::json!({
                            "book_path": book_path,
                            "book_title": meta.title,
                            "chapter_id": chapter.id,
                            "chapter_title": chapter.title,
                            "matches": matches,
                        }),
                    );
                }
            }
        }
        let _ = app_handle.emit("search:done", serde_json::json!({}));
    });
    Ok("started".to_string())
}

// ═══════════════════════════════════════════
// 导出静态站点
// ═══════════════════════════════════════════
#[derive(serde::Deserialize)]
pub struct ExportFile {
    pub path: String,
    pub content: String,
}

#[derive(serde::Deserialize)]
pub struct ExportBinary {
    pub path: String,
    pub data_base64: String,
}

#[derive(serde::Deserialize)]
pub struct ExportAsset {
    pub book_path: String,
    pub src: String,
    pub dest: String,
}

#[derive(serde::Serialize)]
pub struct ExportSummary {
    pub files_written: usize,
    pub assets_copied: usize,
    pub missing_assets: Vec<String>,
}

/// 拒绝绝对路径与 `..`，确保写入不会逃出输出目录
fn safe_relative_path(raw: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        return Err(format!("Invalid export path: {}", raw));
    }
    for component in path.components() {
        match component {
            std::path::Component::Normal(_) => {}
            _ => return Err(format!("Invalid export path: {}", raw)),
        }
    }
    Ok(path)
}

fn write_export_file(root: &PathBuf, rel: &str, bytes: &[u8]) -> Result<(), String> {
    let dest = root.join(safe_relative_path(rel)?);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create {}: {}", parent.display(), e))?;
    }
    fs::write(&dest, bytes).map_err(|e| format!("Failed to write {}: {}", dest.display(), e))
}

fn resolve_asset_source(book_path: &PathBuf, src: &str) -> Option<PathBuf> {
    let normalized = src.trim_start_matches("@/").trim_start_matches('/');
    let rel = PathBuf::from(normalized);
    let base = rel.file_name()?.to_string_lossy().to_string();
    let candidates = [
        book_path.join(&rel),
        book_path.join("assets").join(&base),
        book_path.join("chapters").join(&base),
        book_path.join("chapters").join(&rel),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

#[tauri::command]
pub fn export_site(
    output_dir: String,
    files: Vec<ExportFile>,
    binaries: Vec<ExportBinary>,
    assets: Vec<ExportAsset>,
) -> Result<ExportSummary, String> {
    let root = PathBuf::from(&output_dir);
    fs::create_dir_all(&root).map_err(|e| format!("Failed to create output dir: {}", e))?;

    let mut files_written = 0;
    for file in &files {
        write_export_file(&root, &file.path, file.content.as_bytes())?;
        files_written += 1;
    }

    for binary in &binaries {
        let bytes = base64_decode(&binary.data_base64)?;
        write_export_file(&root, &binary.path, &bytes)?;
        files_written += 1;
    }

    let mut assets_copied = 0;
    let mut missing_assets: Vec<String> = Vec::new();
    for asset in &assets {
        let book_path = PathBuf::from(&asset.book_path);
        match resolve_asset_source(&book_path, &asset.src) {
            Some(source) => {
                let dest = root.join(safe_relative_path(&asset.dest)?);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|e| format!("Failed to create {}: {}", parent.display(), e))?;
                }
                fs::copy(&source, &dest).map_err(|e| format!("Failed to copy {}: {}", source.display(), e))?;
                assets_copied += 1;
            }
            None => missing_assets.push(asset.src.clone()),
        }
    }

    Ok(ExportSummary {
        files_written,
        assets_copied,
        missing_assets,
    })
}

// ═══════════════════════════════════════════
// 导出模板（书库内 .gfbook/templates/ 可覆盖）
// ═══════════════════════════════════════════
#[derive(serde::Serialize, Default)]
pub struct SiteTemplates {
    pub chapter: Option<String>,
    pub book: Option<String>,
    pub home: Option<String>,
    pub css: Option<String>,
}

fn read_template(dir: &PathBuf, name: &str) -> Option<String> {
    fs::read_to_string(dir.join(name)).ok()
}

/// 读取书库根目录下 `.gfbook/templates/` 的自定义导出模板；缺失的文件返回 None，由前端回退到内置模板
#[tauri::command]
pub fn read_site_templates() -> SiteTemplates {
    let dir = default_books_dir().join(".gfbook").join("templates");
    SiteTemplates {
        chapter: read_template(&dir, "chapter.html"),
        book: read_template(&dir, "book.html"),
        home: read_template(&dir, "home.html"),
        css: read_template(&dir, "style.css"),
    }
}

const EXAMPLE_TEMPLATES: &[(&str, &str)] = &[
    ("chapter.html", include_str!("../templates/example/chapter.html")),
    ("book.html", include_str!("../templates/example/book.html")),
    ("home.html", include_str!("../templates/example/home.html")),
    ("style.css", include_str!("../templates/example/style.css")),
];

/// 安装内置示例模板到 `<书库>/.gfbook/templates/`；已有同名文件时拒绝覆盖
#[tauri::command]
pub fn install_example_templates() -> Result<String, String> {
    let dir = default_books_dir().join(".gfbook").join("templates");
    let existing: Vec<&str> = EXAMPLE_TEMPLATES
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| dir.join(name).exists())
        .collect();
    if !existing.is_empty() {
        return Err(format!(
            "已存在模板文件：{}，请先备份或移走后再安装",
            existing.join("、")
        ));
    }
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create template dir: {}", e))?;
    for (name, content) in EXAMPLE_TEMPLATES {
        fs::write(dir.join(name), content).map_err(|e| format!("Failed to write {}: {}", name, e))?;
    }
    Ok(dir.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_relative_path_accepts_nested_relative_paths() {
        assert_eq!(
            safe_relative_path("assets/cover.png").unwrap(),
            PathBuf::from("assets/cover.png")
        );
    }

    #[test]
    fn safe_relative_path_rejects_absolute_and_parent_traversal() {
        assert!(safe_relative_path("/etc/passwd").is_err());
        assert!(safe_relative_path("../outside.html").is_err());
        assert!(safe_relative_path("a/../../b.html").is_err());
    }
}
