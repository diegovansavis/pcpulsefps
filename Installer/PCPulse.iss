#define MyAppName "PCPulse FPS"
#ifndef MyAppVersion
  #define MyAppVersion "2.3.0"
#endif
#define MyAppPublisher "PCPulse"
#define MyAppExeName "PCPulse.exe"

[Setup]
AppId={{9F3B7C2D-4E5A-4B6C-8D9E-0F1A2B3C4D5E}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir=Output
OutputBaseFilename=PCPulse-Setup-{#MyAppVersion}
SetupIconFile=..\Assets\app.ico
UninstallDisplayIcon={app}\{#MyAppExeName},0
UninstallDisplayName={#MyAppName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=no
RestartApplications=no
ShowLanguageDialog=no
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductName={#MyAppName}
VersionInfoDescription=PCPulse FPS - Instalador pequeno (baixa do GitHub)
VersionInfoCopyright={#MyAppPublisher}

[Languages]
Name: "brazilian"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"

[Tasks]
Name: "desktopicon"; Description: "Criar atalho na área de trabalho"; GroupDescription: "Atalhos:"

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; IconIndex: 0; Comment: "Temperatura, uso e FPS com overlay"
Name: "{autoprograms}\Desinstalar o {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; IconIndex: 0; Tasks: desktopicon

[UninstallDelete]
Type: filesandordirs; Name: "{app}"

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "Abrir o {#MyAppName} agora"; Flags: shellexec nowait postinstall skipifsilent; Check: AppExeExists

[UninstallRun]
Filename: "{app}\PCPulseSvc.exe"; Parameters: "--uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "SvcUninstall"; Check: SvcExeExists

[Code]
var
  StagingDir: String;

function AppExeExists: Boolean;
begin
  Result := FileExists(ExpandConstant('{app}\{#MyAppExeName}'));
end;

function SvcExeExists: Boolean;
begin
  Result := FileExists(ExpandConstant('{app}\PCPulseSvc.exe'));
end;

procedure CopyRequiredFile(const FileName: String);
var
  Src, Dst: String;
begin
  Src := StagingDir + '\' + FileName;
  Dst := ExpandConstant('{app}\') + FileName;
  if not FileExists(Src) then
    RaiseException('Arquivo baixado não encontrado: ' + FileName + '. Verifique a internet e tente instalar de novo.');
  if not FileCopy(Src, Dst, False) then
    RaiseException('Não foi possível copiar ' + FileName + ' para a pasta do programa. Feche o PCPulse FPS e tente instalar de novo.');
  if not FileExists(Dst) then
    RaiseException('Arquivo não ficou na pasta do programa: ' + FileName + '. Tente instalar de novo.');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ScriptPath, PsCmd: String;
  ResultCode: Integer;
begin
  Result := '';
  StagingDir := ExpandConstant('{commonappdata}\PCPulseFPS\stage');
  ForceDirectories(StagingDir);
  ScriptPath := ExpandConstant('{tmp}\pcp_fetch.ps1');

  SaveStringToFile(ScriptPath,
    '$ErrorActionPreference = "Stop"' + #13#10 +
    '[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12' + #13#10 +
    '$hdr = @{ "User-Agent" = "PCPulseFPS-Installer"; "Accept" = "application/vnd.github+json" }' + #13#10 +
    '$rel = Invoke-RestMethod -Uri "https://api.github.com/repos/diegovansavis/pcpulsefps/releases/latest" -Headers $hdr -TimeoutSec 15' + #13#10 +
    '$mAsset = $rel.assets | Where-Object { $_.name -eq "manifest.json" } | Select-Object -First 1' + #13#10 +
    'if (-not $mAsset) { throw "manifest_missing" }' + #13#10 +
    '$manifest = Invoke-RestMethod -Uri $mAsset.browser_download_url -Headers $hdr -TimeoutSec 15' + #13#10 +
    'foreach ($req in @("PCPulse.exe", "PCPulseSvc.exe", "PresentMon.exe")) { if (-not ($manifest.files | Where-Object { $_.name -eq $req })) { throw "manifest_missing_file" } }' + #13#10 +
    '$stage = "' + StagingDir + '"' + #13#10 +
    'foreach ($f in $manifest.files) {' + #13#10 +
    '  $dst = Join-Path $stage $f.name' + #13#10 +
    '  New-Item -ItemType Directory -Force (Split-Path $dst) | Out-Null' + #13#10 +
    '  Invoke-WebRequest -Uri $f.url -OutFile $dst -UseBasicParsing -TimeoutSec 60' + #13#10 +
    '  $sz = (Get-Item $dst).Length' + #13#10 +
    '  $hash = (Get-FileHash $dst -Algorithm SHA256).Hash.ToLower()' + #13#10 +
    '  if ($sz -ne [int64]$f.size -or $hash -ne $f.sha256.ToLower()) { throw "integrity_fail" }' + #13#10 +
    '}' + #13#10,
    False);

  PsCmd := '-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "' + ScriptPath + '"';
  if not Exec('powershell.exe', PsCmd, '', SW_HIDE, ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
  begin
    Result := 'Sem internet ou não foi possível baixar os arquivos do GitHub agora. Conecte-se à internet e tente de novo.';
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  if CurStep = ssInstall then
  begin
    Exec('taskkill.exe', '/F /IM PCPulse.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('taskkill.exe', '/F /IM PCPulseSvc.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(2000);
  end
  else if CurStep = ssPostInstall then
  begin
    ForceDirectories(ExpandConstant('{app}'));
    CopyRequiredFile('PCPulse.exe');
    CopyRequiredFile('PCPulseSvc.exe');
    CopyRequiredFile('PresentMon.exe');
    if not Exec(ExpandConstant('{app}\PCPulseSvc.exe'), '--install', ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) then
      RaiseException('Não foi possível instalar o serviço do PCPulse FPS. Tente instalar de novo como administrador.');
    DelTree(StagingDir, True, True, True);
    if WizardSilent() then
    begin
      Exec(ExpandConstant('{app}\{#MyAppExeName}'), '', '', SW_SHOWNORMAL, ewNoWait, ResultCode);
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    Exec('taskkill.exe', '/F /IM PCPulse.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('taskkill.exe', '/F /IM PCPulseSvc.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(1500);
  end;
end;
