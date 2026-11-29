mod book_fs;
mod commands;
mod diagnostics;
mod error;
mod logger;
mod migration;
mod models;
mod repo;

use commands::*;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .setup(|app| {
            repo::set_https_credential(commands::load_https_credential(app.handle()));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_books,
            new_book,
            delete_book,
            rename_book,
            rename_book_folder,
            import_book,
            scan_markdown_dir,
            import_markdown_dir,
            get_books_dir_info,
            set_books_dir,
            get_book_meta,
            read_chapter,
            write_chapter,
            new_chapter,
            new_diary_entry,
            migrate_chapter_ids,
            migrate_asset_ids,
            rename_diary_entry,
            update_diary_date,
            delete_chapter,
            rename_chapter,
            move_chapter,
            move_chapter_up,
            move_chapter_down,
            git_status,
            git_commit,
            git_auto_commit,
            git_log,
            git_remote_url,
            git_remote_set_url,
            git_fetch,
            git_pull,
            git_push,
            git_ahead_behind,
            get_repo_state,
            get_file_diff,
            scan_library_problems,
            scan_book_problems,
            get_repo_summaries,
            get_backend_info,
            enable_version_control,
            get_book_identity,
            set_book_identity,
            get_book_activity,
            git_user_config,
            git_set_user_config,
            git_get_proxy,
            git_set_proxy,
            get_global_git_user,
            set_global_git_user,
            get_proxy_setting,
            set_proxy_setting,
            get_auto_commit_settings,
            set_auto_commit_settings,
            get_git_https_credential,
            set_git_https_credential,
            clear_git_https_credential,
            git_list_conflicted,
            attempt_merge,
            resolve_conflict,
            read_file_base64,
            get_asset_url,
            save_image_to_book,
            save_image_data,
            download_image_url,
            reveal_in_finder,
            path_exists,
            read_logs,
            read_book_logs,
            start_search,
            export_site,
            read_site_templates,
            install_example_templates,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
