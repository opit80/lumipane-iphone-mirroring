; Inno Setup script for Lumipane. Built by packaging/build-release.ps1:
;   ISCC /DAppVersion=0.1.0 /DStageDir=<staged files> packaging\Lumipane.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef StageDir
  #define StageDir "..\dist\stage"
#endif

[Setup]
AppId={{8C8A6AFF-A122-4273-831E-369202308742}
AppName=Lumipane
AppVersion={#AppVersion}
AppVerName=Lumipane {#AppVersion}
AppPublisher=opit80
AppPublisherURL=https://github.com/opit80/lumipane-iphone-mirroring
AppSupportURL=https://github.com/opit80/lumipane-iphone-mirroring/issues
AppUpdatesURL=https://github.com/opit80/lumipane-iphone-mirroring/releases
; Per-user install: no administrator prompt.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
DefaultDirName={autopf}\Lumipane
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 1809+ (flip-model tearing, Windows 11 recommended).
MinVersion=10.0.17763
LicenseFile=..\LICENSE
SetupIconFile=lumipane.ico
; From make-icons.mjs (100 % and 200 % scale).
WizardImageFile=wizard.bmp,wizard@2x.bmp
WizardSmallImageFile=wizard-small.bmp,wizard-small@2x.bmp
UninstallDisplayIcon={app}\Lumipane.exe
OutputDir=..\dist
OutputBaseFilename=Lumipane-Setup-{#AppVersion}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Messages]
WelcomeLabel2=This will install [name/ver] on your computer.%n%nLumipane shows your iPhone's or iPad's screen on this PC and lets you control it with your mouse and keyboard, over USB or Wi-Fi.
FinishedLabel=Lumipane is installed.%n%nTo connect your iPhone or iPad (iOS / iPadOS 27 or later):%n%n1.  Install Apple Devices from the Microsoft Store (free).%n2.  Plug it in, unlock it and tap Trust.%n3.  Turn on Developer Mode: Settings > Privacy & Security > Developer Mode.%n%nLumipane shows these steps too, and ticks them off as you go.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#StageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{autoprograms}\Lumipane"; Filename: "{app}\Lumipane.exe"
Name: "{autodesktop}\Lumipane"; Filename: "{app}\Lumipane.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\Lumipane.exe"; Description: "{cm:LaunchProgram,Lumipane}"; Flags: nowait postinstall skipifsilent

[Code]
const
  AppleService = 'SYSTEM\CurrentControlSet\Services\Apple Mobile Device Service';
  AppleDevicesStore = 'ms-windows-store://pdp/?productid=9NP83LWLPZ9K';

// Lumipane talks to the iPhone through Apple's USB driver service, which
// comes with the free Apple Devices app (or iTunes).
procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
begin
  if (CurStep = ssPostInstall) and not WizardSilent and not RegKeyExists(HKLM, AppleService) then
  begin
    if MsgBox('Lumipane needs Apple Devices (free, from the Microsoft Store). ' +
              'It provides the driver Windows uses to talk to an iPhone.' + #13#10#13#10 +
              'Open the Microsoft Store page now?', mbConfirmation, MB_YESNO) = IDYES then
      ShellExec('open', AppleDevicesStore, '', '', SW_SHOWNORMAL, ewNoWait, Code);
  end;
end;
