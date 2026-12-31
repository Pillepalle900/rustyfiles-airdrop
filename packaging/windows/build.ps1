# Builds the one setup with rustyfiles and AirDrop: target\airdrop-setup\rustyfiles-airdrop-setup.exe. Needs Inno Setup 6.
#   -NoBuild: takes the programs that are in target\release already
param([switch]$NoBuild)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
$out = "$root\target\airdrop-setup"
$iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 is missing: winget install JRSoftware.InnoSetup' }

if (-not $NoBuild) {
    Push-Location $root
    try { cargo build --release --locked -p rf-app -p rf-dialog -p rf-shellguard -p rf-elevate -p rf-launcher } finally { Pop-Location }
    if ($LASTEXITCODE) { throw 'The build failed.' }
}

# nekodrop's own setup, exactly the one this was written against
$neko = "$out\nekodrop-3.8.6-setup.exe"
$sha = '01862E96BE78087FACE4166278E9FC249F2783144D32F9E5C1300FB8AAC4997D'
New-Item -ItemType Directory -Force $out | Out-Null
if (-not (Test-Path $neko)) {
    $ProgressPreference = 'SilentlyContinue'
    Invoke-WebRequest -UseBasicParsing 'https://github.com/zheznanohana/nekodrop/releases/download/v3.8.6/nekodrop-3.8.6-setup.exe' -OutFile $neko
}
if ((Get-FileHash $neko -Algorithm SHA256).Hash -ne $sha) { throw "Not the expected file: $neko" }

# The compiler leaves the paths of this PC in the programs, and with them the user's name: written over, at the same length
$bin = "$out\bin"
New-Item -ItemType Directory -Force $bin | Out-Null
$latin = [Text.Encoding]::GetEncoding(28591)
$name = $latin.GetString([Text.Encoding]::UTF8.GetBytes((Split-Path $env:USERPROFILE -Leaf)))
foreach ($f in 'rustyfiles.exe', 'directlook.exe', 'rustyfiles-shellguard.exe', 'rustyfiles-elevated.exe', 'rustyfiles_dialog.dll') {
    $text = $latin.GetString([IO.File]::ReadAllBytes("$root\target\release\$f"))
    foreach ($sep in '\', '/') { $text = $text.Replace("Users$sep$name", "Users$sep" + 'x' * $name.Length) }
    [IO.File]::WriteAllBytes("$bin\$f", $latin.GetBytes($text))
}

$version = [regex]::Match((Get-Content "$root\Cargo.toml" -Raw), '(?m)^version = "([^"]+)"').Groups[1].Value
& $iscc /Q "/DAppVersion=$version" "/DBin=$bin" "/DNeko=$neko" "/DOut=$out" "$PSScriptRoot\rustyfiles-airdrop.iss"
if ($LASTEXITCODE) { throw 'Inno Setup failed.' }
Get-FileHash "$out\rustyfiles-airdrop-setup.exe" | Format-List Path, Hash
