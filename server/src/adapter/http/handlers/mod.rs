//! HTTP 路由处理器。
//!
//! handler 只做传输层薄转发：解析请求 → 调用应用层服务 → 收敛错误。

pub mod automation;
pub mod console;
pub mod download;
pub mod instance;
pub mod legacy_migration;
pub mod map;
pub mod provisioning;
pub mod server;
pub mod settings;
pub mod system;
pub mod update;

pub use automation::{
    automation_active_runs, automation_file_problems, automation_log_format,
    automation_planned_between, automation_run, automation_runs, automation_skipped,
    automation_skipped_between, automation_task, automation_task_runs, automation_tasks,
    cancel_automation_run, create_automation_task, delete_automation_task, dequeue_automation_runs,
    format_automation_condition, get_automation_default_settings, inspect_automation_draft,
    mark_automation_skipped_seen, parse_automation_condition, run_automation_task,
    set_automation_log_prefix, set_automation_task_enabled, test_automation_log_prefix,
    test_automation_pattern, update_automation_task,
};
pub use console::console_logs;
pub use download::{
    cancel_download, clear_download, create_download, list_downloads, query_download,
};
pub use instance::{
    add_extra_instance_dir, create_instance, delete_instance, discover_instances, get_instance,
    ignore_instance_dir, import_existing_instance, inspect_trust, list_instances,
    reassign_instance_id, remove_extra_instance_dir, rename_instance, trust_instance,
    unignore_instance_dir, untrust_instance, update_instance_path,
};
pub use legacy_migration::{
    dismiss_legacy_migration, legacy_migration_status, migrate_legacy_config,
};
pub use map::{world_map_image, world_map_info, world_map_players, world_map_regions};
pub use provisioning::inspect_server;
pub use server::{
    force_stop_server, restart_server, send_server_command, server_status, start_server,
    stop_server,
};
pub use settings::{get_settings, settings_overview};
pub use system::{default_run_path, server_resource_usage, system_snapshot, temp_download_dir};
pub use update::check_update;
