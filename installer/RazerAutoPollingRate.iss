#ifndef DisplayVersion
  #define DisplayVersion "1.3.6"
#endif
#ifndef InternalVersion
  #define InternalVersion "1.3.6.0"
#endif

[Setup]
AppId={{B48C7E20-5F9D-4A31-9B18-2D4C6E8F1A01}}
AppName=Razer Auto Polling Rate
AppVersion={#DisplayVersion}
AppVerName=Razer Auto Polling Rate {#DisplayVersion}
VersionInfoVersion={#InternalVersion}
AppPublisher=marcmy
AppPublisherURL=https://github.com/marcmy/RazerAutoPollingRate
AppSupportURL=https://github.com/marcmy/RazerAutoPollingRate/issues
AppUpdatesURL=https://github.com/marcmy/RazerAutoPollingRate/releases
PrivilegesRequired=lowest
DefaultDirName={autopf}\RazerAutoPollingRate
DefaultGroupName=Razer Auto Polling Rate
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
AppMutex=Local\RazerAutoPollingRate_SingleInstance_Mutex
CloseApplications=force
RestartApplications=no
SetupIconFile=..\src\assets\app.ico
UninstallDisplayIcon={app}\razerautopollingrate.exe
UninstallDisplayName=Razer Auto Polling Rate
OutputDir=..\out\make
OutputBaseFilename=RazerAutoPollingRate-{#DisplayVersion}.Setup
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
Source: "..\target\release\razerautopollingrate.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\out\staging\version.json"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Razer Auto Polling Rate"; Filename: "{app}\razerautopollingrate.exe"

[Run]
Filename: "{app}\razerautopollingrate.exe"; Description: "Launch Razer Auto Polling Rate"; Flags: nowait postinstall skipifsilent
