//! 系统托盘与轻量模式入口。

use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{App, AppHandle, Manager, Wry};

use super::auto_lightweight::AutoLightweightState;
use super::lightweight;
use super::window_state::{
    self as window_lifecycle, MAIN_WINDOW_LABEL, MainWindowMode, MainWindowState,
};

const SHOW_MENU_ID: &str = "tray-show";
const LIGHT_WEIGHT_MENU_ID: &str = "tray-light-weight";
const QUIT_MENU_ID: &str = "tray-quit";

struct TrayMenuState {
    show: MenuItem<Wry>,
    light_weight: CheckMenuItem<Wry>,
    quit: MenuItem<Wry>,
}

/// 菜单文字按软件语言（`crates/i18n`）。
pub fn setup(app: &mut App, language: &str) -> Result<(), Box<dyn std::error::Error>> {
    let text = |key: &str| sealantern_i18n::t(language, key, &[]);
    let show = MenuItem::with_id(app, SHOW_MENU_ID, text("tray.show"), true, None::<&str>)?;
    let light_weight = CheckMenuItem::with_id(
        app,
        LIGHT_WEIGHT_MENU_ID,
        text("tray.light_weight"),
        true,
        false,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, QUIT_MENU_ID, text("tray.quit"), true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &light_weight, &quit])?;
    app.state::<MainWindowState>()
        .set_tray_item(light_weight.clone());
    app.manage(TrayMenuState { show, light_weight, quit });

    let icon = app
        .default_window_icon()
        .cloned()
        .ok_or_else(|| std::io::Error::other("default application icon is unavailable"))?;
    TrayIconBuilder::new()
        .icon(icon)
        .tooltip("Sea Lantern")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            SHOW_MENU_ID => show_main_window(app),
            LIGHT_WEIGHT_MENU_ID => {
                if let Err(error) = toggle_light_weight_mode(app) {
                    tracing::error!(%error, "failed to toggle lightweight mode");
                }
            }
            QUIT_MENU_ID => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                show_main_window(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

/// 改了语言（保存、导入、重置设置）后，托盘菜单原地换文字。
pub fn set_language(app: &AppHandle, language: &str) {
    let Some(state) = app.try_state::<TrayMenuState>() else {
        return;
    };
    let text = |key: &str| sealantern_i18n::t(language, key, &[]);
    let results = [
        state.show.set_text(text("tray.show")),
        state.light_weight.set_text(text("tray.light_weight")),
        state.quit.set_text(text("tray.quit")),
    ];
    for error in results.into_iter().filter_map(Result::err) {
        tracing::warn!(%error, "failed to update tray menu text");
    }
}

pub fn show_main_window(app: &AppHandle) {
    app.state::<AutoLightweightState>().cancel();
    if let Err(error) = reveal_main_window(app) {
        tracing::error!(%error, "failed to show the main window from tray");
    }
}

pub fn show_when_ready(app: &AppHandle) {
    if app.state::<MainWindowState>().mode() == MainWindowMode::Hidden {
        show_main_window(app);
    }
}

fn reveal_main_window(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<MainWindowState>();
    let mut transition = state.begin_transition()?;
    if app.get_webview_window(MAIN_WINDOW_LABEL).is_none()
        && transition.mode() != MainWindowMode::Background
    {
        transition.move_to(MainWindowMode::Background)?;
    }
    if transition.mode() == MainWindowMode::Background {
        return lightweight::leave(app, &mut transition);
    }
    window_lifecycle::show(app, &mut transition)
}

fn toggle_light_weight_mode(app: &AppHandle) -> Result<(), String> {
    app.state::<AutoLightweightState>().cancel();
    let state = app.state::<MainWindowState>();
    let mut transition = state.begin_transition()?;
    if transition.mode() == MainWindowMode::Background {
        lightweight::leave(app, &mut transition)
    } else {
        lightweight::enter(app, &mut transition)
    }
}

/// 隐藏主窗口但保留 WebView，用于最小化到托盘。
#[tauri::command]
pub fn hide_main_window(app: AppHandle) -> Result<(), String> {
    window_lifecycle::hide(&app)?;
    schedule_auto_lightweight(&app);
    Ok(())
}

/// 显示主窗口；处于轻量模式时先重建 WebView。
#[tauri::command]
pub fn restore_main_window(app: AppHandle) -> Result<(), String> {
    app.state::<AutoLightweightState>().cancel();
    reveal_main_window(&app)
}

/// 切换轻量模式：销毁主 WebView，同时保持后台服务运行。
#[tauri::command]
pub fn toggle_light_weight(app: AppHandle) -> Result<(), String> {
    toggle_light_weight_mode(&app)
}

pub fn schedule_auto_lightweight(app: &AppHandle) {
    let timer = app.state::<AutoLightweightState>();
    let Some(delay) = timer.delay() else {
        timer.cancel();
        return;
    };
    if app.state::<MainWindowState>().mode() != MainWindowMode::Hidden {
        timer.cancel();
        return;
    }

    let app = app.clone();
    timer.schedule(delay, move |ticket| {
        let state = app.state::<MainWindowState>();
        let Ok(mut transition) = state.begin_transition() else {
            return;
        };
        if !ticket.is_current() || transition.mode() != MainWindowMode::Hidden {
            return;
        }
        app.state::<AutoLightweightState>().cancel();
        if let Err(error) = lightweight::enter(&app, &mut transition) {
            tracing::error!(%error, "failed to enter lightweight mode automatically");
        }
    });
}
