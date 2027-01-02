//! Sea Lantern 桌面端的 Tauri 宿主入口。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::atomic::{AtomicBool, Ordering};

pub mod adapter;
pub mod desktop;
pub mod observability;

use sealantern_application::host::HostCapabilities;
use sealantern_application::port::SettingsService;
use sealantern_application::services::AppServices;
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};

use adapter::tauri::commands::automation::{
    cancel_automation_run, create_automation_task, delete_automation_task, dequeue_automation_runs,
    format_automation_condition, get_automation_default_settings, get_automation_log_format,
    get_automation_run, get_automation_task, inspect_automation_draft, list_automation_active_runs,
    list_automation_file_problems, list_automation_planned_between, list_automation_runs,
    list_automation_skipped, list_automation_skipped_between, list_automation_task_runs,
    list_automation_tasks, mark_automation_skipped_seen, parse_automation_condition,
    run_automation_task, set_automation_log_prefix, set_automation_task_enabled,
    test_automation_log_prefix, test_automation_pattern, update_automation_task,
};
use adapter::tauri::commands::backup::{
    create_backup, delete_backup, get_backup_dir, get_backup_list, get_backup_settings,
    restore_backup, update_backup_settings,
};
use adapter::tauri::commands::catalog::{catalog_details, catalog_server_types, catalog_versions};
use adapter::tauri::commands::console::get_server_logs;
use adapter::tauri::commands::download::{
    download_cancel, download_clear, download_create, download_list, download_query,
};
use adapter::tauri::commands::instance::{
    add_extra_instance_dir, create_instance, delete_instance, discover_instances, get_instance,
    ignore_instance_dir, import_existing_server, import_modpack, inspect_trust, list_instances,
    reassign_instance_id, remove_extra_instance_dir, rename_instance, trust_instance,
    unignore_instance_dir, untrust_instance, update_instance_path,
};
use adapter::tauri::commands::java::{java_detect, java_validate};
use adapter::tauri::commands::legacy_migration::{
    dismiss_legacy_migration, legacy_migration_status, migrate_legacy_config,
};
use adapter::tauri::commands::logging::share_logs;
use adapter::tauri::commands::map::{
    get_map_player_positions, get_world_map_info, list_world_map_regions, render_world_map,
    set_world_map_resource_pack,
};
use adapter::tauri::commands::online_tunnel::{
    OnlineTunnelEventForwarder, online_tunnel_host, online_tunnel_join, online_tunnel_status,
    online_tunnel_stop,
};
use adapter::tauri::commands::player::{
    add_op, add_to_whitelist, ban_player, get_banned_players, get_online_players, get_ops,
    get_whitelist, kick_player, lookup_player, remove_from_whitelist, remove_op, unban_player,
};
use adapter::tauri::commands::plugin::{
    plugin_v2_approve_session, plugin_v2_audit, plugin_v2_disable, plugin_v2_discover,
    plugin_v2_enable, plugin_v2_end_session, plugin_v2_grant_persistent, plugin_v2_grant_session,
    plugin_v2_invoke, plugin_v2_issue_approval_token, plugin_v2_load, plugin_v2_plugins,
    plugin_v2_revoke_persistent, plugin_v2_set_trust, plugin_v2_unload,
};
use adapter::tauri::commands::provisioning::{
    inspect_server, parse_startup_script, plan_existing_instance, plan_instance_copy,
    plan_modpack_provision,
};
use adapter::tauri::commands::server::{
    force_stop_server, restart_server, send_server_command, server_status, start_server,
    stop_server,
};
use adapter::tauri::commands::server_config::{
    parse_server_properties_source, preview_server_properties_write,
    preview_server_properties_write_from_source, read_server_properties,
    read_server_properties_source, write_server_properties, write_server_properties_source,
};
use adapter::tauri::commands::server_plugin::{
    m_delete_plugin, m_get_plugin_config_files, m_get_plugins, m_install_plugin, m_toggle_plugin,
};
use adapter::tauri::commands::server_startup::{read_sl_config, write_sl_config};
use adapter::tauri::commands::settings::{
    export_settings, get_settings, get_settings_number_limits, get_system_fonts, import_settings,
    reset_settings, settings_overview, update_settings, update_settings_partial,
};
use adapter::tauri::commands::system::{
    get_default_run_path, get_server_resource_usage, get_system_snapshot, get_temp_download_dir,
    test_ipv6_connectivity,
};
use adapter::tauri::commands::update::check_update;
use adapter::tauri::commands::update_install::{
    update_clear_pending, update_download, update_install, update_pending,
};
use adapter::tauri::events::LogSenderState;
use desktop::{
    AutoLightweightState, DesktopAppearanceState, MainWindowState, apply_acrylic,
    desktop_open_folder, desktop_pick_archive_file, desktop_pick_folder, desktop_pick_image_file,
    desktop_pick_jar_file, desktop_pick_java_file, desktop_pick_save_file,
    desktop_pick_server_executable, desktop_pick_startup_file, hide_main_window,
    restore_main_window, set_window_material, supports_liquid_glass, toggle_light_weight,
};

fn window_state_flags() -> tauri_plugin_window_state::StateFlags {
    use tauri_plugin_window_state::StateFlags;

    StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED
}

#[derive(Default)]
struct CloseRequestState {
    frontend_listener_ready: AtomicBool,
}

impl CloseRequestState {
    fn is_frontend_listener_ready(&self) -> bool {
        self.frontend_listener_ready.load(Ordering::Acquire)
    }
}

#[tauri::command]
fn frontend_ready(app: AppHandle) {
    desktop::tray::show_when_ready(&app);
}

#[tauri::command]
fn set_close_request_listener_ready(state: State<'_, CloseRequestState>, ready: bool) {
    state
        .frontend_listener_ready
        .store(ready, Ordering::Release);
}

fn app_handle_has_close_listener(app_handle: &AppHandle) -> bool {
    app_handle
        .try_state::<CloseRequestState>()
        .is_some_and(|state| state.is_frontend_listener_ready())
}

/// 启动桌面应用。
fn main() {
    // 初始化 tracing 日志（在 Tauri 构建之前）
    observability::init();

    let app = tauri::Builder::default()
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            match event {
                WindowEvent::Focused(true) => {
                    desktop::automation_notice::on_main_window_focused(window.app_handle());
                }
                WindowEvent::Destroyed => {
                    desktop::automation_notice::on_main_window_destroyed(window.app_handle());
                }
                _ => {}
            }

            if let WindowEvent::CloseRequested { api, .. } = event {
                let listener_ready = app_handle_has_close_listener(window.app_handle());
                if !listener_ready {
                    tracing::warn!(
                        "close request listener is unavailable; allowing the native close"
                    );
                    return;
                }

                api.prevent_close();
                let app_handle = window.app_handle().clone();
                let window = window.clone();
                let settings = app_handle
                    .try_state::<AppServices>()
                    .map(|services| services.settings().clone());

                tauri::async_runtime::spawn(async move {
                    let close_action = match settings {
                        Some(settings) => match settings.preferences().await {
                            Ok(settings) => settings.close_action,
                            Err(error) => {
                                tracing::error!(
                                    error = %error,
                                    "failed to read close action; asking before exit"
                                );
                                "ask".to_owned()
                            }
                        },
                        None => {
                            tracing::error!(
                                "application services are unavailable; asking before exit"
                            );
                            "ask".to_owned()
                        }
                    };

                    match close_action.as_str() {
                        "minimize" => {
                            if let Err(error) = window.hide() {
                                tracing::error!(
                                    error = %error,
                                    "failed to minimize main window to tray"
                                );
                                app_handle.exit(0);
                            }
                        }
                        "close" => app_handle.exit(0),
                        _ => {
                            if let Err(error) = window.emit("close-requested", ()) {
                                tracing::error!(
                                    error = %error,
                                    "failed to notify frontend about main window close request"
                                );
                                app_handle.exit(0);
                            }
                        }
                    }
                });
            }
        })
        .manage(MainWindowState::new())
        .manage(CloseRequestState::default())
        .manage(AutoLightweightState::new())
        .manage(DesktopAppearanceState::new())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_http::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(window_state_flags())
                .build(),
        )
        .manage(OnlineTunnelEventForwarder::default())
        .manage(LogSenderState::new())
        .invoke_handler(tauri::generate_handler![
            //桌面端能力（由desktop/dialog提供）
            desktop_open_folder,
            desktop_pick_archive_file,
            desktop_pick_folder,
            desktop_pick_image_file,
            desktop_pick_jar_file,
            desktop_pick_java_file,
            desktop_pick_save_file,
            desktop_pick_server_executable,
            desktop_pick_startup_file,
            //窗口原生材质效果（由desktop/effects提供）
            apply_acrylic,
            set_window_material,
            supports_liquid_glass,
            //主窗口状态机与轻量模式（仅桌面宿主）
            hide_main_window,
            restore_main_window,
            toggle_light_weight,
            frontend_ready,
            set_close_request_listener_ready,
            //服务器备份管理契约命令
            create_backup,
            delete_backup,
            get_backup_dir,
            get_backup_list,
            get_backup_settings,
            restore_backup,
            update_backup_settings,
            //服务器配置管理契约命令
            parse_server_properties_source,
            preview_server_properties_write,
            preview_server_properties_write_from_source,
            read_server_properties,
            read_server_properties_source,
            write_server_properties,
            write_server_properties_source,
            //服务器插件（plugins 目录）管理命令
            m_get_plugins,
            m_get_plugin_config_files,
            m_toggle_plugin,
            m_delete_plugin,
            m_install_plugin,
            //实例启动配置（sl.json 的 startup 段）命令
            read_sl_config,
            write_sl_config,
            //服务器自动任务契约命令
            list_automation_tasks,
            list_automation_file_problems,
            get_automation_task,
            create_automation_task,
            update_automation_task,
            delete_automation_task,
            set_automation_task_enabled,
            run_automation_task,
            cancel_automation_run,
            list_automation_active_runs,
            dequeue_automation_runs,
            mark_automation_skipped_seen,
            list_automation_runs,
            list_automation_task_runs,
            get_automation_run,
            list_automation_skipped,
            list_automation_skipped_between,
            list_automation_planned_between,
            get_automation_log_format,
            set_automation_log_prefix,
            test_automation_log_prefix,
            test_automation_pattern,
            inspect_automation_draft,
            format_automation_condition,
            parse_automation_condition,
            get_automation_default_settings,
            desktop::automation_notice::take_automation_open_target,
            desktop::automation_notice::take_automation_page_notices,
            //服务器类型目录契约命令
            catalog_details,
            catalog_server_types,
            catalog_versions,
            //服务器控制台日志契约命令
            get_server_logs,
            //世界地图渲染契约命令
            get_map_player_positions,
            get_world_map_info,
            list_world_map_regions,
            render_world_map,
            set_world_map_resource_pack,
            //系统资源能力（由adapter/tauri/commands接入application）
            get_default_run_path,
            get_server_resource_usage,
            get_system_snapshot,
            get_temp_download_dir,
            test_ipv6_connectivity,
            //日志分享能力（上传到 mclo.gs）
            share_logs,
            //实例与服务器进程服务
            add_extra_instance_dir,
            create_instance,
            delete_instance,
            discover_instances,
            get_instance,
            ignore_instance_dir,
            import_existing_server,
            import_modpack,
            list_instances,
            reassign_instance_id,
            remove_extra_instance_dir,
            rename_instance,
            inspect_trust,
            trust_instance,
            unignore_instance_dir,
            untrust_instance,
            update_instance_path,
            //旧版实例配置迁移（检测 / 执行 / 不再提示）
            dismiss_legacy_migration,
            legacy_migration_status,
            migrate_legacy_config,
            //Java 运行时检测与校验
            java_detect,
            java_validate,
            //在线隧道（联机）契约命令
            online_tunnel_host,
            online_tunnel_join,
            online_tunnel_status,
            online_tunnel_stop,
            force_stop_server,
            restart_server,
            send_server_command,
            server_status,
            start_server,
            stop_server,
            //下载与设置服务
            download_cancel,
            download_clear,
            download_create,
            download_list,
            download_query,
            export_settings,
            get_settings,
            get_settings_number_limits,
            get_system_fonts,
            import_settings,
            reset_settings,
            settings_overview,
            update_settings,
            update_settings_partial,
            //服务端检查与供给计划
            inspect_server,
            parse_startup_script,
            plan_existing_instance,
            plan_instance_copy,
            plan_modpack_provision,
            //应用更新检查契约命令
            check_update,
            //应用更新下载与安装契约命令
            update_clear_pending,
            update_download,
            update_install,
            update_pending,
            //玩家查询与列表服务
            lookup_player,
            get_online_players,
            get_whitelist,
            get_banned_players,
            get_ops,
            //玩家管理写操作
            add_to_whitelist,
            remove_from_whitelist,
            ban_player,
            unban_player,
            add_op,
            remove_op,
            kick_player,
            //插件 v2 宿主能力与策略管理
            plugin_v2_approve_session,
            plugin_v2_audit,
            plugin_v2_disable,
            plugin_v2_discover,
            plugin_v2_enable,
            plugin_v2_end_session,
            plugin_v2_grant_persistent,
            plugin_v2_grant_session,
            plugin_v2_invoke,
            plugin_v2_issue_approval_token,
            plugin_v2_load,
            plugin_v2_plugins,
            plugin_v2_revoke_persistent,
            plugin_v2_set_trust,
            plugin_v2_unload
        ])
        .setup(setup)
        .build(tauri::generate_context!())
        .expect("error while building Sea Lantern");

    // 全局退出钩子：覆盖窗口销毁、`app.exit`、操作系统关闭等所有退出路径，
    // 保证异步服务（应用服务、事件转发、日志转发）在进程退出前统一清理。
    app.run(|app_handle, event| match event {
        // 销毁最后一个 WebView 是轻量模式的正常路径，不能退出后台进程。
        tauri::RunEvent::ExitRequested { api, code: None, .. } => api.prevent_exit(),
        tauri::RunEvent::Exit => on_shutdown(app_handle.clone()),
        _ => {}
    });
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    //这里提供app_handle，便于使用时直接clone
    let app_handle = app.handle().clone();

    let services = tauri::async_runtime::block_on(async {
        let services = AppServices::build(HostCapabilities::DESKTOP)
            .await
            .map_err(|error| {
                std::io::Error::other(format!("failed to assemble application services: {error}"))
            })?;
        if let Err(error) = services.initialize_network_settings().await {
            // 网络设置同步失败不阻止启动：网络运行时保持默认直连，
            // 系统代理恢复后由轮询与后续设置操作的重试自动跟上。
            tracing::error!(
                error = %error,
                "failed to initialize persisted network settings; continuing with direct network"
            );
        }
        let language = match services.settings().preferences().await {
            Ok(preferences) => {
                app_handle
                    .state::<AutoLightweightState>()
                    .configure(preferences.auto_lightweight_minutes);
                preferences.language
            }
            Err(error) => {
                tracing::error!(
                    error = %error,
                    "failed to initialize automatic lightweight mode setting"
                );
                String::new()
            }
        };
        Ok::<(AppServices, String), std::io::Error>((services, language))
    })?;
    let (services, language) = services;

    // 前端提供自定义标题栏；macOS 仍使用 Overlay 承载系统交通灯。
    #[cfg(not(target_os = "macos"))]
    if let Some(window) = app.get_webview_window("main")
        && let Err(error) = window.set_decorations(false)
    {
        shutdown_services(&services);
        return Err(error.into());
    }

    if let Err(error) = desktop::tray::setup(app, &language) {
        shutdown_services(&services);
        return Err(error);
    }

    // 先接收通知的点击，再开始转发提醒：之前发出的通知点了不会报告
    desktop::notification::setup(&app_handle);
    desktop::automation_notice::setup(&app_handle);
    adapter::tauri::events::automation::forward(app_handle.clone(), &services);
    app.manage(services);

    let handle_for_server_log = app_handle.clone();
    let log_sender: tauri::State<'_, LogSenderState> = app_handle.state();
    tauri::async_runtime::block_on(async { log_sender.start(handle_for_server_log).await });

    Ok(())
}

/// 应用退出时关闭后台异步服务。
fn on_shutdown(app_handle: AppHandle) {
    let log_sender: tauri::State<'_, LogSenderState> = app_handle.state();
    tauri::async_runtime::block_on(async { log_sender.stop().await });

    let forwarder: tauri::State<'_, OnlineTunnelEventForwarder> = app_handle.state();
    tauri::async_runtime::block_on(async { forwarder.clear().await });

    let services = app_handle.state::<AppServices>().inner().clone();
    shutdown_services(&services);
}

fn shutdown_services(services: &AppServices) {
    tauri::async_runtime::block_on(async {
        if let Err(error) = services.shutdown().await {
            tracing::error!(
                target: "sealantern.tauri.services",
                error = %error,
                "failed to shut down application services"
            );
        }
    });
}

#[cfg(test)]
mod tests {
    const SNAKE_CASE_SERVICE_COMMANDS: &[&str] = &[
        "list_automation_tasks",
        "list_automation_file_problems",
        "get_automation_task",
        "create_automation_task",
        "update_automation_task",
        "delete_automation_task",
        "set_automation_task_enabled",
        "run_automation_task",
        "cancel_automation_run",
        "list_automation_active_runs",
        "dequeue_automation_runs",
        "mark_automation_skipped_seen",
        "list_automation_runs",
        "list_automation_task_runs",
        "get_automation_run",
        "list_automation_skipped",
        "list_automation_skipped_between",
        "list_automation_planned_between",
        "get_automation_log_format",
        "set_automation_log_prefix",
        "test_automation_log_prefix",
        "test_automation_pattern",
        "inspect_automation_draft",
        "format_automation_condition",
        "parse_automation_condition",
        "get_automation_default_settings",
        "get_default_run_path",
        "get_server_resource_usage",
        "get_system_snapshot",
        "add_extra_instance_dir",
        "create_instance",
        "delete_instance",
        "get_instance",
        "ignore_instance_dir",
        "list_instances",
        "reassign_instance_id",
        "remove_extra_instance_dir",
        "rename_instance",
        "inspect_trust",
        "trust_instance",
        "unignore_instance_dir",
        "untrust_instance",
        "update_instance_path",
        "legacy_migration_status",
        "migrate_legacy_config",
        "dismiss_legacy_migration",
        "import_existing_server",
        "import_modpack",
        "online_tunnel_host",
        "online_tunnel_join",
        "online_tunnel_status",
        "online_tunnel_stop",
        "force_stop_server",
        "restart_server",
        "send_server_command",
        "server_status",
        "start_server",
        "stop_server",
        "download_cancel",
        "download_clear",
        "download_create",
        "download_list",
        "download_query",
        "export_settings",
        "get_settings",
        "get_settings_number_limits",
        "get_system_fonts",
        "import_settings",
        "reset_settings",
        "settings_overview",
        "update_settings",
        "update_settings_partial",
        "check_update",
        "lookup_player",
        "get_map_player_positions",
        "get_world_map_info",
        "list_world_map_regions",
        "render_world_map",
        "set_world_map_resource_pack",
    ];

    #[test]
    fn snake_case_service_commands_are_registered() {
        let source = include_str!("main.rs");
        let (_, handler) = source
            .split_once(".invoke_handler(tauri::generate_handler![")
            .expect("Tauri handler must exist");
        let (handler, _) = handler
            .split_once("])\n        .setup")
            .expect("Tauri handler must close before setup");

        let registered = registered_command_names(handler);
        for command in SNAKE_CASE_SERVICE_COMMANDS {
            // 必须逐字相同：`contains` 会让 `render_world_map_v2` 也算注册了
            assert!(
                registered.iter().any(|name| name == command),
                "snake_case command {command} must be registered, got {registered:?}"
            );
        }
    }

    /// 只差一个后缀的处理器不算注册了本体。
    #[test]
    fn renamed_commands_do_not_pass_registration_check() {
        let handler = "\n            //地图\n            commands::map::render_world_map_v2,\n            commands::other::,\n";
        let names = registered_command_names(handler);

        assert_eq!(names, vec!["render_world_map_v2".to_string()]);
        assert!(!names.iter().any(|name| name == "render_world_map"));
    }

    /// 把 `generate_handler![...]` 里那一串拆成命令名。
    ///
    /// 列表项是 `a::b::command_name` 这种路径，注释用 `//` 开头。取每一项的
    /// 最后一段作为命令名，注释整行丢掉 —— 前端 invoke 用的就是这个标识符。
    fn registered_command_names(handler: &str) -> Vec<String> {
        handler
            .lines()
            .map(|line| line.split("//").next().unwrap_or("").trim())
            .filter(|line| !line.is_empty())
            .flat_map(|line| line.split(','))
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .filter_map(|item| {
                item.rsplit("::")
                    .next()
                    .map(|name| name.trim().to_string())
                    .filter(|name| is_identifier(name))
            })
            .collect()
    }

    /// 是不是一个合法的 Rust 标识符（足够挡住被截断的尾巴和多余符号）。
    fn is_identifier(value: &str) -> bool {
        let mut chars = value.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        (first.is_alphabetic() || first == '_') && chars.all(|ch| ch.is_alphanumeric() || ch == '_')
    }
}
