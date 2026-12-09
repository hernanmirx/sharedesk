; ShareDesk All-in-One Windows Installer (Inno Setup 6)
; Incluye:
;   - sharedesk.exe (GUI nativa + Host + Viewer + Servicio Windows)
;   - ffmpeg.exe    (build estatico x64 con H.264/HEVC/AV1 HW+SW y Opus; sin DLLs externas)
;   - Configuracion automatica de servicio 24/7 (pantalla de bloqueo) y regla de Firewall

#ifndef AppVersion
  #define AppVersion "0.2.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\dist\windows"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

#define AppName "ShareDesk"
#define AppPublisher "ShareDesk"
#define AppURL "https://sharedesk.mirx.com.ar"
#define AppExeName "sharedesk.exe"

[Setup]
AppId={{7B6F5E3A-9C4D-4E81-A8E7-2D9B3F4C6A10}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}
AppUpdatesURL={#AppURL}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
AllowNoIcons=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=ShareDesk-Setup-{#AppVersion}-x64
SetupIconFile=..\..\crates\sharedesk-app\assets\sharedesk.ico
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#AppName} {#AppVersion}
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
CloseApplications=force
RestartApplications=no
MinVersion=10.0

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
spanish.TaskDesktop=Crear acceso directo en el Escritorio
spanish.TaskService=Instalar servicio 24/7 (permite ver y desbloquear la pantalla de bloqueo de Windows)
spanish.TaskFirewall=Configurar regla en el Firewall de Windows (recomendado para conexiones P2P)
spanish.GroupAdditional=Opciones adicionales:
spanish.StoppingPrevious=Deteniendo instancias anteriores de ShareDesk...
spanish.ConfiguringService=Configurando servicio 24/7 ShareDeskHost...
spanish.ConfiguringFirewall=Configurando regla en el Firewall de Windows...
english.TaskDesktop=Create a Desktop shortcut
english.TaskService=Install 24/7 Windows Service (enables Windows Lock Screen access)
english.TaskFirewall=Add Windows Firewall rule (recommended for P2P connections)
english.GroupAdditional=Additional options:
english.StoppingPrevious=Stopping previous ShareDesk instances...
english.ConfiguringService=Configuring 24/7 ShareDeskHost service...
english.ConfiguringFirewall=Configuring Windows Firewall rule...

[Tasks]
Name: "desktopicon"; Description: "{cm:TaskDesktop}"; GroupDescription: "{cm:GroupAdditional}"
Name: "service"; Description: "{cm:TaskService}"; GroupDescription: "{cm:GroupAdditional}"
Name: "firewall"; Description: "{cm:TaskFirewall}"; GroupDescription: "{cm:GroupAdditional}"

[Dirs]
Name: "{commonappdata}\ShareDesk"; Permissions: users-modify

[Files]
Source: "{#SourceDir}\sharedesk.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[Code]
procedure ExecHidden(const Exe, Params: String);
var
  ResultCode: Integer;
begin
  Exec(Exe, Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

procedure StopExistingShareDesk();
var
  ScExe: String;
  TaskkillExe: String;
begin
  ScExe := ExpandConstant('{sys}\sc.exe');
  TaskkillExe := ExpandConstant('{sys}\taskkill.exe');

  ExecHidden(ScExe, 'stop ShareDeskHost');
  Sleep(800);
  ExecHidden(TaskkillExe, '/F /IM sharedesk.exe');
  Sleep(400);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopExistingShareDesk();
  Result := '';
end;

procedure InstallWindowsService();
var
  ScExe: String;
  IcaclsExe: String;
  AppExe: String;
  DataDir: String;
  BinPathArg: String;
begin
  ScExe := ExpandConstant('{sys}\sc.exe');
  IcaclsExe := ExpandConstant('{sys}\icacls.exe');
  AppExe := ExpandConstant('{app}\{#AppExeName}');
  DataDir := ExpandConstant('{commonappdata}\ShareDesk');

  ForceDirectories(DataDir);
  ExecHidden(IcaclsExe, '"' + DataDir + '" /grant *S-1-5-32-545:(OI)(CI)M');

  ExecHidden(ScExe, 'stop ShareDeskHost');
  Sleep(600);
  ExecHidden(ScExe, 'delete ShareDeskHost');
  Sleep(600);

  BinPathArg := 'create ShareDeskHost binPath= "\"' + AppExe + '\" --windows-service" start= auto DisplayName= "ShareDesk Remote Desktop Host"';
  ExecHidden(ScExe, BinPathArg);
  ExecHidden(ScExe, 'description ShareDeskHost "Mantiene este equipo disponible 24/7 en ShareDesk incluso en la pantalla de bloqueo de Windows."');
  ExecHidden(ScExe, 'failure ShareDeskHost reset= 60 actions= restart/3000/restart/3000/restart/3000');
  ExecHidden(ScExe, 'start ShareDeskHost');
end;

procedure ConfigureFirewallRule();
var
  NetshExe: String;
  AppExe: String;
begin
  NetshExe := ExpandConstant('{sys}\netsh.exe');
  AppExe := ExpandConstant('{app}\{#AppExeName}');

  ExecHidden(NetshExe, 'advfirewall firewall delete rule name="ShareDesk"');
  ExecHidden(NetshExe, 'advfirewall firewall add rule name="ShareDesk" dir=in action=allow program="' + AppExe + '" enable=yes profile=any');
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    if WizardIsTaskSelected('firewall') then
      ConfigureFirewallRule();
    if WizardIsTaskSelected('service') then
      InstallWindowsService();
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ScExe: String;
  NetshExe: String;
  TaskkillExe: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    ScExe := ExpandConstant('{sys}\sc.exe');
    NetshExe := ExpandConstant('{sys}\netsh.exe');
    TaskkillExe := ExpandConstant('{sys}\taskkill.exe');

    ExecHidden(ScExe, 'stop ShareDeskHost');
    Sleep(800);
    ExecHidden(TaskkillExe, '/F /IM sharedesk.exe');
    Sleep(400);
    ExecHidden(ScExe, 'delete ShareDeskHost');
    ExecHidden(NetshExe, 'advfirewall firewall delete rule name="ShareDesk"');
  end;
end;

