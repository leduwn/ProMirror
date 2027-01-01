; Inno Setup script for ProMirror Rust
; Standalone offline installer (Direct3D11 + Dedicated Output Window + iOS AirPlay & USB + 4 Native-Aspect Virtual Cameras)

#define MyAppName "ProMirror"
#define MyAppVersion "2.5.12"
#ifndef MyStageDir
  #define MyStageDir "..\dist\ProMirror-Rust-" + MyAppVersion
#endif
#define MyAppPublisher "ProMirror"
#define MyAppExeName "ProMirror.exe"

[Setup]
AppId={{C68C1C88-F843-4C3D-8A7F-E22A71158CD7}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductVersion={#MyAppVersion}.0
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
OutputDir=output
OutputBaseFilename=ProMirror_Setup_v{#MyAppVersion}
SetupIconFile=app.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=admin
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
; Pure Rust 64-bit ProMirror.exe + 32-bit protocol bridge + ProMirror-Driver.exe + PreDriver + native DLLs
Source: "{#MyStageDir}\*"; DestDir: "{app}"; Flags: recursesubdirs createallsubdirs ignoreversion; Excludes: "*.pdb"

; Offline dependencies (installed silently only if missing)
Source: "dependencies\Bonjour64.msi"; DestDir: "{tmp}"; Flags: deleteafterinstall
Source: "dependencies\vc_redist.x86.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall; Check: NeedsVisualCpp

[Icons]
Name: "{autoprograms}\{#MyAppName}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autoprograms}\{#MyAppName}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{tmp}\vc_redist.x86.exe"; Parameters: "/install /quiet /norestart"; StatusMsg: "Configuring Microsoft Visual C++ Runtime..."; Flags: runhidden; Check: NeedsVisualCpp
Filename: "msiexec.exe"; Parameters: "/i ""{tmp}\Bonjour64.msi"" /qn"; StatusMsg: "Configuring Apple Bonjour Service..."; Flags: runhidden; Check: NeedsBonjour

; Restart Windows FrameServer cleanly so it loads the latest promirror_vcam.dll immediately without reboot
Filename: "{sys}\net.exe"; Parameters: "stop FrameServer /y"; StatusMsg: "Updating ProMirror Video Virtual Camera..."; Flags: runhidden
Filename: "{sys}\regsvr32.exe"; Parameters: "/s ""{app}\promirror_vcam.dll"""; StatusMsg: "Registering ProMirror Video Virtual Camera (4 Slots)..."; Flags: runhidden

; Windows Firewall Inbound Rules
Filename: "netsh.exe"; Parameters: "advfirewall firewall add rule name=""ProMirror App"" dir=in action=allow program=""{app}\{#MyAppExeName}"" enable=yes profile=any"; StatusMsg: "Configuring Firewall Rules..."; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall add rule name=""ProMirror Protocol Bridge"" dir=in action=allow program=""{app}\promirror-bridge-x86.exe"" enable=yes profile=any"; StatusMsg: "Configuring Firewall Rules..."; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall add rule name=""ProMirror AirPlay Control (TCP 46666)"" dir=in action=allow protocol=TCP localport=46666 profile=any"; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall add rule name=""ProMirror AirPlay Stream (TCP 36000-36001)"" dir=in action=allow protocol=TCP localport=36000,36001 profile=any"; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall add rule name=""ProMirror AirPlay Stream (UDP 36000-36001)"" dir=in action=allow protocol=UDP localport=36000,36001 profile=any"; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall add rule name=""ProMirror AirPlay Mirror (TCP 7000,7100)"" dir=in action=allow protocol=TCP localport=7000,7100 profile=any"; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall add rule name=""ProMirror AirPlay Mirror (UDP 7000,7100)"" dir=in action=allow protocol=UDP localport=7000,7100 profile=any"; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall add rule name=""ProMirror Bonjour mDNS (UDP 5353)"" dir=in action=allow protocol=UDP localport=5353 profile=any"; Flags: runhidden

; Ensure Bonjour Service is set to Automatic (in case it was previously Disabled) and started
Filename: "sc.exe"; Parameters: "config ""Bonjour Service"" start= auto"; StatusMsg: "Enabling Apple Bonjour Service..."; Flags: runhidden
Filename: "net.exe"; Parameters: "start ""Bonjour Service"""; Flags: runhidden

; Launch after setup
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{sys}\regsvr32.exe"; Parameters: "/s /u ""{app}\promirror_vcam.dll"""; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall delete rule name=""ProMirror App"""; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall delete rule name=""ProMirror Protocol Bridge"""; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall delete rule name=""ProMirror AirPlay Control (TCP 46666)"""; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall delete rule name=""ProMirror AirPlay Stream (TCP 36000-36001)"""; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall delete rule name=""ProMirror AirPlay Stream (UDP 36000-36001)"""; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall delete rule name=""ProMirror AirPlay Mirror (TCP 7000,7100)"""; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall delete rule name=""ProMirror AirPlay Mirror (UDP 7000,7100)"""; Flags: runhidden
Filename: "netsh.exe"; Parameters: "advfirewall firewall delete rule name=""ProMirror Bonjour mDNS (UDP 5353)"""; Flags: runhidden

[Code]
function NeedsVisualCpp(): Boolean;
var
  Installed: Cardinal;
begin
  Result := not RegQueryDWordValue(HKLM32, 'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x86', 'Installed', Installed);
  if not Result then
    Result := Installed <> 1;
end;

function NeedsBonjour(): Boolean;
begin
  Result := not RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\Bonjour Service');
end;
