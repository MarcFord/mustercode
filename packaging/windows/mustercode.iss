; The Windows installer. For one user, so it needs no administrator.
; iscc /DVersion=0.1.0 /DStage=<folder with the programs> mustercode.iss

[Setup]
AppId={{6B0E4C5C-52C1-4E0E-9C39-0B6E2C1B7A5D}
AppName=Mustercode
AppVersion={#Version}
AppPublisher=The Mustercode authors
AppPublisherURL=https://github.com/MarcFord/mustercode
DefaultDirName={localappdata}\Programs\Mustercode
DefaultGroupName=Mustercode
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Older versions cannot open the daemon's socket or a terminal.
MinVersion=10.0.17763
ChangesEnvironment=yes
LicenseFile={#Stage}\LICENSE
SetupIconFile=mustercode.ico
UninstallDisplayIcon={app}\mustercode-window.exe
OutputBaseFilename=mustercode-{#Version}-windows-x86_64-setup
SolidCompression=yes
WizardStyle=modern

[Files]
Source: "{#Stage}\*"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Mustercode"; Filename: "{app}\mustercode-window.exe"

[Tasks]
Name: path; Description: "Add the mustercode command to PATH"

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: path; Check: NotInPath

[Run]
Filename: "{app}\mustercode-window.exe"; Description: "Open Mustercode"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\mustercode.exe"; Parameters: "daemon stop"; Flags: runhidden; RunOnceId: "StopDaemon"

[Code]
function UserPath: String;
begin
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', Result) then Result := '';
end;

function NotInPath: Boolean;
begin
  Result := Pos(';' + Uppercase(ExpandConstant('{app}')) + ';', ';' + Uppercase(UserPath) + ';') = 0;
end;

{ A program that runs cannot be opened for writing. }
function IsFree(Tool: String): Boolean;
var
  Stream: TFileStream;
begin
  Result := False;
  try
    Stream := TFileStream.Create(Tool, fmOpenReadWrite);
    Stream.Free;
    Result := True;
  except
  end;
end;

{ Windows cannot replace a program that runs. Agents that can continue their
  conversation do so when Mustercode opens again. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Tool: String;
  Code, Tries: Integer;
begin
  Result := '';
  Tool := ExpandConstant('{app}\mustercode.exe');
  if not FileExists(Tool) then exit;
  if not WizardSilent then
    if MsgBox('Agents and terminals in Mustercode end during the update. Go on?', mbConfirmation, MB_YESNO) = IDNO then
    begin
      Result := 'Nothing was changed.';
      exit;
    end;
  Exec(Tool, 'daemon stop', '', SW_HIDE, ewWaitUntilTerminated, Code);
  for Tries := 1 to 50 do
  begin
    if IsFree(Tool) then exit;
    Sleep(100);
  end;
  Result := 'Mustercode is still running. Close its windows and any terminal that uses it, and try again.';
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Path: String;
  Place: Integer;
begin
  if Step <> usPostUninstall then exit;
  Path := ';' + UserPath + ';';
  Place := Pos(';' + Uppercase(ExpandConstant('{app}')) + ';', Uppercase(Path));
  if Place = 0 then exit;
  Delete(Path, Place, Length(ExpandConstant('{app}')) + 1);
  RegWriteExpandStringValue(HKCU, 'Environment', 'Path', Copy(Path, 2, Length(Path) - 2));
end;
