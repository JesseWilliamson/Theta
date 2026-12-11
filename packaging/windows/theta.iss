; ISCC.exe /DVersion=0.1.0-alpha.11 /DStageDir=C:\absolute\stage /DOutputDir=C:\absolute\dist theta.iss
[Setup]
AppId={{21B936DF-F5D5-47A5-A2D7-C24439BA3822}
AppName=Theta
AppVersion={#Version}
AppPublisher=Jesse Williamson
AppPublisherURL=https://github.com/JesseWilliamson/Theta
AppUpdatesURL=https://github.com/JesseWilliamson/Theta/releases
DefaultDirName={localappdata}\Programs\Theta
DefaultGroupName=Theta
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=theta-{#Version}-windows-x86_64-setup
SetupIconFile=theta.ico
UninstallDisplayIcon={app}\theta.exe
CloseApplications=yes
RestartApplications=no
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
#ifdef Signing
SignTool=theta
SignedUninstaller=yes
#endif

[Files]
Source: "{#StageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Theta"; Filename: "{app}\theta.exe"; WorkingDir: "{app}"

[Run]
Filename: "{app}\theta.exe"; Description: "Launch Theta"; Flags: nowait postinstall skipifsilent unchecked
