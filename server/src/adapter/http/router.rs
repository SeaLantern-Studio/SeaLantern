//! HTTP 路由总入口。
//!
//! 组装当前所有 REST 路由与前端 SPA 路由，并挂载应用状态。调用方构建
//! [`AppState`] 与前端资源（`FrontendAssets`）后传入 [`build_router`]，
//! 返回的 [`Router`] 可直接嵌套进更大应用或启动监听。

use std::sync::Arc;

use axctl_core::embed::FrontendAssets;
use axum::Router;
use axum::routing::{delete, get, patch, post, put};

use sealantern_application::services::AppServices;

use crate::event::ServerEventBus;
use crate::rpc::axum::AxumRpcState;
use crate::rpc::methods::plugin::InvokePluginCapability;
use crate::rpc::plugin_auth::PluginRpcTokenResolver;

use super::handlers;
use super::state::AppState;

/// REST API 路径前缀。
const API_PREFIX: &str = "/api";

/// 组装当前所有已实现 REST 路由、事件 WebSocket 与前端 SPA 路由的 Axum 应用。
///
/// - REST 路由挂载在 `/api` 前缀下，采用资源风格，并预留 `/{id}/xxx` 嵌套
///   子资源（如状态、日志流）的挂载位置，后续按需在此扩展。
/// - 事件推送挂载在 `/api/events/ws`（WebSocket），由宿主注入的事件总线驱动。
/// - SPA fallback 由 [`axctl_core::serve::spa`] 提供：release 从内嵌静态资源
///   提供服务；debug 下前端由 vite 提供（axctl 代理统一入口），此处为空包装。
pub fn build_router(
    services: AppServices,
    events: Arc<ServerEventBus>,
    assets: FrontendAssets<'static>,
) -> Router {
    let state = AppState::new(services, events);

    let mut plugin_rpc_routes = Router::new();
    crate::rpc_route!(plugin_rpc_routes, InvokePluginCapability::new(state.services().clone()));
    let plugin_rpc_routes = plugin_rpc_routes.with_state(AxumRpcState {
        access_resolver: std::sync::Arc::new(PluginRpcTokenResolver::from_env()),
    });

    let instance_routes = Router::new()
        .route("/instances", get(handlers::list_instances))
        .route("/instances/discovery", get(handlers::discover_instances))
        .route("/instances", post(handlers::create_instance))
        .route("/instances/import-existing", post(handlers::import_existing_instance))
        .route("/instances/{id}", get(handlers::get_instance))
        .route("/instances/{id}", delete(handlers::delete_instance))
        .route("/instances/{id}", patch(handlers::rename_instance))
        // ── 嵌套子资源（服务器进程生命周期） ──
        .route("/instances/{id}/status", get(handlers::server_status))
        .route("/instances/{id}/start", post(handlers::start_server))
        .route("/instances/{id}/restart", post(handlers::restart_server))
        .route("/instances/{id}/stop", post(handlers::stop_server))
        .route("/instances/{id}/force-stop", post(handlers::force_stop_server))
        .route("/instances/{id}/command", post(handlers::send_server_command))
        .route("/instances/{id}/logs", get(handlers::console_logs))
        // ── 嵌套子资源（世界地图） ──
        .route("/instances/{id}/map", get(handlers::world_map_image))
        .route("/instances/{id}/map/info", get(handlers::world_map_info))
        .route("/instances/{id}/map/regions", get(handlers::world_map_regions))
        .route("/instances/{id}/map/players", get(handlers::world_map_players))
        // ── 嵌套子资源（后续扩展） ──
        // 示例：.route("/instances/{id}/logs", get(handlers::instance_logs))
        .route("/instances/{id}/path", put(handlers::update_instance_path))
        // ── 信任 / 忽略名单维护（按 id 定位，与 `{id}` 子资源同层） ──
        .route(
            "/instances/{id}/trust",
            get(handlers::inspect_trust).post(handlers::trust_instance),
        )
        .route("/instances/{id}/untrust", post(handlers::untrust_instance));

    // 实例注册表维护（按目录定位）。
    //
    // 刻意放在独立前缀下：这些操作的标识符是**目录路径**而非实例 id，
    // 若挂在 `/instances/*` 下会与 `{id}` 同层共位——同一个路径段既是
    // 路由结构又是资源数据，取值撞名时（如 id 恰好是 `ignored-dirs`）
    // 静态段优先会让 DELETE 静默执行「解除忽略」而非「删除实例」。
    // 独立前缀消除了该歧义的结构前提。
    let instance_registry_routes = Router::new()
        .route(
            "/instance-registry/extra-dirs",
            post(handlers::add_extra_instance_dir).delete(handlers::remove_extra_instance_dir),
        )
        .route("/instance-registry/ignored-dirs", post(handlers::ignore_instance_dir))
        .route("/instance-registry/ignored-dirs", delete(handlers::unignore_instance_dir))
        .route("/instance-registry/reassign-id", post(handlers::reassign_instance_id));

    let settings_routes = Router::new()
        .route("/settings", get(handlers::settings_overview))
        .route("/settings/all", get(handlers::get_settings));

    let legacy_migration_routes = Router::new()
        .route("/legacy-migration", get(handlers::legacy_migration_status))
        .route("/legacy-migration", post(handlers::migrate_legacy_config))
        .route("/legacy-migration/dismiss", post(handlers::dismiss_legacy_migration));

    let system_routes = Router::new()
        .route("/system", get(handlers::system_snapshot))
        .route("/system/default-run-path", get(handlers::default_run_path))
        .route("/system/temp-download-dir", get(handlers::temp_download_dir))
        .route("/system/servers/{instance_id}/usage", get(handlers::server_resource_usage));

    let automation_routes = Router::new()
        .route("/instances/{server_id}/automation-tasks", get(handlers::automation_tasks))
        .route(
            "/instances/{server_id}/automation-file-problems",
            get(handlers::automation_file_problems),
        )
        .route("/automation-tasks", post(handlers::create_automation_task))
        .route(
            "/instances/{server_id}/automation-tasks/{task_id}",
            get(handlers::automation_task)
                .put(handlers::update_automation_task)
                .delete(handlers::delete_automation_task),
        )
        .route(
            "/instances/{server_id}/automation-tasks/{task_id}/enabled",
            put(handlers::set_automation_task_enabled),
        )
        .route(
            "/instances/{server_id}/automation-tasks/{task_id}/run",
            post(handlers::run_automation_task),
        )
        .route(
            "/instances/{server_id}/automation-tasks/{task_id}/runs/{run_id}/cancel",
            post(handlers::cancel_automation_run),
        )
        .route(
            "/instances/{server_id}/automation-tasks/{task_id}/active-runs",
            get(handlers::automation_active_runs),
        )
        .route(
            "/instances/{server_id}/automation-tasks/{task_id}/dequeue",
            post(handlers::dequeue_automation_runs),
        )
        .route(
            "/instances/{server_id}/automation-tasks/{task_id}/skipped-seen",
            post(handlers::mark_automation_skipped_seen),
        )
        .route("/instances/{server_id}/automation-runs", get(handlers::automation_runs))
        .route("/instances/{server_id}/automation-runs/{run_id}", get(handlers::automation_run))
        .route(
            "/instances/{server_id}/automation-tasks/{task_id}/runs",
            get(handlers::automation_task_runs),
        )
        .route(
            "/instances/{server_id}/automation-tasks/{task_id}/skipped",
            get(handlers::automation_skipped),
        )
        .route(
            "/instances/{server_id}/automation-skipped",
            get(handlers::automation_skipped_between),
        )
        .route(
            "/instances/{server_id}/automation-planned",
            get(handlers::automation_planned_between),
        )
        .route(
            "/instances/{server_id}/automation-log-format",
            get(handlers::automation_log_format),
        )
        .route(
            "/instances/{server_id}/automation-log-prefix",
            put(handlers::set_automation_log_prefix),
        )
        .route("/automation-log-prefix-test", post(handlers::test_automation_log_prefix))
        .route(
            "/instances/{server_id}/automation-pattern-test",
            post(handlers::test_automation_pattern),
        )
        .route("/automation-draft-inspect", post(handlers::inspect_automation_draft))
        .route("/automation-default-settings", get(handlers::get_automation_default_settings))
        .route("/automation-condition-format", post(handlers::format_automation_condition))
        .route("/automation-condition-parse", post(handlers::parse_automation_condition));

    let update_routes = Router::new().route("/update", get(handlers::check_update));

    let provisioning_routes =
        Router::new().route("/provisioning/inspect", post(handlers::inspect_server));

    let download_routes = Router::new()
        .route("/downloads", post(handlers::create_download).get(handlers::list_downloads))
        .route("/downloads/{id}", get(handlers::query_download))
        .route("/downloads/{id}", axum::routing::delete(handlers::cancel_download))
        .route("/downloads/{id}/clear", post(handlers::clear_download));

    // 事件推送：WebSocket 长连接；服务端主动推送，客户端按事件名分发。
    let event_routes = Router::new().route("/events/ws", get(crate::event::ws::events_ws));

    Router::new()
        .nest(API_PREFIX, instance_routes)
        .nest(API_PREFIX, instance_registry_routes)
        .nest(API_PREFIX, event_routes)
        .nest(API_PREFIX, provisioning_routes)
        .nest(API_PREFIX, settings_routes)
        .nest(API_PREFIX, legacy_migration_routes)
        .nest(API_PREFIX, system_routes)
        .nest(API_PREFIX, automation_routes)
        .nest(API_PREFIX, update_routes)
        .nest(API_PREFIX, download_routes)
        .merge(plugin_rpc_routes)
        .fallback_service(axctl_core::serve::spa(assets))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use sealantern_application::host::HostCapabilities;
    use tempfile::{TempDir, tempdir};
    use tower::ServiceExt;

    use super::*;

    async fn test_router() -> (Router, TempDir) {
        let directory = tempdir().expect("create temporary directory");
        let settings = std::sync::Arc::new(
            sealantern_application::service::CoreSettingsService::with_settings_file(
                directory.path().join("settings.json"),
            )
            .await
            .expect("create settings service"),
        );
        (
            build_router(
                AppServices::from_inner(settings, HostCapabilities::default()),
                Arc::new(ServerEventBus::with_default_capacity()),
                FrontendAssets::empty(),
            ),
            directory,
        )
    }

    #[cfg(debug_assertions)]
    #[tokio::test]
    async fn update_route_returns_snake_case_contract() {
        let (router, _directory) = test_router().await;

        let response = router
            .oneshot(
                Request::builder()
                    .uri("/api/update")
                    .body(Body::empty())
                    .expect("build request"),
            )
            .await
            .expect("call update route");

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .expect("read update response");
        let value: serde_json::Value =
            serde_json::from_slice(&body).expect("parse update response");
        assert!(value.get("has_update").is_some());
        assert!(value.get("latest_version").is_some());
        assert!(value.get("hasUpdate").is_none());
    }

    #[tokio::test]
    async fn update_route_rejects_post_requests() {
        let (router, _directory) = test_router().await;

        let response = router
            .oneshot(
                Request::post("/api/update")
                    .body(Body::empty())
                    .expect("build request"),
            )
            .await
            .expect("call update route");

        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn map_routes_report_missing_instance() {
        let (router, _directory) = test_router().await;

        for uri in [
            "/api/instances/missing/map",
            "/api/instances/missing/map/info",
            "/api/instances/missing/map/regions",
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::get(uri)
                        .body(Body::empty())
                        .expect("build request"),
                )
                .await
                .expect("call map route");

            assert_eq!(response.status(), StatusCode::NOT_FOUND, "uri {uri}");
            let body = axum::body::to_bytes(response.into_body(), 16 * 1024)
                .await
                .expect("read map response");
            let value: serde_json::Value =
                serde_json::from_slice(&body).expect("parse map error response");
            assert_eq!(value["code"], "instance_not_found", "uri {uri}");
        }
    }

    #[tokio::test]
    async fn plugin_rpc_requires_a_valid_bearer_token() {
        let (router, _directory) = test_router().await;

        let response = router
            .oneshot(
                Request::post("/api/rpc/plugin/v2/invoke")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .expect("build request"),
            )
            .await
            .expect("call plugin RPC route");

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers().contains_key("x-request-id"));
    }

    #[tokio::test]
    async fn registry_routes_live_under_a_separate_prefix() {
        // 名单维护操作按目录定位，挂在 `/instance-registry/*` 而非 `/instances/*`：
        // 后者会让静态段与 `{id}` 同层共位，撞名时静默走错语义。
        // 用 GET 探测该前缀（只注册了 POST/DELETE）——命中静态段返回 405；
        // 若误挂在 `/instances/*` 下，则会回退到 `{id}` 的 GET 并返回 404。
        let (router, _directory) = test_router().await;

        let response = router
            .oneshot(
                Request::get("/api/instance-registry/ignored-dirs")
                    .body(Body::empty())
                    .expect("build request"),
            )
            .await
            .expect("call route");

        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "registry prefix must be a real static route, not fall back to {{id}}"
        );
    }

    #[tokio::test]
    async fn extra_dir_routes_update_only_the_scan_registry() {
        let (router, directory) = test_router().await;
        let extra = directory.path().join("extra server");
        std::fs::create_dir(&extra).expect("create extra directory");
        let path = extra.to_str().expect("temporary directory must be UTF-8");
        let uri = "/api/instance-registry/extra-dirs";

        let update = |method, path: &str| {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::json!({ "path": path }).to_string()))
                .expect("build directory request");
            router.clone().oneshot(request)
        };
        // 注册表不再由 `/settings/all` 暴露，改从实例发现视图读取（同一次扫描快照）。
        let read_registry = || async {
            let response = router
                .clone()
                .oneshot(
                    Request::get("/api/instances/discovery")
                        .body(Body::empty())
                        .expect("build discovery request"),
                )
                .await
                .expect("read discovery");
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 32 * 1024)
                .await
                .expect("read discovery body");
            let view: serde_json::Value = serde_json::from_slice(&bytes).expect("parse discovery");
            serde_json::json!({
                "extra_server_dirs": view["extra_server_dirs"].clone(),
                "ignored_dirs": view["ignored_dirs"].clone(),
            })
        };

        let original = read_registry().await;
        for _ in 0..2 {
            let response = update(axum::http::Method::POST, path)
                .await
                .expect("add path");
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
        }
        let mut registered = original.clone();
        registered["extra_server_dirs"] = serde_json::json!([path]);
        assert_eq!(read_registry().await, registered);
        assert!(!extra.join("sl.json").exists());

        for _ in 0..2 {
            let response = update(axum::http::Method::DELETE, path)
                .await
                .expect("remove path");
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
        }
        assert_eq!(read_registry().await, original);
        assert!(extra.is_dir());

        let missing = directory.path().join("missing");
        let response = update(axum::http::Method::POST, missing.to_str().unwrap())
            .await
            .expect("reject missing path");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn instance_id_route_is_no_longer_shadowed_by_registry_paths() {
        // 回归防线：`/instances/ignored-dirs` 与 `/instances/reassign-id` 不得
        // 再注册为静态路由，否则同 id 的实例会被遮蔽。以 GET 探测——若存在
        // 静态段会返回 405，正常情况应落到 `{id}` 的 GET（实例不存在 → 404）。
        let (router, _directory) = test_router().await;

        for id in ["ignored-dirs", "reassign-id"] {
            let response = router
                .clone()
                .oneshot(
                    Request::get(format!("/api/instances/{id}"))
                        .body(Body::empty())
                        .expect("build request"),
                )
                .await
                .expect("call route");

            assert_ne!(
                response.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "id {id} must reach the dynamic route, not a static segment"
            );
        }
    }

    /// 发一个 GET 请求，只取状态码（响应体不一定是 JSON，例如 WebSocket 升级失败）。
    async fn get_status(router: &Router, uri: &str) -> StatusCode {
        router
            .clone()
            .oneshot(
                Request::get(uri)
                    .body(Body::empty())
                    .expect("build request"),
            )
            .await
            .expect("call route")
            .status()
    }

    #[tokio::test]
    async fn events_ws_route_is_mounted_and_rejects_plain_get() {
        let (router, _directory) = test_router().await;

        // 普通 GET（无 Upgrade 头）应由 WebSocket 提取器拒绝，而非落到 SPA fallback。
        let status = get_status(&router, "/api/events/ws").await;
        assert_ne!(status, StatusCode::NOT_FOUND, "事件路由应已挂载");
        assert_ne!(status, StatusCode::OK, "缺少 Upgrade 头不应升级成功");
    }

    // ------------------------------------------------------------ 自动任务

    const SERVER: &str = "srv";

    fn automation_draft(server_id: &str) -> serde_json::Value {
        use sealantern_contract::automation::{
            AutomationAction, AutomationSettings, AutomationTaskDraft, AutomationTrigger,
        };
        serde_json::to_value(AutomationTaskDraft {
            server_id: server_id.into(),
            name: "每日公告".into(),
            icon: None,
            icon_color: None,
            enabled: true,
            trigger: AutomationTrigger::Schedule { cron_expression: "0 0 4 * * *".into() },
            actions: vec![AutomationAction::Wait { id: "a1".into(), seconds: 1 }],
            settings: AutomationSettings::default(),
        })
        .expect("serialize draft")
    }

    /// 带一台服务器（`srv`）的路由。
    async fn automation_router() -> (Router, TempDir) {
        use sealantern_application::port::InstanceService;
        use sealantern_core::instance::{InstanceId, InstanceSpec, LocalLaunch, StartupMode};

        let directory = tempdir().expect("create temporary directory");
        let settings = std::sync::Arc::new(
            sealantern_application::service::CoreSettingsService::with_settings_file(
                directory.path().join("settings.json"),
            )
            .await
            .expect("create settings service"),
        );
        let services = AppServices::from_inner(settings, HostCapabilities::default());
        let server_dir = directory.path().join("instances").join(SERVER);
        std::fs::create_dir_all(&server_dir).expect("create server directory");
        let spec = InstanceSpec {
            id: InstanceId::new(SERVER).expect("instance id"),
            name: "测试服".into(),
            aliases: Vec::new(),
            core_type: "paper".into(),
            core_version: "1.20.4".into(),
            game_version: "1.20.4".into(),
            required_java: None,
            directory: server_dir.clone(),
            port: 25565,
            max_memory_mib: 1024,
            min_memory_mib: 512,
            created_at_unix_secs: 0,
            last_started_at_unix_secs: None,
            server_metadata: None,
            launch: LocalLaunch {
                startup_mode: StartupMode::Jar,
                startup_target: Some(server_dir.join("server.jar")),
                custom_command: None,
                custom_executable: None,
                custom_arguments: Vec::new(),
                java_executable: None,
                jvm_arguments: Vec::new(),
            },
        };
        InstanceService::create(services.instance().as_ref(), spec)
            .await
            .expect("create instance");
        (
            build_router(
                services,
                Arc::new(ServerEventBus::with_default_capacity()),
                FrontendAssets::empty(),
            ),
            directory,
        )
    }

    /// 发一个请求，返回状态码和 JSON 响应（没有响应体时为 `Null`）。
    async fn call(
        router: &Router,
        method: &str,
        uri: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let request = Request::builder().method(method).uri(uri);
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .expect("build request");
        let response = router.clone().oneshot(request).await.expect("call route");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("read response");
        let value = if bytes.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_slice(&bytes).expect("parse response")
        };
        (status, value)
    }

    #[tokio::test]
    async fn automation_routes_report_missing_servers_and_tasks() {
        let (router, _directory) = automation_router().await;
        let range = "from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z";
        let missing_server = [
            ("GET", "/api/instances/missing/automation-tasks".to_owned(), None),
            ("POST", "/api/automation-tasks".to_owned(), Some(automation_draft("missing"))),
            ("GET", format!("/api/instances/missing/automation-runs?{range}"), None),
            ("GET", "/api/instances/missing/automation-runs/r1".to_owned(), None),
            (
                "GET",
                "/api/instances/missing/automation-tasks/t1/runs?limit=10".to_owned(),
                None,
            ),
            (
                "GET",
                "/api/instances/missing/automation-tasks/t1/skipped?limit=10".to_owned(),
                None,
            ),
            ("GET", format!("/api/instances/missing/automation-skipped?{range}"), None),
            ("GET", format!("/api/instances/missing/automation-planned?{range}"), None),
            ("GET", "/api/instances/missing/automation-log-format".to_owned(), None),
            (
                "POST",
                "/api/instances/missing/automation-pattern-test".to_owned(),
                Some(serde_json::json!({ "part": "body", "pattern": "hi", "lines": [] })),
            ),
        ];
        for (method, uri, body) in missing_server {
            let (status, value) = call(&router, method, &uri, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
            assert_eq!(value["code"], "server_not_found", "{method} {uri}");
        }

        let missing_task = [
            ("GET", "/api/instances/srv/automation-tasks/missing", None),
            (
                "PUT",
                "/api/instances/srv/automation-tasks/missing",
                Some(automation_draft(SERVER)),
            ),
            ("DELETE", "/api/instances/srv/automation-tasks/missing", None),
            (
                "PUT",
                "/api/instances/srv/automation-tasks/missing/enabled",
                Some(serde_json::json!({ "enabled": true })),
            ),
            ("POST", "/api/instances/srv/automation-tasks/missing/run", None),
            ("POST", "/api/instances/srv/automation-tasks/missing/runs/r1/cancel", None),
            ("GET", "/api/instances/srv/automation-tasks/missing/active-runs", None),
            (
                "POST",
                "/api/instances/srv/automation-tasks/missing/dequeue",
                Some(serde_json::json!({ "run_ids": null })),
            ),
            ("POST", "/api/instances/srv/automation-tasks/missing/skipped-seen", None),
        ];
        for (method, uri, body) in missing_task {
            let (status, value) = call(&router, method, uri, body).await;
            if method == "GET" && uri == "/api/instances/srv/automation-tasks/missing" {
                // 取单个任务：没有时返回 null，不是错误
                assert_eq!((status, value), (StatusCode::OK, serde_json::Value::Null));
                continue;
            }
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
            assert_eq!(value["code"], "task_not_found", "{method} {uri}");
        }
    }

    #[tokio::test]
    async fn automation_routes_return_snake_case_contracts() {
        let (router, _directory) = automation_router().await;

        let (status, task) =
            call(&router, "POST", "/api/automation-tasks", Some(automation_draft(SERVER))).await;
        assert_eq!(status, StatusCode::CREATED);
        let id = task["id"].as_str().expect("task id").to_owned();
        assert_eq!(task["server_id"], SERVER);
        assert_eq!(task["run_count"], 0);
        assert!(task.get("next_run_at").is_some());

        let (status, list) =
            call(&router, "GET", "/api/instances/srv/automation-tasks", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list.as_array().map(Vec::len), Some(1));

        let (status, fetched) =
            call(&router, "GET", &format!("/api/instances/srv/automation-tasks/{id}"), None).await;
        assert_eq!((status, &fetched["id"]), (StatusCode::OK, &task["id"]));

        let mut renamed = automation_draft(SERVER);
        renamed["name"] = "改名".into();
        let (status, updated) = call(
            &router,
            "PUT",
            &format!("/api/instances/srv/automation-tasks/{id}"),
            Some(renamed),
        )
        .await;
        assert_eq!((status, &updated["name"]), (StatusCode::OK, &"改名".into()));

        let (status, disabled) = call(
            &router,
            "PUT",
            &format!("/api/instances/srv/automation-tasks/{id}/enabled"),
            Some(serde_json::json!({ "enabled": false })),
        )
        .await;
        assert_eq!((status, &disabled["enabled"]), (StatusCode::OK, &false.into()));
        call(
            &router,
            "PUT",
            &format!("/api/instances/srv/automation-tasks/{id}/enabled"),
            Some(serde_json::json!({ "enabled": true })),
        )
        .await;

        // 每天 4:00 的任务，未来两天里有两次计划
        let now = chrono::Utc::now();
        let range = format!(
            "from={}&to={}",
            now.format("%Y-%m-%dT%H:%M:%SZ"),
            (now + chrono::Duration::days(2)).format("%Y-%m-%dT%H:%M:%SZ")
        );
        let (status, planned) =
            call(&router, "GET", &format!("/api/instances/srv/automation-planned?{range}"), None)
                .await;
        assert_eq!(status, StatusCode::OK);
        let planned = planned.as_array().expect("planned list").clone();
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0]["task_id"], task["id"]);
        assert_eq!(planned[0]["task_name"], "改名");
        assert_eq!(planned[0]["times"][0]["count"], 2);
        assert!(planned[0]["times"][0]["start"].is_string());

        for uri in [
            format!("/api/instances/srv/automation-runs?{range}"),
            format!("/api/instances/srv/automation-skipped?{range}"),
            format!("/api/instances/srv/automation-tasks/{id}/active-runs"),
        ] {
            let (status, value) = call(&router, "GET", &uri, None).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert_eq!(value, serde_json::json!([]), "{uri}");
        }
        for uri in [
            format!("/api/instances/srv/automation-tasks/{id}/runs?limit=10"),
            format!("/api/instances/srv/automation-tasks/{id}/skipped?limit=10"),
        ] {
            let (status, value) = call(&router, "GET", &uri, None).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert_eq!(value["has_more"], false, "{uri}");
        }
        let (status, run) =
            call(&router, "GET", "/api/instances/srv/automation-runs/missing", None).await;
        assert_eq!((status, run), (StatusCode::OK, serde_json::Value::Null));

        let (status, format) =
            call(&router, "GET", "/api/instances/srv/automation-log-format", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(format.get("status").is_some());
        let (status, tested) = call(
            &router,
            "POST",
            "/api/instances/srv/automation-pattern-test",
            Some(serde_json::json!({ "part": "body", "pattern": "joined", "lines": ["Steve joined the game"] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(tested.get("lines").is_some());

        for (method, path, body) in [
            ("POST", "run", None),
            ("POST", "skipped-seen", None),
            ("POST", "dequeue", Some(serde_json::json!({ "run_ids": null }))),
        ] {
            let uri = format!("/api/instances/srv/automation-tasks/{id}/{path}");
            let (status, _) = call(&router, method, &uri, body).await;
            assert!(status.is_success(), "{method} {path}: {status}");
        }
        let uri = format!("/api/instances/srv/automation-tasks/{id}/runs/r1/cancel");
        let (status, _) = call(&router, "POST", &uri, None).await;
        assert!(status.is_success(), "cancel: {status}");
    }
}
