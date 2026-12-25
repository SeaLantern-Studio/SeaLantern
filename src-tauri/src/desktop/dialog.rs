//! 文件对话框命令。
//!
//! 实现 system 模块的文件选择、保存与文件夹选择接口：
//! `desktop_pick_jar_file` / `desktop_pick_archive_file` / `desktop_pick_startup_file` /
//! `desktop_pick_server_executable` / `desktop_pick_java_file` / `desktop_pick_save_file` /
//! `desktop_pick_folder` / `desktop_pick_image_file` / `desktop_open_folder` /
//! `desktop_save_text_file`。
//!
//! 对话框由 `tauri-plugin-dialog` 提供，采用回调 + 通道转发结果：
//! 选中返回路径字符串，取消返回 `null`。标题和文件类型名按软件语言显示（`crates/i18n`）。

use std::path::Path;

use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::oneshot;

/// 软件的语言（对话框标题和文件类型名按它显示）。
async fn app_language(app: &tauri::AppHandle) -> String {
    use sealantern_application::port::SettingsService;
    use tauri::Manager;
    match app.try_state::<sealantern_application::services::AppServices>() {
        Some(services) => services
            .settings()
            .get()
            .await
            .map(|settings| settings.language)
            .unwrap_or_default(),
        None => String::new(),
    }
}

fn text(language: &str, key: &str) -> String {
    sealantern_i18n::t(language, key, &[])
}

async fn await_dialog<T>(receiver: oneshot::Receiver<T>) -> Result<T, String> {
    receiver
        .await
        .map_err(|_| "Dialog error: dialog callback was dropped".to_owned())
}

/// 打开系统文件选择器选择 JAR 文件。
///
/// 返回选中文件的路径，取消则返回 `null`。
#[tauri::command(rename_all = "snake_case")]
pub async fn desktop_pick_jar_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let language = app_language(&app).await;
    let (tx, rx) = oneshot::channel();

    app.dialog()
        .file()
        .set_title(text(&language, "dialog.select_server_jar"))
        .add_filter(text(&language, "filter.jar"), &["jar"])
        .add_filter(text(&language, "filter.all"), &["*"])
        .pick_file(move |path| {
            let _ = tx.send(path.map(|p| p.to_string()));
        });

    await_dialog(rx).await
}

/// 打开系统文件选择器选择压缩包文件（.zip/.tar/.tar.gz/.tgz/.jar）。
///
/// 返回选中文件的路径，取消则返回 `null`。
#[tauri::command(rename_all = "snake_case")]
pub async fn desktop_pick_archive_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let language = app_language(&app).await;
    let (tx, rx) = oneshot::channel();

    app.dialog()
        .file()
        .set_title(text(&language, "dialog.select_server_file"))
        .add_filter(text(&language, "filter.server"), &["jar", "zip", "tar", "tgz", "gz"])
        .add_filter(text(&language, "filter.jar"), &["jar"])
        .add_filter(text(&language, "filter.zip"), &["zip"])
        .add_filter(text(&language, "filter.tar"), &["tar"])
        .add_filter(text(&language, "filter.compressed_tar"), &["tgz", "gz"])
        .add_filter(text(&language, "filter.all"), &["*"])
        .pick_file(move |path| {
            let _ = tx.send(path.map(|p| p.to_string()));
        });

    await_dialog(rx).await
}

/// 打开系统文件选择器选择启动文件。
///
/// `mode` 决定过滤器：`"jar"` / `"bat"` / `"sh"`，未知模式按 JAR 处理。
/// 返回选中文件的路径，取消则返回 `null`。
#[tauri::command(rename_all = "snake_case")]
pub async fn desktop_pick_startup_file(
    app: tauri::AppHandle,
    mode: String,
) -> Result<Option<String>, String> {
    let language = app_language(&app).await;
    let (tx, rx) = oneshot::channel();
    let mode = mode.to_ascii_lowercase();

    let mut dialog = app.dialog().file();
    match mode.as_str() {
        "bat" => {
            dialog = dialog
                .set_title(text(&language, "dialog.select_server_bat"))
                .add_filter(text(&language, "filter.bat"), &["bat"]);
        }
        "sh" => {
            dialog = dialog
                .set_title(text(&language, "dialog.select_server_sh"))
                .add_filter(text(&language, "filter.shell"), &["sh"]);
        }
        _ => {
            dialog = dialog
                .set_title(text(&language, "dialog.select_server_jar"))
                .add_filter(text(&language, "filter.jar"), &["jar"]);
        }
    }

    dialog
        .add_filter(text(&language, "filter.all"), &["*"])
        .pick_file(move |path| {
            let _ = tx.send(path.map(|p| p.to_string()));
        });

    await_dialog(rx).await
}

/// 打开系统文件选择器选择服务端可执行文件，同时返回启动模式。
///
/// 返回 `[路径, 启动模式]`，模式为 `"jar" | "bat" | "sh"`；取消则返回 `null`。
#[tauri::command(rename_all = "snake_case")]
pub async fn desktop_pick_server_executable(
    app: tauri::AppHandle,
) -> Result<Option<(String, String)>, String> {
    let language = app_language(&app).await;
    let (tx, rx) = oneshot::channel();

    app.dialog()
        .file()
        .set_title(text(&language, "dialog.select_server_executable"))
        .add_filter(text(&language, "filter.server"), &["jar", "bat", "sh"])
        .add_filter(text(&language, "filter.jar"), &["jar"])
        .add_filter(text(&language, "filter.bat"), &["bat"])
        .add_filter(text(&language, "filter.shell"), &["sh"])
        .add_filter(text(&language, "filter.all"), &["*"])
        .pick_file(move |path| {
            let result = path.map(|p| {
                let path_str = p.to_string();
                let ext = Path::new(&path_str)
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                let mode = match ext.as_str() {
                    "bat" => "bat",
                    "sh" => "sh",
                    _ => "jar",
                };
                (path_str, mode.to_string())
            });
            let _ = tx.send(result);
        });

    await_dialog(rx).await
}

/// 打开系统文件选择器选择 Java 可执行文件。
///
/// Windows 上按 `.exe` 过滤，其他平台不设扩展名过滤器（Java 二进制无扩展名）。
/// 返回选中文件的路径，取消则返回 `null`。
#[tauri::command(rename_all = "snake_case")]
pub async fn desktop_pick_java_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let language = app_language(&app).await;
    let (tx, rx) = oneshot::channel();

    #[cfg(target_os = "windows")]
    let dialog = app
        .dialog()
        .file()
        .add_filter(text(&language, "filter.java"), &["exe"]);
    #[cfg(not(target_os = "windows"))]
    let dialog = app.dialog().file();

    dialog
        .add_filter(text(&language, "filter.all"), &["*"])
        .pick_file(move |path| {
            let _ = tx.send(path.map(|p| p.to_string()));
        });

    await_dialog(rx).await
}

/// 打开系统文件保存对话框。
///
/// 返回保存路径，取消则返回 `null`。
#[tauri::command(rename_all = "snake_case")]
pub async fn desktop_pick_save_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let language = app_language(&app).await;
    let (tx, rx) = oneshot::channel();

    app.dialog()
        .file()
        .set_title(text(&language, "dialog.save_file"))
        .save_file(move |path| {
            let _ = tx.send(path.map(|p| p.to_string()));
        });

    await_dialog(rx).await
}

/// 让用户选择保存位置，把文本写进去。
///
/// `file_name` 是对话框里的默认文件名。返回保存路径，取消则返回 `null`。
#[tauri::command(rename_all = "snake_case")]
pub async fn desktop_save_text_file(
    app: tauri::AppHandle,
    file_name: String,
    content: String,
) -> Result<Option<String>, String> {
    let language = app_language(&app).await;
    let (tx, rx) = oneshot::channel();

    app.dialog()
        .file()
        .set_title(text(&language, "dialog.save_file"))
        .set_file_name(file_name)
        .save_file(move |path| {
            let _ = tx.send(path);
        });

    let Some(path) = await_dialog(rx).await? else {
        return Ok(None);
    };
    let path = path.into_path().map_err(|error| error.to_string())?;
    sealantern_infra::fs::write_atomic(&path, content.as_bytes())
        .await
        .map_err(|error| error.to_string())?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

/// 打开系统文件夹选择器。
///
/// 返回选中的文件夹路径，取消则返回 `null`。
#[tauri::command(rename_all = "snake_case")]
pub async fn desktop_pick_folder(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let language = app_language(&app).await;
    let (tx, rx) = oneshot::channel();

    app.dialog()
        .file()
        .set_title(text(&language, "dialog.select_folder"))
        .pick_folder(move |path| {
            let _ = tx.send(path.map(|p| p.to_string()));
        });

    await_dialog(rx).await
}

/// 打开系统文件选择器选择图片文件。
///
/// 返回选中文件的路径，取消则返回 `null`。
#[tauri::command(rename_all = "snake_case")]
pub async fn desktop_pick_image_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let language = app_language(&app).await;
    let (tx, rx) = oneshot::channel();

    app.dialog()
        .file()
        .set_title(text(&language, "dialog.select_image"))
        .add_filter(text(&language, "filter.images"), &["png", "jpg", "jpeg", "gif", "webp", "bmp"])
        .add_filter(text(&language, "filter.all"), &["*"])
        .pick_file(move |path| {
            let _ = tx.send(path.map(|p| p.to_string()));
        });

    await_dialog(rx).await
}

/// 在系统文件管理器中打开指定文件夹路径。
///
/// 使用 `tauri-plugin-opener` 打开文件夹，成功返回 `true`，失败返回错误信息。
#[tauri::command(rename_all = "snake_case")]
pub fn desktop_open_folder(app: tauri::AppHandle, path: String) -> Result<bool, String> {
    let path_buf = Path::new(&path);

    if !path_buf.exists() {
        return Err(format!("Path does not exist: {}", path));
    }

    if !path_buf.is_dir() {
        return Err(format!("Path is not a directory: {}", path));
    }

    // open_path 需要实现 Into<String> 的类型，将 PathBuf 转为字符串
    let path_str = path_buf
        .to_str()
        .ok_or_else(|| "Invalid path: contains non-UTF-8 characters".to_string())?
        .to_string();

    app.opener()
        .open_path(path_str, None::<&str>)
        .map_err(|e| format!("Failed to open folder: {}", e))?;

    Ok(true)
}
