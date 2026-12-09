; Sea Lantern 的 NSIS 安装钩子（tauri.conf.json 的 bundle.windows.nsis.installerHooks）。

; 卸载后删掉软件发系统通知前登记的程序 ID（见 src-tauri/src/desktop/notification/app_id.rs）。
!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegKey HKCU "Software\Classes\AppUserModelId\${BUNDLEID}"
!macroend
