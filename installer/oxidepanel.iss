; OxidePanel setup script for Inno Setup.
;
; Status: compiled with Inno Setup 7.1.1, then installed, updated and
; uninstalled on one Windows 11 PC (2026-12-22). Not run yet: the refusal
; of another folder given with /DIR=, and of a journal folder whose
; permissions were loosened. See docs\INSTALLER.md.
;
; Needs Inno Setup 6.3 or later (x64compatible). Every pointer and handle
; in [Code] is UINT_PTR or INT_PTR, which Inno Setup 6 already has and
; which should be pointer-sized in Inno Setup 7's 64-bit edition
; (NativeUInt is newer: Inno Setup 7 only). Neither that nor the oldest
; version that compiles this script is verified.
;
; Build it with tools\package.ps1, which reads the version from the
; workspace Cargo.toml and passes it in:
;   ISCC.exe /DAppVersion=0.1.0 installer\oxidepanel.iss
;
; What it does (docs\INSTALLER.md, and docs\design\elevated-helper.md 6.2
; and 7.1):
;   - per machine into {autopf}\OxidePanel (Program Files), one UAC prompt
;     from Setup itself;
;   - creates %ProgramData%\OxidePanel\journal and journal\payload with
;     protected DACLs (see [Code], "Journal folders");
;   - writes no registry value of its own except its uninstall entry and one
;     marker (HKLM\SOFTWARE\OxidePanel\Setup), neither redirect switch, no
;     autostart, no file association, no environment change;
;   - uninstall: removes only redirect values that are OxidePanel's own,
;     then the files; keeps the journal unless the user says otherwise.
;
; Keep this file plain ASCII.

#ifndef AppVersion
  #error AppVersion is not defined. Build with tools\package.ps1, or pass /DAppVersion=x.y.z (the version in the workspace Cargo.toml).
#endif

; Where the three release programs are. tools\package.ps1 passes the
; absolute path of this working copy's target\release.
#ifndef SourceDir
  #define SourceDir "..\target\release"
#endif

#define AppName "OxidePanel"
#define UiExe "oxidepanel.exe"
#define HelperExe "oxidepanel-helper.exe"
#define StubExe "oxide-redirect.exe"

[Setup]
; Never change AppId: upgrades and the uninstall entry are found by it.
AppId={{76B2334F-D967-49DD-86D4-0D7B2951011A}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=OxidePanel contributors
VersionInfoVersion={#AppVersion}
VersionInfoProductName={#AppName}
VersionInfoDescription={#AppName} Setup

; Per machine, Program Files, always the same folder. The helper refuses to
; start from a folder that users can change (6.2), so the folder is not a
; choice: a custom folder could silently give an install without
; administrator changes.
PrivilegesRequired=admin
; PrivilegesRequiredOverridesAllowed is left empty: no per-user install.
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DefaultDirName={autopf}\{#AppName}
DisableDirPage=yes
UsePreviousAppDir=no
DisableProgramGroupPage=yes
DefaultGroupName={#AppName}
MinVersion=10.0.22000

LicenseFile=..\LICENSE
WizardStyle=modern
OutputDir=..\dist
OutputBaseFilename=OxidePanel-{#AppVersion}-setup
Compression=lzma2/max
SolidCompression=yes
SetupLogging=yes

UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#UiExe}

; Running copies are found by [Code] (PrepareToInstall and
; InitializeUninstall) and the user closes them. The Restart Manager is
; not used: it could end the helper in the middle of a journal write.
CloseApplications=no
RestartApplications=no
ChangesAssociations=no
ChangesEnvironment=no

#ifdef SetupIconPath
SetupIconFile={#SetupIconPath}
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Dirs]
; PrepareToInstall makes this folder before the install starts, so Setup
; would take it for one that was there before and leave it at uninstall.
; The flag has the uninstaller remove it if it is empty.
Name: "{app}"; Flags: uninsalwaysuninstall

[Files]
; The three programs, side by side: the UI finds the stub, the helper finds
; the UI, and the stub finds the UI, each beside itself. No DLLs.
Source: "{#SourceDir}\{#UiExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\{#HelperExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\{#StubExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
; Written by tools\package.ps1 beside the programs (tools\third-party-notices.py).
Source: "{#SourceDir}\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#UiExe}"; WorkingDir: "{app}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#UiExe}"; WorkingDir: "{app}"; Tasks: desktopicon

; No [Run] entry. A "Launch OxidePanel" box would start the app elevated
; when Setup itself was started with "Run as administrator" (the
; runasoriginaluser flag has no effect then), and the UI never runs
; elevated. The Start menu entry starts it normally.

; No [Registry] entries: Setup writes neither redirect switch. Everything
; the uninstaller removes from the registry is checked first in [Code].

[Code]
const
  OWNER_SECURITY_INFORMATION = $00000001;
  DACL_SECURITY_INFORMATION = $00000004;
  SDDL_REVISION_1 = 1;
  SE_FILE_OBJECT = 1;
  SE_DACL_PROTECTED = $1000;
  ACL_SIZE_INFORMATION_CLASS = 2;     { AclSizeInformation }
  ACL_HEADER_SIZE = 8;
  WIN_LOCAL_SYSTEM_SID = 22;          { WELL_KNOWN_SID_TYPE WinLocalSystemSid }
  WIN_BUILTIN_ADMINISTRATORS_SID = 26; { WinBuiltinAdministratorsSid }
  TRUSTED_INSTALLER_SID = 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464';

  ATTR_DIRECTORY = $00000010;
  ATTR_REPARSE_POINT = $00000400;
  ERROR_FILE_NOT_FOUND = 2;
  ERROR_PATH_NOT_FOUND = 3;
  ERROR_NOT_SAME_DEVICE = 17;
  ERROR_SHARING_VIOLATION = 32;

  GENERIC_WRITE = $40000000;
  READ_CONTROL = $00020000;
  FILE_READ_ATTRIBUTES = $00000080;
  FILE_SHARE_ALL = $00000007;         { read, write and delete sharing }
  OPEN_EXISTING = 3;
  FILE_FLAG_BACKUP_SEMANTICS = $02000000;   { needed to open a folder }
  FILE_FLAG_OPEN_REPARSE_POINT = $00200000; { open a link itself, never its target }

  { Design 7.1, with the owner set to Administrators and the DACL protected
    from inheritance ("P"). %ProgramData%\OxidePanel and journal: SYSTEM and
    Administrators full control, Users read (the UI reads machine.log
    unelevated). payload: SYSTEM and Administrators only. }
  SDDL_SHARED = 'O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;BU)';
  SDDL_PAYLOAD = 'O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)';

  { Written when this Setup creates the journal folders; removed only when
    the uninstaller deletes them. An existing %ProgramData%\OxidePanel is
    taken over only with this marker present (see KeepExistingJournal). }
  MARKER_KEY = 'SOFTWARE\OxidePanel\Setup';
  MARKER_VALUE = 'JournalFolderCreated';

  { Switch B: control.exe's IFEO key (both registry views). }
  IFEO_KEY = 'SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\control.exe';
  { Switch A: the account's .cpl verb, and its arguments after the stub. }
  CPLFILE_KEY = 'Software\Classes\cplfile';
  VERB_ARGS = ' --cpl "%1",%*';

  RECOVERY_LINE = 'reg delete "HKCU\Software\Classes\cplfile\shell\cplopen" /f';

type
  { BY_HANDLE_FILE_INFORMATION: 13 DWORDs, so packing cannot shift it. }
  TByHandleFileInformation = record
    FileAttributes: Cardinal;
    CreationTimeLow, CreationTimeHigh: Cardinal;
    LastAccessTimeLow, LastAccessTimeHigh: Cardinal;
    LastWriteTimeLow, LastWriteTimeHigh: Cardinal;
    VolumeSerialNumber: Cardinal;
    FileSizeHigh, FileSizeLow: Cardinal;
    NumberOfLinks: Cardinal;
    FileIndexHigh, FileIndexLow: Cardinal;
  end;
  { ACL_SIZE_INFORMATION: 3 DWORDs. }
  TAclSizeInformation = record
    AceCount, AclBytesInUse, AclBytesFree: Cardinal;
  end;

{ ---------------------------------------------------------------------- }
{ Windows API. Strings go as PWideChar (Unicode Inno Setup); pointers and
  handles are UINT_PTR/INT_PTR (pointer-sized in the 32-bit and the 64-bit
  Setup). BOOL results are read as Integer (non-zero = TRUE).
  GetFileAttributesW's result is read as Integer, so INVALID_FILE_ATTRIBUTES
  is -1 and no unsigned literal is compared.
  Pascal Script may evaluate both sides of "and"/"or", so no call below
  relies on short-circuit evaluation to skip a NULL pointer. }

function ConvertStringSecurityDescriptorToSecurityDescriptor(
  StringSecurityDescriptor: String; StringSDRevision: Cardinal;
  var SecurityDescriptor: UINT_PTR; SecurityDescriptorSize: UINT_PTR): Integer;
  external 'ConvertStringSecurityDescriptorToSecurityDescriptorW@advapi32.dll stdcall';

function SetFileSecurity(FileName: String; SecurityInformation: Cardinal;
  SecurityDescriptor: UINT_PTR): Integer;
  external 'SetFileSecurityW@advapi32.dll stdcall';

function GetSecurityInfo(Handle: INT_PTR; ObjectType: Integer;
  SecurityInfo: Cardinal; var Owner: UINT_PTR; Group: UINT_PTR;
  var Dacl: UINT_PTR; Sacl: UINT_PTR; var SecurityDescriptor: UINT_PTR): Cardinal;
  external 'GetSecurityInfo@advapi32.dll stdcall';

function GetSecurityDescriptorControl(SecurityDescriptor: UINT_PTR;
  var Control: Word; var Revision: Cardinal): Integer;
  external 'GetSecurityDescriptorControl@advapi32.dll stdcall';

function GetSecurityDescriptorDacl(SecurityDescriptor: UINT_PTR;
  var DaclPresent: Integer; var Dacl: UINT_PTR; var DaclDefaulted: Integer): Integer;
  external 'GetSecurityDescriptorDacl@advapi32.dll stdcall';

function GetAclInformation(Acl: UINT_PTR; var Info: TAclSizeInformation;
  InfoLength: Cardinal; InfoClass: Integer): Integer;
  external 'GetAclInformation@advapi32.dll stdcall';

function IsWellKnownSid(Sid: UINT_PTR; WellKnownSidType: Integer): Integer;
  external 'IsWellKnownSid@advapi32.dll stdcall';

function ConvertStringSidToSid(StringSid: String; var Sid: UINT_PTR): Integer;
  external 'ConvertStringSidToSidW@advapi32.dll stdcall';

function EqualSid(Sid1, Sid2: UINT_PTR): Integer;
  external 'EqualSid@advapi32.dll stdcall';

function RtlCompareMemory(Source1, Source2: UINT_PTR; ByteCount: UINT_PTR): UINT_PTR;
  external 'RtlCompareMemory@ntdll.dll stdcall';

function LocalFree(Mem: UINT_PTR): UINT_PTR;
  external 'LocalFree@kernel32.dll stdcall';

function GetFileAttributes(FileName: String): Integer;
  external 'GetFileAttributesW@kernel32.dll stdcall';

function GetFileInformationByHandle(FileHandle: INT_PTR;
  var Info: TByHandleFileInformation): Integer;
  external 'GetFileInformationByHandle@kernel32.dll stdcall';

function MoveFileEx(ExistingFileName, NewFileName: String; Flags: Cardinal): Integer;
  external 'MoveFileExW@kernel32.dll stdcall';

function CreateFile(FileName: String; DesiredAccess, ShareMode: Cardinal;
  SecurityAttributes: UINT_PTR; CreationDisposition, FlagsAndAttributes: Cardinal;
  TemplateFile: UINT_PTR): INT_PTR;
  external 'CreateFileW@kernel32.dll stdcall';

function CloseHandle(Handle: INT_PTR): Integer;
  external 'CloseHandle@kernel32.dll stdcall';

{ ---------------------------------------------------------------------- }
{ Paths }

function JournalRoot(): String;
begin
  Result := ExpandConstant('{commonappdata}\OxidePanel');
end;

function StubPath(): String;
begin
  Result := ExpandConstant('{app}\{#StubExe}');
end;

{ What is at Path: 0 = nothing, 1 = a plain directory, 2 = anything else
  (a file, a reparse point such as a junction or link, or a path that
  cannot be read). GetFileAttributesW reports a reparse point itself; it
  never follows it. }
function PathKind(Path: String): Integer;
var
  Attr, Err: Integer;
begin
  Attr := GetFileAttributes(Path);
  if Attr = -1 then begin
    Err := DLLGetLastError();
    if (Err = ERROR_FILE_NOT_FOUND) or (Err = ERROR_PATH_NOT_FOUND) then
      Result := 0
    else
      Result := 2;
  end else if (Attr and ATTR_REPARSE_POINT) <> 0 then
    Result := 2
  else if (Attr and ATTR_DIRECTORY) = 0 then
    Result := 2
  else
    Result := 1;
end;

{ ---------------------------------------------------------------------- }
{ Looking at a folder without following links

  InspectFolder opens Path itself (FILE_FLAG_OPEN_REPARSE_POINT: a junction
  or symbolic link is opened as the link, never as its target) and reads
  its attributes, owner and DACL through that one handle. It returns '' if
  the folder passes, else a sentence saying what it found.

  Exact = True: a plain folder, owned by Administrators, with a protected
  DACL whose entries are exactly those of Sddl (compared byte for byte
  with the DACL Windows builds from Sddl). This is what Setup writes.
  Exact = False: a plain folder owned by Administrators, SYSTEM or
  TrustedInstaller (Sddl is not used). }

function OwnerIsTrusted(Owner: UINT_PTR): Boolean;
var
  TiSid: UINT_PTR;
begin
  Result := (IsWellKnownSid(Owner, WIN_BUILTIN_ADMINISTRATORS_SID) <> 0) or
            (IsWellKnownSid(Owner, WIN_LOCAL_SYSTEM_SID) <> 0);
  if Result then Exit;
  TiSid := 0;
  if ConvertStringSidToSid(TRUSTED_INSTALLER_SID, TiSid) <> 0 then begin
    if TiSid <> 0 then begin
      Result := EqualSid(Owner, TiSid) <> 0;
      LocalFree(TiSid);
    end;
  end;
end;

{ '' if the DACL at Dacl has exactly the entries of Sddl's DACL. }
function CompareDacl(Path: String; Dacl: UINT_PTR; Sddl: String): String;
var
  Want, WantDacl, Len: UINT_PTR;
  Present, Defaulted: Integer;
  Have, Expect: TAclSizeInformation;
begin
  Result := '';
  Want := 0;
  if ConvertStringSecurityDescriptorToSecurityDescriptor(Sddl, SDDL_REVISION_1, Want, 0) = 0 then begin
    Result := 'Setup could not build the permissions it expects (error ' +
      IntToStr(DLLGetLastError()) + ').';
    Exit;
  end;
  WantDacl := 0;
  Present := 0;
  Defaulted := 0;
  if GetSecurityDescriptorDacl(Want, Present, WantDacl, Defaulted) = 0 then
    Result := 'Setup could not read the permissions it expects.'
  else if WantDacl = 0 then
    Result := 'Setup could not read the permissions it expects.'
  else if GetAclInformation(Dacl, Have, 12, ACL_SIZE_INFORMATION_CLASS) = 0 then
    Result := Path + ': its permission list cannot be read.'
  else if GetAclInformation(WantDacl, Expect, 12, ACL_SIZE_INFORMATION_CLASS) = 0 then
    Result := 'Setup could not read the permissions it expects.'
  else if (Have.AceCount <> Expect.AceCount) or (Have.AclBytesInUse <> Expect.AclBytesInUse) then
    Result := Path + ' has permissions other than the ones Setup gives it.'
  else if Expect.AclBytesInUse > ACL_HEADER_SIZE then begin
    { The entries follow the 8-byte ACL header; the header's own size
      field may differ without the entries differing. }
    Len := Expect.AclBytesInUse - ACL_HEADER_SIZE;
    if RtlCompareMemory(Dacl + ACL_HEADER_SIZE, WantDacl + ACL_HEADER_SIZE, Len) <> Len then
      Result := Path + ' has permissions other than the ones Setup gives it.';
  end;
  LocalFree(Want);
end;

function InspectFolder(Path, Sddl: String; Exact: Boolean): String;
var
  H: INT_PTR;
  Info: TByHandleFileInformation;
  Owner, Dacl, SD: UINT_PTR;
  Rc, Revision: Cardinal;
  Control: Word;
begin
  Result := '';
  H := CreateFile(Path, READ_CONTROL or FILE_READ_ATTRIBUTES, FILE_SHARE_ALL, 0,
    OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS or FILE_FLAG_OPEN_REPARSE_POINT, 0);
  if H = -1 then begin
    Result := Path + ' cannot be opened to read its permissions (error ' +
      IntToStr(DLLGetLastError()) + ').';
    Exit;
  end;
  SD := 0;
  if GetFileInformationByHandle(H, Info) = 0 then
    Result := Path + ' cannot be read (error ' + IntToStr(DLLGetLastError()) + ').'
  else if (Info.FileAttributes and ATTR_REPARSE_POINT) <> 0 then
    Result := Path + ' is a link (a junction or symbolic link), not a plain folder.'
  else if (Info.FileAttributes and ATTR_DIRECTORY) = 0 then
    Result := Path + ' is a file, not a folder.'
  else begin
    Owner := 0;
    Dacl := 0;
    Rc := GetSecurityInfo(H, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION or
      DACL_SECURITY_INFORMATION, Owner, 0, Dacl, 0, SD);
    if Rc <> 0 then begin
      SD := 0;
      Result := Path + ': its permissions cannot be read (error ' + IntToStr(Rc) + ').';
    end else if not Exact then begin
      if not OwnerIsTrusted(Owner) then
        Result := Path + ' is not owned by Administrators, SYSTEM or TrustedInstaller.';
    end else if IsWellKnownSid(Owner, WIN_BUILTIN_ADMINISTRATORS_SID) = 0 then
      Result := Path + ' is not owned by Administrators.'
    else if GetSecurityDescriptorControl(SD, Control, Revision) = 0 then
      Result := Path + ': its permissions cannot be read.'
    else if (Control and SE_DACL_PROTECTED) = 0 then
      Result := Path + ' takes permissions from the folder above it (its permission list is not protected).'
    else if Dacl = 0 then
      Result := Path + ' has no permission list at all (everyone has full control).'
    else
      Result := CompareDacl(Path, Dacl, Sddl);
  end;
  if SD <> 0 then
    LocalFree(SD);
  CloseHandle(H);
end;

{ Replaces the owner and the whole DACL of Path with Sddl. The DACL is
  replaced, not merged. SetFileSecurityW follows links, so it is only ever
  called on a folder Setup created in this run inside a folder only
  administrators can change. }
function ApplySecurity(Path, Sddl: String): Boolean;
var
  SD: UINT_PTR;
begin
  Result := False;
  SD := 0;
  if ConvertStringSecurityDescriptorToSecurityDescriptor(Sddl, SDDL_REVISION_1, SD, 0) = 0 then begin
    Log(Format('Journal folders: cannot build the security descriptor (error %d).', [DLLGetLastError()]));
    Exit;
  end;
  Result := SetFileSecurity(Path, OWNER_SECURITY_INFORMATION or DACL_SECURITY_INFORMATION, SD) <> 0;
  if not Result then
    Log(Format('Journal folders: cannot set the permissions of %s (error %d).', [Path, DLLGetLastError()]));
  LocalFree(SD);
end;

{ ---------------------------------------------------------------------- }
{ The install folder

  DisableDirPage hides the folder page, but /DIR= and /LOADINF can still
  set the install folder. Setup works as administrator inside it (the
  staging folder below), so it refuses any folder but
  Program Files\OxidePanel, and an existing one that is not a plain folder
  owned by an administrator account. }

function CheckInstallFolder(): String;
var
  App, Want, Found: String;
begin
  Result := '';
  App := RemoveBackslashUnlessRoot(ExpandConstant('{app}'));
  Want := ExpandConstant('{commonpf64}\{#AppName}');
  if CompareText(App, Want) <> 0 then begin
    Result := 'OxidePanel installs only into ' + Want + ', not into ' + App + '. ' +
      'Run Setup without /DIR= and without a /LOADINF file that names a folder.';
    Exit;
  end;
  if PathKind(App) = 0 then Exit;
  Found := InspectFolder(App, '', False);
  if Found <> '' then
    Result := 'Setup stopped before installing anything. ' + Found + ' ' +
      'Look at that folder, remove it if it is not a normal OxidePanel install, and run Setup again.';
end;

{ ---------------------------------------------------------------------- }
{ Journal folders (design 7.1)

  The Dirs section cannot do this: its Permissions only adds entries to
  the inherited ones, cannot protect a DACL and cannot set an owner. So:

  - Fresh install: the three folders are made in <app>\journal-setup.tmp
    (inside Program Files, which only administrators can change), given
    their owner and protected DACLs there with SetFileSecurityW, and then
    moved to %ProgramData%\OxidePanel with MoveFileExW and no replace
    flag. A move on one volume keeps the security descriptor, so the
    folder never exists in %ProgramData% with inherited permissions, and
    if anything appeared under that name meanwhile, the move fails and
    Setup stops.
  - %ProgramData%\OxidePanel already exists: it is taken over only if this
    Setup's marker is in HKLM and the root, journal and payload (each that
    exists) pass InspectFolder exactly: plain folders, not links, owned by
    Administrators, with exactly Setup's protected DACL. Nothing is written
    to them then; a missing journal or payload is created inside the
    verified folder and given its DACL. Their contents, the change
    history, are kept. Anything else stops Setup and says what it found.
    Setup never sets an owner or a DACL on a folder it did not create in
    this run.

  The helper checks owner, DACL and reparse points of journal and payload
  at every start and refuses machine changes if they fail; it never repairs
  them. A read-only check to run by hand is in docs\INSTALLER.md. }

function FolderExistsText(Found: String): String;
begin
  Result := 'The folder ' + JournalRoot() + ' already exists, and Setup will not use it: ' +
    Found + #13#10#13#10 +
    'OxidePanel keeps its record of machine-wide changes there, so Setup uses only a ' +
    'folder it made itself, with its permissions unchanged. Look at it, move it away or ' +
    'delete it, and run Setup again (docs\INSTALLER.md, "A folder already exists").';
end;

function MakeFreshJournal(var Why: String): Boolean;
var
  Stage: String;
  Err: Integer;
begin
  Result := False;
  Stage := ExpandConstant('{app}\journal-setup.tmp');
  if not ForceDirectories(ExpandConstant('{app}')) then begin
    Why := 'Setup could not create ' + ExpandConstant('{app}') + '.';
    Exit;
  end;
  if not (CreateDir(Stage) and CreateDir(Stage + '\journal') and
          CreateDir(Stage + '\journal\payload')) then begin
    Why := 'Setup could not create its temporary folder ' + Stage + '.';
    DelTree(Stage, True, True, True);
    Exit;
  end;
  if not (ApplySecurity(Stage, SDDL_SHARED) and
          ApplySecurity(Stage + '\journal', SDDL_SHARED) and
          ApplySecurity(Stage + '\journal\payload', SDDL_PAYLOAD)) then begin
    Why := 'Setup could not set the permissions of the journal folders.';
    DelTree(Stage, True, True, True);
    Exit;
  end;
  if MoveFileEx(Stage, JournalRoot(), 0) = 0 then begin
    Err := DLLGetLastError();
    DelTree(Stage, True, True, True);
    if Err = ERROR_NOT_SAME_DEVICE then
      Why := 'Setup could not move the journal folder to ' + JournalRoot() + ': ' +
        'ProgramData is on a different drive from Program Files, and Setup can only ' +
        'move a folder within one drive (error 17). On a standard Windows install both ' +
        'are on the same drive. Nothing was installed.'
    else
      Why := 'Setup could not move the journal folder to ' + JournalRoot() +
        ' (error ' + IntToStr(Err) + '). If a folder of that name appeared while Setup ran, ' +
        'look at it, remove it, and run Setup again.';
    Exit;
  end;
  if not RegWriteDWordValue(HKLM, MARKER_KEY, MARKER_VALUE, 1) then
    Log('Journal folders: created, but the marker could not be written.');
  Log('Journal folders: created ' + JournalRoot() + ' with protected permissions.');
  Result := True;
end;

{ A subfolder of the verified root: verified as it is, or created now and
  given its DACL (the root it sits in admits only administrators). }
function KeepOrCreateSubfolder(Path, Sddl: String; var Why: String): Boolean;
var
  Found: String;
begin
  Result := False;
  if PathKind(Path) = 0 then begin
    if not CreateDir(Path) then begin
      Why := 'Setup could not create ' + Path + '.';
      Exit;
    end;
    if not ApplySecurity(Path, Sddl) then begin
      Why := 'Setup could not set the permissions of ' + Path + '.';
      Exit;
    end;
    Log('Journal folders: created ' + Path + '.');
  end else begin
    Found := InspectFolder(Path, Sddl, True);
    if Found <> '' then begin
      Why := FolderExistsText(Found);
      Exit;
    end;
  end;
  Result := True;
end;

function KeepExistingJournal(var Why: String): Boolean;
var
  Root, Found: String;
begin
  Result := False;
  Root := JournalRoot();
  if not RegValueExists(HKLM, MARKER_KEY, MARKER_VALUE) then begin
    Why := FolderExistsText('this Setup''s marker (HKLM\' + MARKER_KEY + ') is missing, ' +
      'so an earlier OxidePanel Setup did not make it.');
    Exit;
  end;
  Found := InspectFolder(Root, SDDL_SHARED, True);
  if Found <> '' then begin
    Why := FolderExistsText(Found);
    Exit;
  end;
  if not KeepOrCreateSubfolder(Root + '\journal', SDDL_SHARED, Why) then Exit;
  if not KeepOrCreateSubfolder(Root + '\journal\payload', SDDL_PAYLOAD, Why) then Exit;
  Log('Journal folders: kept ' + Root + '; its permissions are exactly Setup''s.');
  Result := True;
end;

function PrepareJournal(var Why: String): Boolean;
begin
  if PathKind(JournalRoot()) = 0 then
    Result := MakeFreshJournal(Why)
  else
    Result := KeepExistingJournal(Why);
end;

{ ---------------------------------------------------------------------- }
{ Running copies

  The app has no fixed mutex for AppMutex (its single-instance event name
  depends on the settings folder), and Setup must not end processes itself:
  ending the helper could cut a journal write. So Setup asks whether any of
  the three installed programs is in use: a running program's file cannot
  be opened for writing (probed: error 32, sharing violation, on a running
  program; opens again once it exited). Nothing is written; the handle is
  closed at once. It fails closed: an existing file that cannot be opened
  for writing for any reason counts as in use. Only the files in the
  install folder are asked about, so a build-folder or portable copy
  elsewhere does not count. }

function FileInUse(Path: String): Boolean;
var
  H: INT_PTR;
  Err: Integer;
begin
  Result := False;
  if not FileExists(Path) then Exit;
  H := CreateFile(Path, GENERIC_WRITE, FILE_SHARE_ALL, 0, OPEN_EXISTING, 0, 0);
  if H = -1 then begin
    Result := True;
    Err := DLLGetLastError();
    if Err <> ERROR_SHARING_VIOLATION then
      Log(Format('%s cannot be opened for writing (error %d); treated as running.', [Path, Err]));
  end else
    CloseHandle(H);
end;

function AnyProgramRunning(): Boolean;
var
  Dir: String;
begin
  Dir := ExpandConstant('{app}');
  Result := FileInUse(Dir + '\{#UiExe}') or FileInUse(Dir + '\{#HelperExe}') or
            FileInUse(Dir + '\{#StubExe}');
end;

{ True once nothing runs; False if the user cancels (or, when message
  boxes are suppressed, at the first check that finds a running copy). }
function WaitUntilClosed(Action: String): Boolean;
begin
  Result := True;
  while AnyProgramRunning() do begin
    if SuppressibleMsgBox('OxidePanel is running. Close OxidePanel (its window, and its ' +
         'tray icon if it has one), then choose Retry to ' + Action + '.' + #13#10#13#10 +
         'The administrator helper closes by itself shortly after OxidePanel closes.',
         mbError, MB_RETRYCANCEL, IDCANCEL) <> IDRETRY then begin
      Result := False;
      Exit;
    end;
  end;
end;

{ ---------------------------------------------------------------------- }
{ Setup }

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Stage, Why: String;
begin
  { First: the install folder is Program Files\OxidePanel and nothing else. }
  Result := CheckInstallFolder();
  if Result <> '' then Exit;
  { An upgrade: the running app is closed first. }
  if not WaitUntilClosed('continue Setup') then begin
    Result := 'OxidePanel is still running. Close it and run Setup again.';
    Exit;
  end;
  { A staging folder left by an earlier Setup that stopped: inside the
    verified install folder, so only an administrator made it. A link there
    is refused rather than deleted. }
  Stage := ExpandConstant('{app}\journal-setup.tmp');
  case PathKind(Stage) of
    1: DelTree(Stage, True, True, True);
    2: begin
         Result := Stage + ' is not a plain folder. Look at it, remove it, and run Setup again.';
         Exit;
       end;
  end;
  Why := '';
  if not PrepareJournal(Why) then
    Result := Why;
end;

{ ---------------------------------------------------------------------- }
{ Uninstall, in the order docs\INSTALLER.md gives }

function InitializeUninstall(): Boolean;
begin
  { 1. OxidePanel closed first; the helper exits with it. }
  Result := WaitUntilClosed('continue removing OxidePanel');
end;

{ 2. Machine-wide: the IFEO Debugger value of control.exe, in one registry
  view, only where it is exactly ours: "<install folder>\oxide-redirect.exe"
  with the quotes, compared ignoring case as the helper does. Someone
  else's value stays. After ours is removed, the control.exe key is removed
  too if nothing is left in it (the helper may have created it). }
procedure RemoveIfeoValue(RootKey: Integer; ViewName: String);
var
  Value, Ours: String;
begin
  Ours := '"' + StubPath() + '"';
  if not RegQueryStringValue(RootKey, IFEO_KEY, 'Debugger', Value) then begin
    Log('Redirect: no control.exe Debugger value in the ' + ViewName + ' view.');
    Exit;
  end;
  if CompareText(Value, Ours) <> 0 then begin
    Log('Redirect: the control.exe Debugger value in the ' + ViewName +
      ' view is not OxidePanel''s; left alone.');
    Exit;
  end;
  if not RegDeleteValue(RootKey, IFEO_KEY, 'Debugger') then begin
    Log('Redirect: could not remove OxidePanel''s control.exe Debugger value (' + ViewName + ' view).');
    Exit;
  end;
  Log('Redirect: removed OxidePanel''s control.exe Debugger value (' + ViewName + ' view).');
  if RegDeleteKeyIfEmpty(RootKey, IFEO_KEY) then
    Log('Redirect: the control.exe key was empty and is removed (' + ViewName + ' view).');
end;

{ Count of a key's named values (the default value, named '', not counted). }
function NamedValueCount(RootKey: Integer; SubKey: String): Integer;
var
  Names: TArrayOfString;
  I: Integer;
begin
  Result := 0;
  if RegGetValueNames(RootKey, SubKey, Names) then
    for I := 0 to GetArrayLength(Names) - 1 do
      if Names[I] <> '' then
        Result := Result + 1;
end;

function SubkeyCount(RootKey: Integer; SubKey: String): Integer;
var
  Names: TArrayOfString;
begin
  Result := 0;
  if RegGetSubkeyNames(RootKey, SubKey, Names) then
    Result := GetArrayLength(Names);
end;

{ 3. Per user: this account's .cpl verb, only if its command is exactly
  ours and holds nothing else (the app's own rule: anything extra means it
  is not ours). Then each key up to cplfile, only if left empty. This
  reaches only the account running the uninstaller. }
procedure RemoveCplVerb();
var
  Verb, Command, Value, Ours: String;
begin
  Verb := CPLFILE_KEY + '\shell\cplopen';
  Command := Verb + '\command';
  Ours := '"' + StubPath() + '"' + VERB_ARGS;
  if not RegQueryStringValue(HKCU, Command, '', Value) then begin
    Log('Redirect: this account has no .cpl verb of its own.');
    Exit;
  end;
  if CompareText(Value, Ours) <> 0 then begin
    Log('Redirect: this account''s .cpl verb is not OxidePanel''s; left alone.');
    Exit;
  end;
  if (NamedValueCount(HKCU, Command) > 0) or (SubkeyCount(HKCU, Command) > 0) then begin
    Log('Redirect: this account''s .cpl verb holds something else too; left alone.');
    Exit;
  end;
  if not RegDeleteValue(HKCU, Command, '') then begin
    Log('Redirect: could not remove this account''s .cpl verb.');
    Exit;
  end;
  RegDeleteKeyIfEmpty(HKCU, Command);
  RegDeleteKeyIfEmpty(HKCU, Verb);
  RegDeleteKeyIfEmpty(HKCU, CPLFILE_KEY + '\shell');
  RegDeleteKeyIfEmpty(HKCU, CPLFILE_KEY);
  Log('Redirect: removed this account''s .cpl verb.');
end;

{ The journal may be deleted only if the root, journal and payload (each
  that exists) are exactly as Setup made them: then only administrators
  could have put anything inside, and none of them is a link. }
function JournalDeletable(): String;
var
  Root: String;
begin
  Root := JournalRoot();
  Result := InspectFolder(Root, SDDL_SHARED, True);
  if Result = '' then
    if PathKind(Root + '\journal') <> 0 then
      Result := InspectFolder(Root + '\journal', SDDL_SHARED, True);
  if Result = '' then
    if PathKind(Root + '\journal\payload') <> 0 then
      Result := InspectFolder(Root + '\journal\payload', SDDL_PAYLOAD, True);
end;

{ 5. The journal: kept unless the user says otherwise. Default: keep. }
procedure MaybeDeleteJournal();
var
  Root, Found: String;
begin
  Root := JournalRoot();
  if PathKind(Root) = 0 then Exit;
  if SuppressibleMsgBox('Also delete OxidePanel''s record of machine-wide changes?' + #13#10#13#10 +
       Root + #13#10#13#10 +
       'It is the history of changes OxidePanel made for all users (DNS, services, ' +
       'machine environment variables and the like), and what is needed to undo them. ' +
       'Choose No to keep it; a later OxidePanel install uses it again.',
       mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) <> IDYES then begin
    Log('Journal folders: kept ' + Root + '.');
    Exit;
  end;
  Found := JournalDeletable();
  if Found <> '' then begin
    Log('Journal folders: not deleted: ' + Found);
    SuppressibleMsgBox('The record of machine-wide changes was not deleted: ' + Found + #13#10#13#10 +
      'Look at ' + Root + ' and delete it by hand if you are sure.',
      mbError, MB_OK, IDOK);
    Exit;
  end;
  if DelTree(Root, True, True, True) then begin
    RegDeleteValue(HKLM, MARKER_KEY, MARKER_VALUE);
    RegDeleteKeyIfEmpty(HKLM, MARKER_KEY);
    RegDeleteKeyIfEmpty(HKLM, 'SOFTWARE\OxidePanel');
    Log('Journal folders: deleted ' + Root + '.');
  end else
    SuppressibleMsgBox('Some of ' + Root + ' could not be deleted. You can delete it by hand ' +
      'from an administrator Command Prompt.', mbError, MB_OK, IDOK);
end;

{ 6. Other accounts that switched .cpl files on: their .cpl files stop
  opening once the stub is gone. The uninstaller cannot reach their
  settings, so it shows the line each of them runs. }
procedure ShowRecoveryLine();
begin
  SuppressibleMsgBox('OxidePanel has been removed.' + #13#10#13#10 +
    'If another Windows account on this PC had "Open .cpl files in OxidePanel" switched on, ' +
    'its .cpl files (ncpa.cpl, for example) no longer open. That includes your own account ' +
    'if you entered another account''s administrator password to remove OxidePanel: the ' +
    'uninstaller then cleaned up that other account, not yours. To fix it, sign in to the ' +
    'account, open a Command Prompt (not as administrator) and run:' + #13#10#13#10 +
    RECOVERY_LINE + #13#10#13#10 +
    'It removes only that account''s own .cpl setting. Ctrl+C copies this message.',
    mbInformation, MB_OK, IDOK);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  case CurUninstallStep of
    usUninstall:
      begin
        { Before any file is removed, so control.exe never points at a
          missing stub. }
        RemoveIfeoValue(HKLM64, '64-bit');
        RemoveIfeoValue(HKLM32, '32-bit');
        RemoveCplVerb();
      end;
    usPostUninstall:
      begin
        { 4. The program files are gone by now (Inno Setup removed them). }
        MaybeDeleteJournal();
        ShowRecoveryLine();
      end;
  end;
end;
