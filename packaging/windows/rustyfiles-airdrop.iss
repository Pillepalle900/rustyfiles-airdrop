; One setup for rustyfiles with AirDrop built in (made by build.ps1 beside this file).
;
; AirDrop's radio and engine are nekodrop's (GPL-2.0, https://github.com/zheznanohana/nekodrop): its own setup is carried unchanged and
; run silently. What this script changes afterwards: nekodrop's own window and menus are turned off, and its service no longer starts
; with Windows but when AirDrop is opened in rustyfiles, so the Wi-Fi card stays with Windows until then.
#ifndef AppVersion
  #error Run build.ps1
#endif
#define NekoKey "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{6C1F2E7A-4B8E-4E57-9C61-5E2B1D0A9F31}_is1"

[Setup]
AppId={{B0B4D0C5-6C0B-4B6B-9B0E-0F5B8C1C7A52}
AppName=rustyfiles with AirDrop (unofficial fork)
AppPublisherURL=https://github.com/Pillepalle900/rustyfiles-airdrop
AppVersion={#AppVersion}
DefaultDirName={autopf}\rustyfiles
DisableProgramGroupPage=yes
; (the Wi-Fi driver and its service need it)
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19041
OutputDir={#Out}
OutputBaseFilename=rustyfiles-airdrop-setup
SolidCompression=yes
WizardStyle=modern
SetupIconFile=..\..\crates\rf-app\assets\rustyfiles.ico
UninstallDisplayIcon={app}\rustyfiles.exe
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"
Name: "tr"; MessagesFile: "compiler:Languages\Turkish.isl"

[CustomMessages]
en.AirDrop=AirDrop (sets up a Wi-Fi driver and a certificate for it on this PC; needs the internet)
de.AirDrop=AirDrop (richtet auf diesem PC einen WLAN-Treiber und ein Zertifikat dafür ein; braucht Internet)
tr.AirDrop=AirDrop (bu bilgisayara bir Wi-Fi sürücüsü ve sertifikasını kurar; internet gerekir)
en.Installing=Setting up AirDrop (about a minute)…
de.Installing=AirDrop wird eingerichtet (etwa eine Minute)…
tr.Installing=AirDrop kuruluyor (yaklaşık bir dakika)…
en.Failed=rustyfiles is installed, but AirDrop could not be set up. Details:%n%1
de.Failed=rustyfiles ist installiert, aber AirDrop konnte nicht eingerichtet werden. Einzelheiten:%n%1
tr.Failed=rustyfiles kuruldu, ancak AirDrop kurulamadı. Ayrıntılar:%n%1

[Tasks]
Name: "airdrop"; Description: "{cm:AirDrop}"
Name: "desktop"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#Bin}\rustyfiles.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\directlook.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\rustyfiles-shellguard.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\rustyfiles-elevated.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\rustyfiles_dialog.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\THIRD-PARTY-NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "AIRDROP-NOTICE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Neko}"; DestDir: "{tmp}"; DestName: "nekodrop-setup.exe"; Flags: nocompression deleteafterinstall; Tasks: airdrop; Check: not NekoThere

[Icons]
Name: "{autoprograms}\rustyfiles"; Filename: "{app}\rustyfiles.exe"
Name: "{autodesktop}\rustyfiles"; Filename: "{app}\rustyfiles.exe"; Tasks: desktop

[Run]
Filename: "{app}\rustyfiles.exe"; Description: "{cm:LaunchProgram,rustyfiles}"; Flags: postinstall nowait skipifsilent runasoriginaluser

[UninstallRun]
; (rustyfiles takes back what it registered: the default file manager, the dialogs, its links)
Filename: "{app}\rustyfiles.exe"; Parameters: "--veloapp-uninstall {#AppVersion}"; Flags: runhidden waituntilterminated; RunOnceId: "rustyfiles-hook"

[Code]
var
  Had: Boolean;

function InitializeSetup: Boolean;
begin
  // (someone's own nekodrop is left as it is, here and when rustyfiles is removed)
  Had := RegKeyExists(HKLM64, '{#NekoKey}');
  Result := True;
end;

function NekoThere: Boolean;
begin
  Result := Had;
end;

function Quiet(const Exe, Params: String): Integer;
begin
  if not Exec(Exe, Params, '', SW_HIDE, ewWaitUntilTerminated, Result) then
    Result := -1;
  Log(Format('%s %s: %d', [Exe, Params, Result]));
end;

procedure SetUpAirDrop;
var
  Dir: String;
  Code: Integer;
begin
  WizardForm.StatusLabel.Caption := CustomMessage('Installing');
  WizardForm.ProgressGauge.Style := npbstMarquee;
  try
    Code := Quiet(ExpandConstant('{tmp}\nekodrop-setup.exe'), '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /TASKS=""');
    // (also after a failure: what is there has to go with rustyfiles)
    if RegKeyExists(HKLM64, '{#NekoKey}') then
      RegWriteDWordValue(HKLM64, 'SOFTWARE\rustyfiles', 'AirDropSetUp', 1);
    if Code <> 0 then
    begin
      SuppressibleMsgBox(FmtMessage(CustomMessage('Failed'), [ExpandConstant('{commonappdata}\nekodrop\install.log')]), mbError, MB_OK, IDOK);
      Exit;
    end;
    if not RegQueryStringValue(HKLM64, '{#NekoKey}', 'InstallLocation', Dir) then Exit;
    // Its silent setup starts its own client: rustyfiles is the window here.
    Sleep(3000);
    Quiet(ExpandConstant('{sys}\taskkill.exe'), '/f /im nekodrop.exe');
    ExecAsOriginalUser(AddBackslash(Dir) + 'nekodrop.exe', '--unregister', Dir, SW_HIDE, ewWaitUntilTerminated, Code);
    DelTree(ExpandConstant('{autoprograms}\nekodrop'), True, True, True);
    // Off until AirDrop is opened: started by hand, and by the signed-in user (RP start, WP stop; the rest is Windows' default).
    Quiet(ExpandConstant('{sys}\sc.exe'), 'stop NekoDropService');
    Quiet(ExpandConstant('{sys}\sc.exe'), 'config NekoDropService start= demand');
    Quiet(ExpandConstant('{sys}\sc.exe'), 'sdset NekoDropService D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWRPWPLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)');
  finally
    WizardForm.ProgressGauge.Style := npbstNormal;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('airdrop') and not Had then
    SetUpAirDrop;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Ours: Cardinal;
  Remove: String;
begin
  if CurUninstallStep <> usUninstall then Exit;
  if RegQueryDWordValue(HKLM64, 'SOFTWARE\rustyfiles', 'AirDropSetUp', Ours) and (Ours = 1) then
  begin
    // Gives the Wi-Fi card back to its own driver, then removes driver, certificate, firewall rules and service.
    if RegQueryStringValue(HKLM64, '{#NekoKey}', 'UninstallString', Remove) then
      Quiet(RemoveQuotes(Remove), '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART');
    RegDeleteValue(HKLM64, 'SOFTWARE\rustyfiles', 'AirDropSetUp');
    RegDeleteKeyIfEmpty(HKLM64, 'SOFTWARE\rustyfiles');
  end;
end;
