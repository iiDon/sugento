; The Windows installer. Installs for the current user only, so it needs no
; administrator rights and the app can update itself in place.
#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{B6E0B7C4-5A0D-4E55-9A7B-5C1E6A0D7F21}
AppName=Sugento
AppVersion={#AppVersion}
AppPublisher=Sugento
AppPublisherURL=https://sugento.dev
AppSupportURL=https://github.com/iiDon/sugento/issues
DefaultDirName={localappdata}\Programs\Sugento
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputBaseFilename=Sugento-Setup-x64
SetupIconFile=..\..\assets\logo\sugento.ico
UninstallDisplayIcon={app}\sugento.exe
UninstallDisplayName=Sugento
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=yes

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "..\..\target\release\sugento.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Sugento"; Filename: "{app}\sugento.exe"
Name: "{autodesktop}\Sugento"; Filename: "{app}\sugento.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\sugento.exe"; Description: "{cm:LaunchProgram,Sugento}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\sugento.old"
