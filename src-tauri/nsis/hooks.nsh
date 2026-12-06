; Registers Ora's out-of-process COM LocalServer32 CLSID and AppUserModelId CustomActivator
; for Windows 10/11 Action Center interactive Toast Notification callbacks, and removes them cleanly
; when uninstalling (preserving during /UPDATE until NSIS_HOOK_POSTINSTALL refreshes them).
; Tauri's bundled shell.nsh also stamps PKEY_AppUserModel_ID = "${BUNDLEID}" onto Start Menu shortcuts.

!macro NSIS_HOOK_POSTINSTALL
  WriteRegStr HKCU "Software\Classes\CLSID\{B5F8D34A-1E3B-4A6D-9C28-7E4A6F1092B1}" "" "Ora Notification Activator"
  WriteRegStr HKCU "Software\Classes\CLSID\{B5F8D34A-1E3B-4A6D-9C28-7E4A6F1092B1}\LocalServer32" "" '"$INSTDIR\${MAINBINARYNAME}.exe" -Embedding'
  WriteRegStr HKCU "Software\Classes\AppUserModelId\${BUNDLEID}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr HKCU "Software\Classes\AppUserModelId\${BUNDLEID}" "CustomActivator" "{B5F8D34A-1E3B-4A6D-9C28-7E4A6F1092B1}"
  WriteRegStr HKCU "Software\Classes\AppUserModelId\${BUNDLEID}" "IconUri" "$INSTDIR\${MAINBINARYNAME}.exe"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    DeleteRegKey HKCU "Software\Classes\CLSID\{B5F8D34A-1E3B-4A6D-9C28-7E4A6F1092B1}"
    DeleteRegKey HKCU "Software\Classes\AppUserModelId\${BUNDLEID}"
  ${EndIf}
!macroend
