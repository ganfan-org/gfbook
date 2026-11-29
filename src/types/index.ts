export type BookKind = 'book' | 'diary';

export interface Chapter {
  id: string;
  title: string;
  created_time: number;
  updated_time: number;
  /** 日记条目日期（YYYY-MM-DD）；普通书章节为空 */
  date?: string;
  chapters: Chapter[];
}

export interface BookMeta {
  title: string;
  /** 书的形态；旧书缺失时按普通书处理 */
  kind?: BookKind;
  created_time: number;
  updated_time: number;
  chapters: Chapter[];
}

export interface BookInfo {
  title: string;
  path: string;
  kind?: BookKind;
  created_time: number;
  updated_time: number;
}

export interface CommitInfo {
  hash: string;
  short_hash: string;
  message: string;
  author: string;
  email: string;
  timestamp: number;
}

export interface RepoFileStatus {
  path: string;
  code: string;
  staged: boolean;
}

export interface RepoState {
  initialized: boolean;
  branch: string | null;
  detached: boolean;
  remote_url: string | null;
  tracking: string | null;
  ahead: number;
  behind: number;
  dirty: RepoFileStatus[];
  conflicted: string[];
  head: CommitInfo | null;
  recent_commits: CommitInfo[];
  last_sync_at: number | null;
}

export interface BookIdentity {
  local_name: string | null;
  local_email: string | null;
  global_name: string | null;
  global_email: string | null;
  effective_name: string | null;
  effective_email: string | null;
  source: 'book' | 'global' | 'none';
}

export type ActivityItem =
  | {
      kind: 'commit';
      hash: string;
      short_hash: string;
      message: string;
      author: string;
      email: string;
      timestamp: number;
    }
  | {
      kind: 'event';
      timestamp: number;
      event: string;
      detail: string;
      result: string;
      code: string | null;
    };

export type ActivityCategory = 'commit' | 'chapter' | 'git' | 'image' | 'other';

/** 单个文件相对 HEAD 的差异 */
export interface FileDiff {
  path: string;
  diff: string;
  binary: boolean;
  truncated: boolean;
}

export type ProblemSeverity = 'error' | 'warning';

export interface Problem {
  kind: string;
  severity: ProblemSeverity;
  message: string;
  detail: string | null;
  chapter_id: string | null;
  chapter_title: string | null;
  file: string | null;
  line: number | null;
}

export interface BookProblems {
  book_path: string;
  book_title: string;
  problems: Problem[];
}

/** 章节 id 迁移计划中的单个条目 */
export interface MigrationItem {
  old_id: string;
  new_id: string;
  title: string;
  /** 相对书籍根目录的文件路径 */
  file: string;
  /** 元数据里的原始 created_time（毫秒） */
  created_time: number;
  /** 实际用于生成 UUID v7 的时间（毫秒） */
  used_time: number;
  /** created_time 缺失或异常，已退回当前时间 */
  fallback_time: boolean;
}

export interface MigrationReport {
  book_path: string;
  dry_run: boolean;
  items: MigrationItem[];
  /** 创建时间缺失或异常、退回当前时间的旧 id */
  fallback_ids: string[];
  /** 正文文件缺失、本次无法迁移的旧 id */
  skipped_missing_files: string[];
  /** 已经是 UUID v7、本次跳过的条目数 */
  skipped_v7: number;
}

export interface AssetMigrationItem {
  old_name: string;
  new_name: string;
  size: number;
  created_time: number;
  used_time: number;
  fallback_time: boolean;
}

export interface AssetMigrationReport {
  book_path: string;
  dry_run: boolean;
  items: AssetMigrationItem[];
  fallback_names: string[];
  skipped_v7: number;
  updated_chapters: number;
}

/** 全局自动提交规则 */
export interface AutoCommitSettings {
  enabled: boolean;
  /** 定时提交间隔（分钟）；0 表示关闭定时 */
  interval_minutes: number;
  on_chapter_switch: boolean;
  on_exit: boolean;
  /** 未推送的自动提交是否 amend 到上一条 */
  amend_unpushed: boolean;
}

/** HTTPS 远程认证状态；token 本身不会回传到前端 */
export interface GitHttpsCredentialInfo {
  username: string;
  has_token: boolean;
}

/** 后端启动时返回的版本信息 */
export interface BackendInfo {
  version: string;
  api_level: number;
  built_at: number;
}

/** 书架卡片用的轻量仓库状态 */
export interface RepoSummary {
  path: string;
  initialized: boolean;
  dirty: number;
  conflicted: number;
  ahead: number;
  behind: number;
  has_remote: boolean;
}
