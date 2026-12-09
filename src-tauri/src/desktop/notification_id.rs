//! Windows 便携版的通知身份登记。
//!
//! Windows 只显示登记过的程序 ID 发出的通知，没登记的会被悄悄丢掉；而且一个 ID
//! 在没登记时发过通知，之后再登记，通知上也只显示一串 ID，不显示名称和图标。
//!
//! 安装包会建开始菜单快捷方式并在里面写上 ID，便携版没有。所以每次运行第一次发系统通知
//! 之前检查一次：注册表里登记过，或者下面两个快捷方式之一带着本程序的 ID，就什么都不做；
//! 都没有时，在当前用户的注册表里登记名称和图标。
//!
//! 快捷方式的位置来自 Tauri 2.10 的安装模板：
//! - NSIS：默认只装给当前用户，没设开始菜单目录，放在当前用户开始菜单的 `Programs` 下；
//! - MSI：固定装给所有用户，放在所有用户开始菜单 `Programs` 下以产品名命名的子目录里。
//!
//! 改了 `tauri.conf.json` 里 NSIS 的安装方式（`installMode`）或开始菜单目录
//! （`startMenuFolder`），这里的路径也要跟着改。

use tauri::AppHandle;

/// 发系统通知之前调用：本次运行第一次调用时检查并按需登记，之后直接返回。
pub fn ensure(app: &AppHandle) {
    #[cfg(windows)]
    {
        static CHECKED: std::sync::Once = std::sync::Once::new();
        CHECKED.call_once(|| imp::ensure(app));
    }
    #[cfg(not(windows))]
    let _ = app;
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use tauri::{AppHandle, Manager};
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::{
        COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::{
        GPS_DEFAULT, IPropertyStore, SHGetPropertyStoreFromParsingName,
    };
    use windows::Win32::UI::Shell::{
        FOLDERID_CommonPrograms, FOLDERID_Programs, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    };
    use windows::core::{GUID, HSTRING};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE,
        REG_SZ, RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegSetValueExW,
    };

    const TARGET: &str = "sealantern.tauri.notification_id";
    const ICON: &[u8] = include_bytes!("../../icons/128x128.png");
    const ICON_FILE: &str = "notification-icon.png";

    pub(super) fn ensure(app: &AppHandle) {
        // 开发时（从 target\debug、target\release 运行）通知插件借用 PowerShell 的 ID，
        // 不用本程序的 ID，判断方法和插件一致。
        if is_dev_build() {
            return;
        }
        let config = app.config();
        let id = config.identifier.as_str();
        let name = config.product_name.as_deref().unwrap_or(id);

        if registry_has(id) {
            return;
        }
        let shortcuts = [
            known_folder(&FOLDERID_Programs).map(|dir| dir.join(format!("{name}.lnk"))),
            known_folder(&FOLDERID_CommonPrograms)
                .map(|dir| dir.join(name).join(format!("{name}.lnk"))),
        ];
        let com = Com::init();
        let installed = shortcuts
            .iter()
            .flatten()
            .any(|path| shortcut_id(path).as_deref() == Some(id));
        drop(com);
        if installed {
            return;
        }

        match register(app, id, name) {
            Ok(()) => tracing::info!(target: TARGET, id, "registered notification app id"),
            Err(error) => {
                tracing::warn!(target: TARGET, id, %error, "failed to register notification app id")
            }
        }
    }

    fn is_dev_build() -> bool {
        let Ok(exe) = tauri::utils::platform::current_exe() else {
            return false;
        };
        exe.parent().is_some_and(|dir| {
            dir.ends_with(Path::new("target").join("debug"))
                || dir.ends_with(Path::new("target").join("release"))
        })
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn key_path(id: &str) -> Vec<u16> {
        wide(&format!(r"Software\Classes\AppUserModelId\{id}"))
    }

    /// 当前用户或全机的注册表里登记过这个 ID。
    fn registry_has(id: &str) -> bool {
        let path = key_path(id);
        [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .into_iter()
            .any(|root| {
                let mut key: HKEY = std::ptr::null_mut();
                let opened = unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut key) };
                if opened == 0 {
                    unsafe { RegCloseKey(key) };
                }
                opened == 0
            })
    }

    fn known_folder(id: &GUID) -> Option<PathBuf> {
        let path = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok()?;
        let text = unsafe { path.to_string() };
        unsafe { CoTaskMemFree(Some(path.as_ptr().cast())) };
        text.ok().map(PathBuf::from)
    }

    /// 快捷方式里记录的程序 ID；文件不存在或没有 ID 时为 `None`。
    fn shortcut_id(path: &Path) -> Option<String> {
        if !path.is_file() {
            return None;
        }
        let store: IPropertyStore = unsafe {
            SHGetPropertyStoreFromParsingName(&HSTRING::from(path.as_os_str()), None, GPS_DEFAULT)
        }
        .ok()?;
        let value = unsafe { store.GetValue(&PKEY_AppUserModel_ID) }.ok()?;
        let text = unsafe { PropVariantToStringAlloc(&value) }.ok()?;
        let id = unsafe { text.to_string() };
        unsafe { CoTaskMemFree(Some(text.as_ptr().cast())) };
        id.ok().filter(|id| !id.is_empty())
    }

    /// 在当前用户的注册表里登记名称和图标。图标放在本地数据目录，注册表只记路径。
    fn register(app: &AppHandle, id: &str, name: &str) -> Result<(), String> {
        let dir = app
            .path()
            .app_local_data_dir()
            .map_err(|error| error.to_string())?;
        std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        let icon = dir.join(ICON_FILE);
        std::fs::write(&icon, ICON).map_err(|error| error.to_string())?;

        let path = key_path(id);
        let mut key: HKEY = std::ptr::null_mut();
        let created = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                std::ptr::null(),
                &mut key,
                std::ptr::null_mut(),
            )
        };
        if created != 0 {
            return Err(format!("RegCreateKeyExW failed: {created}"));
        }
        let icon: Vec<u16> = icon.as_os_str().encode_wide().chain(Some(0)).collect();
        let result = set_string(key, "DisplayName", &wide(name))
            .and_then(|()| set_string(key, "IconUri", &icon));
        unsafe { RegCloseKey(key) };
        result
    }

    fn set_string(key: HKEY, name: &str, value: &[u16]) -> Result<(), String> {
        let set = unsafe {
            RegSetValueExW(
                key,
                wide(name).as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                size_of_val(value) as u32,
            )
        };
        if set == 0 {
            Ok(())
        } else {
            Err(format!("RegSetValueExW({name}) failed: {set}"))
        }
    }

    /// 读快捷方式属性要用 COM；这个线程之前没初始化过时在这里初始化，用完释放。
    struct Com {
        owned: bool,
    }

    impl Com {
        fn init() -> Self {
            let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            // 已经以别的方式初始化过（RPC_E_CHANGED_MODE）时照常可用，只是不归这里释放
            Self { owned: result.is_ok() }
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            if self.owned {
                unsafe { CoUninitialize() };
            }
        }
    }
}
