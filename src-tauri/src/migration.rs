use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use uuid::{ContextV7, Timestamp, Uuid};

use crate::book_fs::{chapter_file_path, normalize_legacy_diary_dates, save_meta, CHAPTERS_DIR, META_FILE};
use crate::error::{io_error, AppError};
use crate::models::{
    flatten_chapters, AssetMigrationItem, AssetMigrationReport, BookMeta, Chapter, MigrationItem, MigrationReport,
};

/// 早于 2000-01-01 的 `created_time` 视为异常数据（多半是秒级时间戳或占位值）。
const MIN_REASONABLE_CREATED_TIME: u64 = 946_684_800_000;
/// 允许的时钟偏差：超过当前时间一天视为异常。
const FUTURE_TOLERANCE_MS: u64 = 86_400_000;

struct Candidate {
    old_id: String,
    new_id: String,
    title: String,
    created_time: u64,
    used_time: u64,
    fallback_time: bool,
    /// 章节树中的原始顺序，用于同一时间戳时的稳定排序。
    order: usize,
}

/// 将书籍中所有非 v7 的章节 / 日记 id 迁移为 UUID v7。
///
/// 新 id 的时间戳取自该章原来的 `created_time`，因此迁移后仍按真实创建顺序排序；
/// `created_time` 缺失或异常时退回 `now`，并在报告里单独列出。
/// `dry_run` 只生成报告，不修改任何文件或元数据。
pub fn migrate(book_path: &str, dry_run: bool, now: u64) -> Result<MigrationReport, AppError> {
    let mut meta = read_meta_raw(book_path)?;
    // 旧日记条目把日期直接当 id；先补到 date，迁移 id 后才不会丢日期。
    // 已有 date 的条目不受影响。
    normalize_legacy_diary_dates(&mut meta);

    let mut candidates = Vec::new();
    let mut skipped_v7 = 0usize;
    let mut skipped_missing_files = Vec::new();
    let mut fallback_ids = Vec::new();

    for (order, chapter) in flatten_chapters(&meta.chapters).into_iter().enumerate() {
        if is_v7(&chapter.id) {
            skipped_v7 += 1;
            continue;
        }
        if !chapter_file_path(book_path, &chapter.id).exists() {
            skipped_missing_files.push(chapter.id.clone());
            continue;
        }

        let (used_time, fallback_time) = if is_reasonable_time(chapter.created_time, now) {
            (chapter.created_time, false)
        } else {
            fallback_ids.push(chapter.id.clone());
            (now, true)
        };

        candidates.push(Candidate {
            old_id: chapter.id.clone(),
            new_id: String::new(),
            title: chapter.title.clone(),
            created_time: chapter.created_time,
            used_time,
            fallback_time,
            order,
        });
    }

    // 按真实创建时间分配，保证新 id 的字典序与创建顺序一致。
    candidates.sort_by(|a, b| a.used_time.cmp(&b.used_time).then(a.order.cmp(&b.order)));

    let context = ContextV7::new();
    for candidate in &mut candidates {
        candidate.new_id = uuid_v7_at(&context, candidate.used_time);
    }

    let report = MigrationReport {
        book_path: book_path.to_string(),
        dry_run,
        items: candidates
            .iter()
            .map(|candidate| MigrationItem {
                old_id: candidate.old_id.clone(),
                new_id: candidate.new_id.clone(),
                title: candidate.title.clone(),
                file: format!("chapters/{}.md", candidate.old_id),
                created_time: candidate.created_time,
                used_time: candidate.used_time,
                fallback_time: candidate.fallback_time,
            })
            .collect(),
        fallback_ids,
        skipped_missing_files,
        skipped_v7,
    };

    if dry_run || candidates.is_empty() {
        return Ok(report);
    }

    apply(book_path, &mut meta, &candidates)?;
    Ok(report)
}

fn read_meta_raw(book_path: &str) -> Result<BookMeta, AppError> {
    let meta_path = Path::new(book_path).join(META_FILE);
    let content =
        fs::read_to_string(&meta_path).map_err(|e| io_error(&format!("Failed to read {}", meta_path.display()), e))?;
    serde_yaml::from_str(&content)
        .map_err(|e| AppError::new("E_META", "Failed to parse meta file").with_detail(e.to_string()))
}

fn is_v7(id: &str) -> bool {
    Uuid::parse_str(id)
        .map(|uuid| uuid.get_version_num() == 7)
        .unwrap_or(false)
}

fn is_reasonable_time(created_time: u64, now: u64) -> bool {
    created_time >= MIN_REASONABLE_CREATED_TIME && created_time <= now.saturating_add(FUTURE_TOLERANCE_MS)
}

fn uuid_v7_at(context: &ContextV7, millis: u64) -> String {
    let seconds = millis / 1000;
    let nanos = ((millis % 1000) * 1_000_000) as u32;
    Uuid::new_v7(Timestamp::from_unix(context, seconds, nanos)).to_string()
}

fn apply(book_path: &str, meta: &mut BookMeta, candidates: &[Candidate]) -> Result<(), AppError> {
    // 先确认目标文件都不存在，避免 rename 意外覆盖已有内容。
    for candidate in candidates {
        let target = chapter_file_path(book_path, &candidate.new_id);
        if target.exists() {
            return Err(AppError::new(
                "E_MIGRATE",
                format!("Target chapter file already exists: {}", target.display()),
            ));
        }
    }

    let mut renamed: Vec<(String, String)> = Vec::new();
    for candidate in candidates {
        let from = chapter_file_path(book_path, &candidate.old_id);
        let to = chapter_file_path(book_path, &candidate.new_id);
        if let Err(error) = fs::rename(&from, &to) {
            rollback_renames(book_path, &renamed);
            return Err(io_error(&format!("Failed to rename {}", from.display()), error));
        }
        renamed.push((candidate.old_id.clone(), candidate.new_id.clone()));
    }

    let mapping: HashMap<String, String> = candidates
        .iter()
        .map(|candidate| (candidate.old_id.clone(), candidate.new_id.clone()))
        .collect();
    replace_ids(&mut meta.chapters, &mapping);

    if let Err(error) = save_meta(book_path, meta) {
        rollback_renames(book_path, &renamed);
        return Err(error);
    }
    Ok(())
}

fn replace_ids(chapters: &mut [Chapter], mapping: &HashMap<String, String>) {
    for chapter in chapters.iter_mut() {
        if let Some(new_id) = mapping.get(&chapter.id) {
            chapter.id = new_id.clone();
        }
        replace_ids(&mut chapter.chapters, mapping);
    }
}

fn rollback_renames(book_path: &str, renamed: &[(String, String)]) {
    for (old_id, new_id) in renamed.iter().rev() {
        let _ = fs::rename(
            chapter_file_path(book_path, new_id),
            chapter_file_path(book_path, old_id),
        );
    }
}

struct AssetCandidate {
    old_name: String,
    new_name: String,
    size: u64,
    created_time: u64,
    used_time: u64,
    fallback_time: bool,
}

/// 将 `assets/` 下非 v7 的附件文件名迁移为 UUID v7，并同步改写章节正文里的引用。
///
/// 时间优先取文件创建时间，其次修改时间，都不可用时退回 `now`。
/// `dry_run` 只统计变更，不改名、不写正文。
pub fn migrate_assets(book_path: &str, dry_run: bool, now: u64) -> Result<AssetMigrationReport, AppError> {
    let assets_dir = Path::new(book_path).join("assets");
    let mut candidates = Vec::new();
    let mut fallback_names = Vec::new();
    let mut skipped_v7 = 0usize;

    if assets_dir.exists() {
        let entries =
            fs::read_dir(&assets_dir).map_err(|e| io_error(&format!("Failed to read {}", assets_dir.display()), e))?;
        for entry in entries {
            let entry = entry.map_err(|e| io_error("Failed to read asset entry", e))?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let old_name = entry.file_name().to_string_lossy().to_string();
            // 跳过 .DS_Store、.gitkeep 等隐藏文件
            if old_name.starts_with('.') {
                continue;
            }
            let stem = match path.file_stem().and_then(|value| value.to_str()) {
                Some(stem) => stem,
                None => continue,
            };
            if is_v7(stem) {
                skipped_v7 += 1;
                continue;
            }

            let (created_time, used_time, fallback_time) = asset_times(&path, now);
            if fallback_time {
                fallback_names.push(old_name.clone());
            }
            let size = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
            candidates.push(AssetCandidate {
                new_name: String::new(),
                old_name,
                size,
                created_time,
                used_time,
                fallback_time,
            });
        }
    }

    candidates.sort_by(|a, b| a.used_time.cmp(&b.used_time).then(a.old_name.cmp(&b.old_name)));
    let context = ContextV7::new();
    for candidate in &mut candidates {
        candidate.new_name = asset_name_with_uuid(&context, &candidate.old_name, candidate.used_time);
    }

    let mapping: HashMap<String, String> = candidates
        .iter()
        .map(|candidate| (candidate.old_name.clone(), candidate.new_name.clone()))
        .collect();
    let rewrites = rewrite_chapter_references(book_path, &mapping)?;
    let updated_chapters = rewrites.len();

    let report = AssetMigrationReport {
        book_path: book_path.to_string(),
        dry_run,
        items: candidates
            .iter()
            .map(|candidate| AssetMigrationItem {
                old_name: candidate.old_name.clone(),
                new_name: candidate.new_name.clone(),
                size: candidate.size,
                created_time: candidate.created_time,
                used_time: candidate.used_time,
                fallback_time: candidate.fallback_time,
            })
            .collect(),
        fallback_names,
        skipped_v7,
        updated_chapters,
    };

    if dry_run || candidates.is_empty() {
        return Ok(report);
    }

    apply_assets(book_path, &candidates, rewrites)?;
    Ok(report)
}

fn system_time_millis(time: std::time::SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_millis() as u64)
}

fn asset_times(path: &Path, now: u64) -> (u64, u64, bool) {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return (0, now, true),
    };
    let created = metadata.created().ok().and_then(system_time_millis).unwrap_or(0);
    if is_reasonable_time(created, now) {
        return (created, created, false);
    }
    if let Some(modified) = metadata.modified().ok().and_then(system_time_millis) {
        if is_reasonable_time(modified, now) {
            return (created, modified, true);
        }
    }
    (created, now, true)
}

fn asset_name_with_uuid(context: &ContextV7, old_name: &str, millis: u64) -> String {
    let extension = Path::new(old_name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    let uuid = uuid_v7_at(context, millis);
    if extension.is_empty() {
        uuid
    } else {
        format!("{}.{}", uuid, extension)
    }
}

struct ChapterRewrite {
    path: PathBuf,
    original: String,
    updated: String,
}

fn rewrite_chapter_references(
    book_path: &str,
    mapping: &HashMap<String, String>,
) -> Result<Vec<ChapterRewrite>, AppError> {
    let chapters_dir = Path::new(book_path).join(CHAPTERS_DIR);
    if !chapters_dir.exists() || mapping.is_empty() {
        return Ok(Vec::new());
    }

    // 长名字优先替换，避免短名字是长名字前缀时误伤
    let mut pairs: Vec<(&String, &String)> = mapping.iter().collect();
    pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

    let mut rewrites = Vec::new();
    let entries =
        fs::read_dir(&chapters_dir).map_err(|e| io_error(&format!("Failed to read {}", chapters_dir.display()), e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_error("Failed to read chapter entry", e))?;
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|value| value.to_str()) != Some("md") {
            continue;
        }
        let original =
            fs::read_to_string(&path).map_err(|e| io_error(&format!("Failed to read {}", path.display()), e))?;
        let mut updated = original.clone();
        for (old_name, new_name) in &pairs {
            updated = updated.replace(old_name.as_str(), new_name.as_str());
            let encoded_old = percent_encode_path(old_name);
            if encoded_old != **old_name {
                let encoded_new = percent_encode_path(new_name);
                updated = updated.replace(&encoded_old, &encoded_new);
                let lower_old = encoded_old.to_ascii_lowercase();
                if lower_old != encoded_old {
                    updated = updated.replace(&lower_old, &encoded_new);
                }
            }
        }
        if updated != original {
            rewrites.push(ChapterRewrite {
                path,
                original,
                updated,
            });
        }
    }
    Ok(rewrites)
}

fn percent_encode_path(input: &str) -> String {
    let mut out = String::new();
    for &byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

fn apply_assets(book_path: &str, candidates: &[AssetCandidate], rewrites: Vec<ChapterRewrite>) -> Result<(), AppError> {
    let assets_dir = Path::new(book_path).join("assets");
    for candidate in candidates {
        let target = assets_dir.join(&candidate.new_name);
        if target.exists() {
            return Err(AppError::new(
                "E_MIGRATE",
                format!("Target asset already exists: {}", target.display()),
            ));
        }
    }

    let mut renamed: Vec<(String, String)> = Vec::new();
    for candidate in candidates {
        let from = assets_dir.join(&candidate.old_name);
        let to = assets_dir.join(&candidate.new_name);
        if let Err(error) = fs::rename(&from, &to) {
            rollback_asset_renames(&assets_dir, &renamed);
            return Err(io_error(&format!("Failed to rename {}", from.display()), error));
        }
        renamed.push((candidate.old_name.clone(), candidate.new_name.clone()));
    }

    let mut written: Vec<(PathBuf, String)> = Vec::new();
    for rewrite in rewrites {
        if let Err(error) = fs::write(&rewrite.path, &rewrite.updated) {
            for (path, original) in written.iter().rev() {
                let _ = fs::write(path, original);
            }
            rollback_asset_renames(&assets_dir, &renamed);
            return Err(io_error(&format!("Failed to write {}", rewrite.path.display()), error));
        }
        written.push((rewrite.path, rewrite.original));
    }
    Ok(())
}

fn rollback_asset_renames(assets_dir: &Path, renamed: &[(String, String)]) {
    for (old_name, new_name) in renamed.iter().rev() {
        let _ = fs::rename(assets_dir.join(new_name), assets_dir.join(old_name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book_fs::collect_chapter_ids;
    use crate::models::BookKind;

    const NOW: u64 = 1_700_000_000_000;

    fn chapter(id: &str, title: &str, created_time: u64, date: Option<&str>, children: Vec<Chapter>) -> Chapter {
        Chapter {
            id: id.to_string(),
            title: title.to_string(),
            created_time,
            updated_time: 0,
            date: date.map(str::to_string),
            chapters: children,
        }
    }

    fn setup(kind: BookKind, chapters: Vec<Chapter>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let book_path = dir.path().to_string_lossy().to_string();
        fs::create_dir_all(Path::new(&book_path).join("chapters")).unwrap();
        for id in collect_chapter_ids(&chapters) {
            fs::write(chapter_file_path(&book_path, &id), format!("body of {}", id)).unwrap();
        }
        let meta = BookMeta {
            title: "Test".to_string(),
            schema_version: 1,
            kind,
            created_time: 0,
            updated_time: 0,
            chapters,
        };
        fs::write(
            Path::new(&book_path).join(META_FILE),
            serde_yaml::to_string(&meta).unwrap(),
        )
        .unwrap();
        dir
    }

    fn book_path(dir: &tempfile::TempDir) -> String {
        dir.path().to_string_lossy().to_string()
    }

    fn v7_millis(id: &str) -> u64 {
        let (seconds, nanos) = Uuid::parse_str(id).unwrap().get_timestamp().unwrap().to_unix();
        seconds * 1000 + (nanos as u64) / 1_000_000
    }

    #[test]
    fn dry_run_reports_without_touching_disk() {
        let dir = setup(BookKind::Book, vec![chapter("legacy-a", "A", NOW - 3000, None, vec![])]);
        let path = book_path(&dir);
        let meta_before = fs::read_to_string(Path::new(&path).join(META_FILE)).unwrap();

        let report = migrate(&path, true, NOW).unwrap();

        assert!(report.dry_run);
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].old_id, "legacy-a");
        assert_eq!(v7_millis(&report.items[0].new_id), NOW - 3000);
        assert!(chapter_file_path(&path, "legacy-a").exists());
        assert!(!chapter_file_path(&path, &report.items[0].new_id).exists());
        assert_eq!(
            fs::read_to_string(Path::new(&path).join(META_FILE)).unwrap(),
            meta_before
        );
    }

    #[test]
    fn apply_renames_files_and_rewrites_ids_but_keeps_body() {
        let dir = setup(BookKind::Book, vec![chapter("legacy-a", "A", NOW - 3000, None, vec![])]);
        let path = book_path(&dir);

        let report = migrate(&path, false, NOW).unwrap();
        let new_id = report.items[0].new_id.clone();

        assert!(!chapter_file_path(&path, "legacy-a").exists());
        assert_eq!(
            fs::read_to_string(chapter_file_path(&path, &new_id)).unwrap(),
            "body of legacy-a"
        );

        let meta = read_meta_raw(&path).unwrap();
        assert_eq!(meta.chapters[0].id, new_id);
        assert_eq!(meta.chapters[0].title, "A");
    }

    #[test]
    fn new_ids_follow_created_time_order() {
        let dir = setup(
            BookKind::Book,
            vec![
                chapter("legacy-late", "Late", NOW - 1000, None, vec![]),
                chapter("legacy-early", "Early", NOW - 9000, None, vec![]),
                chapter("legacy-mid", "Mid", NOW - 5000, None, vec![]),
            ],
        );
        let path = book_path(&dir);

        let report = migrate(&path, true, NOW).unwrap();
        let old_order: Vec<&str> = report.items.iter().map(|item| item.old_id.as_str()).collect();
        assert_eq!(old_order, vec!["legacy-early", "legacy-mid", "legacy-late"]);
        for item in &report.items {
            assert_eq!(v7_millis(&item.new_id), item.created_time);
        }
        let mut sorted: Vec<&str> = report.items.iter().map(|item| item.new_id.as_str()).collect();
        sorted.sort_unstable();
        let generated: Vec<&str> = report.items.iter().map(|item| item.new_id.as_str()).collect();
        assert_eq!(sorted, generated);
    }

    #[test]
    fn same_millisecond_ids_keep_tree_order() {
        let dir = setup(
            BookKind::Book,
            vec![
                chapter("legacy-1", "One", NOW - 4000, None, vec![]),
                chapter("legacy-2", "Two", NOW - 4000, None, vec![]),
                chapter("legacy-3", "Three", NOW - 4000, None, vec![]),
            ],
        );
        let path = book_path(&dir);

        let report = migrate(&path, true, NOW).unwrap();
        let ids: Vec<&str> = report.items.iter().map(|item| item.new_id.as_str()).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(ids, sorted);
    }

    #[test]
    fn invalid_created_time_falls_back_to_now() {
        let dir = setup(
            BookKind::Book,
            vec![
                chapter("legacy-zero", "Zero", 0, None, vec![]),
                chapter("legacy-future", "Future", NOW + 10 * 86_400_000, None, vec![]),
                chapter("legacy-small", "Small", 1000, None, vec![]),
            ],
        );
        let path = book_path(&dir);

        let report = migrate(&path, true, NOW).unwrap();

        assert_eq!(report.fallback_ids.len(), 3);
        for item in &report.items {
            assert!(item.fallback_time);
            assert_eq!(item.used_time, NOW);
            assert_eq!(v7_millis(&item.new_id), NOW);
        }
    }

    #[test]
    fn v7_ids_are_skipped_and_migration_is_idempotent() {
        let existing = Uuid::now_v7().to_string();
        let dir = setup(
            BookKind::Book,
            vec![
                chapter(&existing, "Existing", NOW - 1000, None, vec![]),
                chapter("legacy-a", "A", NOW - 3000, None, vec![]),
            ],
        );
        let path = book_path(&dir);

        let first = migrate(&path, false, NOW).unwrap();
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.skipped_v7, 1);

        let second = migrate(&path, false, NOW).unwrap();
        assert!(second.items.is_empty());
        assert_eq!(second.skipped_v7, 2);
        assert!(chapter_file_path(&path, &existing).exists());
    }

    #[test]
    fn diary_date_survives_migration() {
        let dir = setup(
            BookKind::Diary,
            vec![
                chapter("2026-02-03", "Legacy", NOW - 3000, None, vec![]),
                chapter("legacy-b", "Custom", NOW - 2000, Some("2026-02-04"), vec![]),
            ],
        );
        let path = book_path(&dir);

        let report = migrate(&path, false, NOW).unwrap();
        let meta = read_meta_raw(&path).unwrap();
        let by_title: HashMap<&str, &Chapter> = meta
            .chapters
            .iter()
            .map(|chapter| (chapter.title.as_str(), chapter))
            .collect();

        assert_eq!(by_title["Legacy"].date.as_deref(), Some("2026-02-03"));
        assert_eq!(by_title["Custom"].date.as_deref(), Some("2026-02-04"));
        for item in &report.items {
            assert!(chapter_file_path(&path, &item.new_id).exists());
        }
    }

    #[test]
    fn missing_chapter_file_is_reported_and_left_alone() {
        let chapters = vec![chapter("legacy-a", "A", NOW - 3000, None, vec![])];
        let dir = setup(BookKind::Book, chapters);
        let path = book_path(&dir);
        fs::remove_file(chapter_file_path(&path, "legacy-a")).unwrap();

        let report = migrate(&path, false, NOW).unwrap();

        assert!(report.items.is_empty());
        assert_eq!(report.skipped_missing_files, vec!["legacy-a".to_string()]);
        assert_eq!(read_meta_raw(&path).unwrap().chapters[0].id, "legacy-a");
    }

    #[test]
    fn nested_chapters_are_migrated_too() {
        let dir = setup(
            BookKind::Book,
            vec![chapter(
                "legacy-parent",
                "Parent",
                NOW - 9000,
                None,
                vec![chapter("legacy-child", "Child", NOW - 8000, None, vec![])],
            )],
        );
        let path = book_path(&dir);

        let report = migrate(&path, false, NOW).unwrap();
        let meta = read_meta_raw(&path).unwrap();

        assert_eq!(report.items.len(), 2);
        assert_eq!(meta.chapters[0].id, report.items[0].new_id);
        assert_eq!(meta.chapters[0].chapters[0].id, report.items[1].new_id);
        assert_eq!(
            fs::read_to_string(chapter_file_path(&path, &report.items[1].new_id)).unwrap(),
            "body of legacy-child"
        );
    }

    // ── 附件迁移 ──────────────────────────────────────────

    /// 文件创建时间取当前时间，测试里用一个足够远的“现在”，避免被判为异常。
    const ASSET_NOW: u64 = 4_102_444_800_000;

    fn setup_asset_book(body: &str, assets: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("chapters")).unwrap();
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("chapters/ch1.md"), body).unwrap();
        for (name, content) in assets {
            fs::write(root.join("assets").join(name), content).unwrap();
        }
        let meta = BookMeta {
            title: "Test".to_string(),
            schema_version: 1,
            kind: BookKind::Book,
            created_time: 0,
            updated_time: 0,
            chapters: vec![chapter("ch1", "One", NOW, None, vec![])],
        };
        fs::write(root.join(META_FILE), serde_yaml::to_string(&meta).unwrap()).unwrap();
        dir
    }

    fn asset_stem(name: &str) -> &str {
        name.split('.').next().unwrap_or(name)
    }

    #[test]
    fn asset_dry_run_reports_without_touching_disk() {
        let dir = setup_asset_book("![](assets/legacy.png)", &[("legacy.png", "png")]);
        let path = book_path(&dir);

        let report = migrate_assets(&path, true, ASSET_NOW).unwrap();
        let item = &report.items[0];

        assert!(report.dry_run);
        assert_eq!(item.old_name, "legacy.png");
        assert!(item.new_name.ends_with(".png"));
        assert_eq!(v7_millis(asset_stem(&item.new_name)), item.used_time);
        assert_eq!(report.updated_chapters, 1);
        assert!(dir.path().join("assets/legacy.png").exists());
        assert!(!dir.path().join("assets").join(&item.new_name).exists());
        assert_eq!(
            fs::read_to_string(dir.path().join("chapters/ch1.md")).unwrap(),
            "![](assets/legacy.png)"
        );
    }

    #[test]
    fn asset_apply_renames_and_updates_references() {
        let dir = setup_asset_book("![](assets/legacy.png)", &[("legacy.png", "png")]);
        let path = book_path(&dir);

        let report = migrate_assets(&path, false, ASSET_NOW).unwrap();
        let new_name = report.items[0].new_name.clone();

        assert!(!dir.path().join("assets/legacy.png").exists());
        assert!(dir.path().join("assets").join(&new_name).exists());
        assert_eq!(
            fs::read_to_string(dir.path().join("chapters/ch1.md")).unwrap(),
            format!("![](assets/{})", new_name)
        );
        assert_eq!(report.updated_chapters, 1);
    }

    #[test]
    fn asset_v7_names_are_skipped_and_migration_is_idempotent() {
        let existing = format!("{}.png", Uuid::now_v7());
        let dir = setup_asset_book("", &[("legacy.png", "png"), (&existing, "png")]);
        let path = book_path(&dir);

        let first = migrate_assets(&path, false, ASSET_NOW).unwrap();
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.skipped_v7, 1);

        let second = migrate_assets(&path, false, ASSET_NOW).unwrap();
        assert!(second.items.is_empty());
        assert_eq!(second.skipped_v7, 2);
        assert!(dir.path().join("assets").join(&existing).exists());
    }

    #[test]
    fn asset_invalid_time_falls_back_to_now() {
        let dir = setup_asset_book("", &[("legacy.png", "png")]);
        let path = book_path(&dir);
        // 文件创建于当前时间，NOW 早于它一天以上，触发回退
        let report = migrate_assets(&path, true, NOW).unwrap();
        let item = &report.items[0];

        assert!(item.fallback_time);
        assert_eq!(item.used_time, NOW);
        assert_eq!(v7_millis(asset_stem(&item.new_name)), NOW);
        assert_eq!(report.fallback_names, vec!["legacy.png".to_string()]);
    }

    #[test]
    fn asset_reference_with_percent_encoding_is_rewritten() {
        let dir = setup_asset_book("![](assets/%E5%9B%BE%E7%89%87.png)", &[("图片.png", "png")]);
        let path = book_path(&dir);

        let report = migrate_assets(&path, false, ASSET_NOW).unwrap();
        let new_name = report.items[0].new_name.clone();

        assert_eq!(
            fs::read_to_string(dir.path().join("chapters/ch1.md")).unwrap(),
            format!("![](assets/{})", new_name)
        );
        assert!(dir.path().join("assets").join(&new_name).exists());
    }
}
