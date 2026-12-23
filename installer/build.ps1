# Build the block it. MSI: target\installer\blockit-<version>-x64.msi
#
#   powershell -ExecutionPolicy Bypass -File installer\build.ps1 [-SkipCargo]
#
# Needs: Rust (MSVC), VS 2022 Build Tools (for the VC++ runtime DLLs), the
# .NET SDK (WiX 5.0.2 is a repo-local tool: .config\dotnet-tools.json), and
# the models in models\ (tools\models\setup.py).
param([switch]$SkipCargo)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version = "([0-9.]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value

if (-not $SkipCargo) {
    cargo build --release -p blockit-service -p blockit-agent -p blockit-tray -p blockit-app
    if ($LASTEXITCODE) { throw "cargo build failed" }
    # msiexec loads the custom-action DLL from a temp folder: no VC++
    # runtime there, so link it statically (own target dir: other flags).
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    try {
        cargo build --release -p blockit-msica --target-dir target\msica
        if ($LASTEXITCODE) { throw "cargo build (msica) failed" }
    } finally {
        Remove-Item Env:RUSTFLAGS
    }
}

$crt = Get-ChildItem "${env:ProgramFiles(x86)}\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT",
        "$env:ProgramFiles\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT" -Directory -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -First 1
if (-not $crt) { throw "VC++ redist folder (Microsoft.VC14x.CRT) not found" }

foreach ($f in 'data\bible\web.pack', 'models\onnxruntime.dll', 'models\DirectML.dll',
               'models\nsfw_mobilenet_v2_140_224.int8.onnx', 'models\nudenet_320n.int8.onnx',
               'models\nsfw_checker.int8.onnx') {
    if (-not (Test-Path $f)) { throw "missing $f (run tools\models\setup.py)" }
}

New-Item -ItemType Directory -Force target\installer | Out-Null
$out = "target\installer\blockit-$version-x64.msi"
dotnet tool restore | Out-Null
dotnet tool run wix build installer\blockit.wxs -arch x64 `
    -d Version=$version `
    -d Bin=target\release `
    -d CaDll=target\msica\release\blockit_msica.dll `
    -d Models=models `
    -d Data=data `
    -d Crt="$($crt.FullName)" `
    -d Icon=apps\desktop\icons\icon.ico `
    -o $out
if ($LASTEXITCODE) { throw "wix build failed" }
$size = [math]::Round((Get-Item $out).Length / 1MB, 1)
Write-Host "built $out ($size MB)"
