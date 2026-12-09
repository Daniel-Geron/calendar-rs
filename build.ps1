# Builds target\release\gcal.exe.
# Needs Rust (https://rustup.rs) and the MSVC C++ build tools.
# Picks a Visual Studio install that actually has the x64 desktop libraries, which
# avoids "LNK1104: cannot open file 'msvcrt.lib'" when another install lacks them.
param([string]$Command = "build", [switch]$Debug)
$cargo = Join-Path $env:USERPROFILE ".cargo\bin\cargo.exe"
if (-not (Test-Path $cargo)) { $cargo = "cargo" }
$profile = if ($Debug -or $Command -eq "test") { "" } else { "--release" }

$vcvars = $null
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (Test-Path $vswhere) {
    foreach ($p in & $vswhere -all -products * -property installationPath) {
        $msvc = Get-ChildItem "$p\VC\Tools\MSVC" -Directory -ErrorAction SilentlyContinue |
            Sort-Object Name -Descending | Select-Object -First 1
        if ($msvc -and (Test-Path "$($msvc.FullName)\lib\x64\msvcrt.lib")) {
            $vcvars = "$p\VC\Auxiliary\Build\vcvars64.bat"; break
        }
    }
}
Push-Location $PSScriptRoot
try {
    if ($vcvars) { cmd /c "`"$vcvars`" >nul && `"$cargo`" $Command $profile" }
    else { & $cargo $Command $profile }
} finally { Pop-Location }
