# Tries install.ps1 with a package from scripts/package.sh and a local copy of the release page.
# Everything happens in temporary folders. Nothing on this computer is replaced.
#
#   packaging/test-install.ps1 dist/pii-guard-windows-x64.zip
param([Parameter(Mandatory)][string]$Archive)
$ErrorActionPreference = 'Stop'

$Archive = (Resolve-Path $Archive).Path
$repository = Split-Path $PSScriptRoot
$root = Join-Path ([IO.Path]::GetTempPath()) "pii-guard-test-$PID"
$releases = Join-Path $root 'releases'
$files = Join-Path $releases 'download/v9.8.7'
$user = Join-Path $root 'user'
$registry = 'HKCU:\Software\PII Guard installer test'
$startMenu = Join-Path $user 'Roaming/Microsoft/Windows/Start Menu/Programs'
New-Item -ItemType Directory $files, $startMenu, (Join-Path $user 'Roaming/obs-studio') | Out-Null
New-Item $registry -Force | Out-Null
New-ItemProperty $registry Path -Value '%USERPROFILE%\bin' -PropertyType ExpandString | Out-Null

$python = if (Get-Command python -ErrorAction Ignore) { 'python' } else { 'python3' }
$server = Start-Process $python "`"$PSScriptRoot/test-server.py`" `"$releases`"" -PassThru -NoNewWindow

function Get-Snapshot {
    (Get-ChildItem $user -Recurse -File | Sort-Object FullName |
        ForEach-Object { "$($_.FullName) $((Get-FileHash $_.FullName).Hash)" }) -join "`n"
}

# Runs the installer the way people do, in the same edition of PowerShell as this test.
function Install([string]$break) {
    $env:BREAK = $break
    $script:output = & (Get-Process -Id $PID).Path -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'run.ps1') 2>&1 | Out-String
    $output -like '*is installed.*'
}

function Assert($condition, $problem) {
    if (-not $condition) { throw "$problem`n$output" }
}

# The installer must stop with this message and leave everything as it was.
function Assert-Refuses($name, $message, $break) {
    $before = Get-Snapshot
    Assert (-not (Install $break)) "${name}: it should have stopped"
    Assert ($output -like "*$message*") "${name}: it should have said '$message'"
    Assert ((Get-Snapshot) -eq $before) "${name}: files changed"
    Write-Host "ok: $name"
}

$programs = Join-Path $user 'Local/Programs/PII Guard'
$plugin = Join-Path $user 'ProgramData/obs-studio/plugins/pii_guard_obs'

function Assert-Installed($name) {
    Assert (Install '') "${name}: it failed"
    & (Join-Path $programs 'pii-guard.exe') --version | Out-Null
    Assert ($LASTEXITCODE -eq 0) "${name}: pii-guard does not run"
    foreach ($file in 'pii_guard_obs.dll', 'bin/64bit/pii_guard_obs.dll') {
        Assert (Test-Path (Join-Path $plugin $file)) "${name}: $file is missing"
    }
    Assert (-not (Get-ChildItem $user -Recurse | Where-Object Name -Match '\.(new|old)\.\d+$')) "${name}: temporary files are left"
    $path = (Get-Item $registry).GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    Assert ($path -eq "%USERPROFILE%\bin;$env:LOCALAPPDATA\Programs\PII Guard") "${name}: the PATH is wrong: $path"
    Write-Host "ok: $name"
}

$saved = @{}
try {
    foreach ($folder in @{ LOCALAPPDATA = 'Local'; APPDATA = 'Roaming'; ProgramData = 'ProgramData' }.GetEnumerator()) {
        $saved[$folder.Key] = [Environment]::GetEnvironmentVariable($folder.Key)
        [Environment]::SetEnvironmentVariable($folder.Key, (Join-Path $user $folder.Value))
    }
    $port = Join-Path $releases 'port'
    while (-not (Test-Path $port) -or -not (Get-Content $port)) { Start-Sleep -Milliseconds 100 }
    (Get-Content (Join-Path $repository 'install.ps1') -Raw).
        Replace('https://github.com/pc-style/stream-guard/releases', "http://127.0.0.1:$(Get-Content $port)/releases").
        Replace('HKCU:\Environment', $registry) | Set-Content (Join-Path $root 'install.ps1')
    @'
# Lets a test stop the installation while it puts the new OBS plugin in place, or the shortcut.
function New-Object {
    # Expand-Archive uses this command too.
    if ($env:BREAK -eq 'shortcut' -and $args -contains 'WScript.Shell') { throw 'Access is denied.' }
    Microsoft.PowerShell.Utility\New-Object @args
}
function Move-Item($from, $to) {
    if ($env:BREAK -eq 'plugin' -and $from -like '*pii_guard_obs.new.*') { throw 'There is not enough space on the disk.' }
    Microsoft.PowerShell.Management\Move-Item $from $to
}
Get-Content (Join-Path $PSScriptRoot 'install.ps1') -Raw | Invoke-Expression
'@ | Set-Content (Join-Path $root 'run.ps1')

    Assert-Refuses 'no release' 'no published release yet'

    'v9.8.7' | Set-Content (Join-Path $releases 'latest')
    $zip = Join-Path $files 'pii-guard-windows-x64.zip'
    Copy-Item $Archive $zip
    "$((Get-FileHash $zip).Hash.ToLower())  pii-guard-windows-x64.zip" | Set-Content (Join-Path $files 'SHA256SUMS')
    Assert-Refuses 'first installation fails halfway' 'put back as it was' 'plugin'
    Assert-Installed 'first installation'

    # What an older version leaves behind, with files that the new one doesn't have.
    'old' | Set-Content (Join-Path $programs 'old-file')
    'old' | Set-Content (Join-Path $plugin 'old-file')
    'x' | Add-Content $zip
    Assert-Refuses 'wrong checksum' 'does not match the SHA-256 sum'
    Copy-Item $Archive $zip
    Assert-Refuses 'update fails halfway' 'put back as it was' 'plugin'
    Assert-Installed 'update'
    Assert (-not (Get-ChildItem $user -Recurse -Filter old-file)) 'update: old files are left'
    Assert (Install 'shortcut') 'no shortcut: it should be installed all the same'
    Assert ($output -like '*could not be added to the Start menu*') 'no shortcut: it should have said so'
    Write-Host 'ok: no shortcut'
} finally {
    Stop-Process $server
    foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
    Remove-Item $registry
    Remove-Item $root -Recurse -Force
}
