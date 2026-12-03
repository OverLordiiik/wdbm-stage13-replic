; Установщик Wireless Device Battery Monitor (Inno Setup 6).
;
; - Установка в профиль пользователя (%LOCALAPPDATA%\Programs), без прав
;   администратора.
; - Ярлык в меню «Пуск», по желанию — на рабочем столе.
; - По желанию — автозапуск через HKCU\...\Run (то же значение, которым
;   управляет сама программа, поэтому дублей не возникает).
; - Ярлык в «Пуске» несёт идентификатор приложения (AppUserModelID) для
;   уведомлений Windows; ключ HKCU\Software\Classes\AppUserModelId\…,
;   который программа создаёт при первом уведомлении, удаляется при удалении.
; - При удалении предлагается удалить настройки, журнал и отчёты диагностики;
;   файлы обновления (.bak, .new, .failed) удаляются всегда.
;
; Сборка: ISCC.exe /DAppVersion=0.1.0 installer\wdbm.iss
; (обычно вызывается из scripts\build.ps1).

#define AppName "Wireless Device Battery Monitor"
#define AppId "WirelessDeviceBatteryMonitor"
#define AppExe "WirelessDeviceBatteryMonitor.exe"
; Совпадает с AUMID в crates/wdbm-app/src/platform/toast.rs.
#define AppUserModelId "WDBM.WirelessDeviceBatteryMonitor"
#ifndef AppVersion
  #define AppVersion "0.13.0"
#endif

[Setup]
AppId={{8C1F7B2E-5D3A-4E8B-9F21-6A7D4C3B2E10}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=WDBM contributors
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir=..\dist
OutputBaseFilename=WDBM-Setup-{#AppVersion}-x64
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
LicenseFile=..\LICENSE
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
russian.DeleteUserData=Удалить настройки и журнал программы?%n%nЕсли вы планируете установить программу снова, выберите «Нет».
english.DeleteUserData=Delete the app settings and log?%n%nChoose "No" if you plan to reinstall the app.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostart"; Description: "{cm:AutoStartProgram,{#AppName}}"; GroupDescription: "{cm:AutoStartProgramGroupDescription}"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; AppUserModelID: "{#AppUserModelId}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#AppId}"; ValueData: """{app}\{#AppExe}"" --minimized"; Flags: uninsdeletevalue; Tasks: autostart

; Регистрация уведомлений: установщик создаёт пустой ключ, значения
; (имя, значок) записывает программа. При удалении ключ удаляется.
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\{#AppUserModelId}"; Flags: uninsdeletekey

; Файлы, которые остаются после обновления программы (резервная копия,
; незавершённая замена, неудачная версия).
[UninstallDelete]
Type: files; Name: "{app}\{#AppExe}.bak"
Type: files; Name: "{app}\{#AppExe}.new"
Type: files; Name: "{app}\{#AppExe}.failed"

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/IM {#AppExe} /F"; Flags: runhidden; RunOnceId: "StopApp"

[Code]
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    // Автозапуск мог быть включён из настроек программы — убираем и его.
    RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', '{#AppId}');
  end;
  if CurUninstallStep = usPostUninstall then
  begin
    DataDir := ExpandConstant('{localappdata}\{#AppId}');
    if DirExists(DataDir) then
      if SuppressibleMsgBox(CustomMessage('DeleteUserData'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES then
        DelTree(DataDir, True, True, True);
  end;
end;
