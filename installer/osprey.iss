; Osprey for Windows: a per-user setup wizard around the one release exe.
;
; Build on the PC with Inno Setup 6 (installed per user, no administrator rights):
;   ISCC.exe /DExePath=<path to m2w-windows.exe> installer\osprey.iss
; The exe comes from scripts/package-windows.sh on the Mac. Output: installer\out\.
;
; Rules this script keeps:
; - No administrator rights, and it installs to %LOCALAPPDATA%\Programs\Osprey with no folder page,
;   so nobody puts the exe in Downloads, where received files land (see README).
; - No shortcuts of its own: the app makes its Start menu and Send To entries on its first start,
;   and the Start menu one carries the toast AppUserModelID. A second one would show twice.
; - The exe keeps the name m2w-windows.exe, which the firewall rule and Open at login point to.
; - AppId never changes, so a later version upgrades in place.
; - The uninstaller removes what the app made for this user (both shortcuts, the Run value) and
;   asks before it deletes the data folder, which holds the device identity and the pairings.
;   The firewall rule needs an administrator, so it stays; README says how to remove it.

#define AppVersion "1.0.0"
#ifndef ExePath
  #define ExePath "build\m2w-windows.exe"
#endif

[Setup]
AppId={{167C4419-F874-4727-879B-C1BE0FEC4D0D}
AppName=Osprey
AppVersion={#AppVersion}
AppVerName=Osprey {#AppVersion}
AppPublisher=Osprey
AppPublisherURL=https://github.com/eldrova/osprey
AppSupportURL=https://github.com/eldrova/osprey/issues
AppUpdatesURL=https://github.com/eldrova/osprey/releases
VersionInfoVersion={#AppVersion}
VersionInfoProductName=Osprey
VersionInfoDescription=Osprey Setup
VersionInfoCompany=Osprey
VersionInfoCopyright=Osprey
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Osprey
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=no
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.22000
AppMutex=Local\Mac2Windows.Instance
CloseApplications=yes
RestartApplications=no
SetupIconFile=..\apps\windows\assets\osprey.ico
UninstallDisplayIcon={app}\m2w-windows.exe
UninstallDisplayName=Osprey
WizardStyle=modern
WizardSmallImageFile=wizard-small.bmp
Compression=lzma2/max
SolidCompression=yes
OutputDir=out
OutputBaseFilename=Osprey-{#AppVersion}-Setup

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "tr"; MessagesFile: "compiler:Languages\Turkish.isl"

[CustomMessages]
en.LaunchOsprey=Open Osprey
tr.LaunchOsprey=Osprey'i aç
en.RemoveData=Also delete Osprey's data on this PC: its device identity, paired devices and settings?%n%nChoose No to keep them for a later install.
tr.RemoveData=Osprey'in bu bilgisayardaki verileri de silinsin mi: cihaz kimliği, eşleşmiş cihazlar ve ayarlar?%n%nDaha sonraki bir kurulum için saklamak istiyorsanız Hayır'ı seçin.

[Files]
Source: "{#ExePath}"; DestDir: "{app}"; DestName: "m2w-windows.exe"; Flags: ignoreversion

[Run]
Filename: "{app}\m2w-windows.exe"; Description: "{cm:LaunchOsprey}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{userprograms}\Osprey.lnk"
Type: files; Name: "{usersendto}\Osprey.lnk"

[Code]
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Mac2Windows');
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run', 'Mac2Windows');
    // The app makes the Send To entry only while this marker is missing, so one a person
    // deleted stays deleted. The uninstaller deletes the entry, so a later install must
    // make it again even when the data folder is kept.
    DeleteFile(ExpandConstant('{localappdata}\Mac2Windows\send-to-made'));
  end;
  if CurUninstallStep = usPostUninstall then
  begin
    if (not UninstallSilent) and
       (MsgBox(CustomMessage('RemoveData'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES) then
      DelTree(ExpandConstant('{localappdata}\Mac2Windows'), True, True, True);
  end;
end;
