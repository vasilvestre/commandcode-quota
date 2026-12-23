; Inno Setup script for the per-user Windows installer.
; CI passes the package version: ISCC.exe /DAppVersion=0.1.0 installer\commandcode-quota.iss
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
AppId={{C4E1A7D2-9F3B-4C6A-B8E2-5D7A1C9E3F20}
AppName=Command Code Quota
AppVersion={#AppVersion}
AppPublisher=vasilvestre
DefaultDirName={localappdata}\Programs\CommandCodeQuota
DefaultGroupName=Command Code Quota
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=commandcode-quota-setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayName=Command Code Quota
VersionInfoVersion={#AppVersion}
VersionInfoProductName=Command Code Quota
VersionInfoDescription=Command Code Quota installer

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"

[Files]
Source: "..\target\release\commandcode-quota.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Command Code Quota"; Filename: "{app}\commandcode-quota.exe"

[Run]
Filename: "{app}\commandcode-quota.exe"; Description: "{cm:LaunchProgram,Command Code Quota}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\commandcode-quota.exe"; Parameters: "--set-login off"; Flags: runhidden; RunOnceId: "RemoveStartup"
