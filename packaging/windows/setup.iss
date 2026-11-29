#ifndef Stage
  #error Stage must identify the prepared Windows application directory
#endif
#ifndef Output
  #error Output must identify the output directory
#endif

[Setup]
AppId={{4ED87B53-2A46-4FF8-83F7-8439D3A47787}
AppName=PDF Translator
AppVersion=2.10.2.29
AppVerName=PDF Translator 2.10.2 (Windows Preview)
AppPublisher=PDF Translator
AppPublisherURL=https://github.com/FlaxXTT/PDF-Translator-macOS
DefaultDirName={localappdata}\Programs\PDF Translator
DisableDirPage=yes
UsePreviousAppDir=no
DefaultGroupName=PDF Translator
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\PDF Translator.exe
SetupIconFile=AppIcon.ico
PrivilegesRequired=lowest
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0.22000
CloseApplications=yes
RestartApplications=no
OutputDir={#Output}
OutputBaseFilename=PDF-Translator-2.10.2-build29-windows-x64-setup
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern

[Files]
Source: "{#Stage}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs; Excludes: "MicrosoftEdgeWebview2Setup.exe"
Source: "{#Stage}\MicrosoftEdgeWebview2Setup.exe"; Flags: dontcopy noencryption

[Icons]
Name: "{autoprograms}\PDF Translator"; Filename: "{app}\PDF Translator.exe"

[Run]
Filename: "{app}\PDF Translator.exe"; Description: "Open PDF Translator"; Flags: nowait postinstall skipifsilent runasoriginaluser

[Code]
function HasWebView2: Boolean;
var
  Version: String;
  Key, UserKey: String;
begin
  Key := 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  UserKey := 'Software\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  Result := (RegQueryStringValue(HKCU, Key, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0'))
    or (RegQueryStringValue(HKLM32, Key, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0'))
    or (RegQueryStringValue(HKCU64, UserKey, 'pv', Version) and (Version <> '') and (Version <> '0.0.0.0'));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ExitCode: Integer;
begin
  Result := '';
  if HasWebView2 then exit;
  ExtractTemporaryFile('MicrosoftEdgeWebview2Setup.exe');
  if Exec(ExpandConstant('{tmp}\MicrosoftEdgeWebview2Setup.exe'), '/silent /install', '',
      SW_HIDE, ewWaitUntilTerminated, ExitCode) and HasWebView2 then exit;
  Result := 'Microsoft Edge WebView2 Runtime is required. Connect to the internet and retry setup.';
end;
