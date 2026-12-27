$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$root = Join-Path $here '..'
$pub  = Join-Path $here 'publish'
# versao do Cargo.toml
$toml = Get-Content (Join-Path $root 'Cargo.toml') -Raw
if ($toml -match '(?m)^version\s*=\s*"(\d+\.\d+\.\d+)"') { $ver = $Matches[1] } else { throw 'Versao nao encontrada no Cargo.toml' }
Write-Host "Versao do PCPulse FPS: $ver"

# cargo precisa do dlltool do MSYS2 no PATH (windows-sys gnu)
$cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe"
$env:PATH = "C:\msys64\ucrt64\bin;$env:USERPROFILE\.cargo\bin;$env:PATH"
if (Test-Path $pub) { Remove-Item -Recurse -Force $pub }
Push-Location $root
& $cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw "cargo build falhou ($LASTEXITCODE)" }
New-Item -ItemType Directory -Force $pub | Out-Null
Copy-Item (Join-Path $root 'target\release\PCPulse.exe') $pub
Copy-Item (Join-Path $root 'target\release\PCPulseSvc.exe') $pub
Copy-Item (Join-Path $root 'tools\PresentMon.exe') $pub
Pop-Location

$iscc = @(
    (Join-Path $here '..\..\_build_tools\innosetup\ISCC.exe'),
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
    'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
    'C:\Program Files\Inno Setup 6\ISCC.exe',
    'C:\Users\Usuario\Documents\Qoder\2026-12-23\ec13c481\_build_tools\innosetup\ISCC.exe'
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'ISCC.exe do Inno Setup nao encontrado.' }

& $iscc "/DMyAppVersion=$ver" (Join-Path $here 'PCPulse.iss')
if ($LASTEXITCODE -ne 0) { throw "ISCC falhou ($LASTEXITCODE)" }

$setup = Join-Path $here "Output\PCPulse-Setup-$ver.exe"
Copy-Item $setup (Join-Path $here "..\PCPulse-Setup-$ver.exe") -Force
Write-Host "Instalador gerado: $setup"
