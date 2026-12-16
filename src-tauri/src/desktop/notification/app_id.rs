//! Windows：发系统通知前确认本程序的 ID 已登记。
//!
//! Windows 只显示登记过的程序 ID 发出的通知，没登记的会被悄悄丢掉；而且一个 ID
//! 在没登记时发过通知，之后再登记，通知上也只显示一串 ID，不显示名称和图标。
//! 安装包会在开始菜单快捷方式里写上 ID，便携版没有，快捷方式也可能被用户删掉，
//! 所以每次发通知前都检查当前用户的注册表
//! `HKCU\Software\Classes\AppUserModelId\<identifier>`，没有、或者名称和图标路径
//! 和现在的不一样（便携版换了文件夹、安装版换了安装目录）就重新写上。
//!
//! - 名称用配置里的 `productName`；图标指向程序目录里的 `icons\128x128.png`
//!   （安装包的资源和便携版压缩包里都带着这张图）。
//! - 开发时（从 `target\debug`、`target\release` 运行）通知插件借用 PowerShell 的 ID，
//!   不用本程序的 ID，所以跳过，判断方法和插件一致。
//! - 卸载安装版时由安装包删掉这一项（`src-tauri/windows/` 里的卸载钩子和组件）。

use tauri::AppHandle;

pub fn ensure(app: &AppHandle) {
    #[cfg(windows)]
    imp::ensure(app);
    #[cfg(not(windows))]
    let _ = app;
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use tauri::{AppHandle, Manager};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
        RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW,
    };

    const TARGET: &str = "sealantern.tauri.notification";

    pub(super) fn ensure(app: &AppHandle) {
        if is_dev_build() {
            return;
        }
        let config = app.config();
        let id = config.identifier.as_str();
        let path = wide(&format!(r"Software\Classes\AppUserModelId\{id}"));
        let name = config.product_name.as_deref().unwrap_or(id);
        let icon = app
            .path()
            .resource_dir()
            .ok()
            .map(|dir| dir.join("icons").join("128x128.png"));
        let icon_text: Option<Vec<u16>> = icon
            .as_ref()
            .map(|icon| icon.as_os_str().encode_wide().collect());
        if read_string(&path, "DisplayName") == Some(name.encode_utf16().collect::<Vec<u16>>())
            && (icon_text.is_none() || read_string(&path, "IconUri") == icon_text)
        {
            return;
        }
        match register(&path, name, icon.as_deref()) {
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

    /// 读登记项里的一个字符串值（不含结尾的 0），键或值不存在时为空。
    fn read_string(path: &[u16], name: &str) -> Option<Vec<u16>> {
        let name = wide(name);
        let mut size: u32 = 0;
        let found = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if found != 0 {
            return None;
        }
        let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
        let read = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if read != 0 {
            return None;
        }
        let end = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        buffer.truncate(end);
        Some(buffer)
    }

    fn register(path: &[u16], name: &str, icon: Option<&Path>) -> Result<(), String> {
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
        let mut result = set_string(key, "DisplayName", &wide(name));
        if let (Ok(()), Some(icon)) = (&result, icon) {
            let icon: Vec<u16> = icon.as_os_str().encode_wide().chain(Some(0)).collect();
            result = set_string(key, "IconUri", &icon);
        }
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
}
