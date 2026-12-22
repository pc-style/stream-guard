# Installs the latest PII Guard release on Windows, or updates an older version. It needs no
# administrator rights:
#
#   irm https://raw.githubusercontent.com/pc-style/stream-guard/main/install.ps1 | iex
#
# The download is checked before anything is replaced. If a later step fails, the version that
# was installed before is put back.

& {
    $ErrorActionPreference = 'Stop'
    # Windows PowerShell downloads many times slower while it draws a progress bar.
    $ProgressPreference = 'SilentlyContinue'

    $releases = 'https://github.com/pc-style/stream-guard/releases'
    $package = 'pii-guard-windows-x64'
    $work = $null
    # Each item knows where it belongs, where the new version waits and where the old one is kept.
    $items = [Collections.Generic.List[object]]::new()
    $state = 'preparing'
    $failed = $false

    # Copies a folder next to the place where it belongs, so that swapping only takes two renames.
    function Add-Item($from, $to) {
        $item = @{ Target = $to; New = "$to.new.$PID"; Old = "$to.old.$PID" }
        $items.Add($item)
        New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
        Copy-Item -LiteralPath $from -Destination $item.New -Recurse
        $item
    }

    try {
        if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -and $env:PROCESSOR_ARCHITEW6432 -ne 'AMD64') {
            throw 'On Windows, PII Guard needs a 64-bit Intel or AMD processor.'
        }
        # Older versions of Windows PowerShell don't offer this on their own, and GitHub needs it.
        [Net.ServicePointManager]::SecurityProtocol =
            [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

        try {
            $answer = (Invoke-WebRequest "$releases/latest" -UseBasicParsing).BaseResponse
        } catch {
            throw "Could not reach GitHub to find the latest release. $($_.Exception.Message)"
        }
        # Windows PowerShell and PowerShell 7 keep the final address in different places.
        $latest = if ($answer.ResponseUri) { $answer.ResponseUri.AbsoluteUri } else { $answer.RequestMessage.RequestUri.AbsoluteUri }
        # GitHub sends people to the list of releases while no release is published.
        if ($latest -like '*/releases') {
            throw 'PII Guard has no published release yet, so there is nothing to install.'
        }
        if ($latest -notlike '*/releases/tag/*') { throw "GitHub gave an unexpected answer: $latest" }
        $tag = $latest.Substring($latest.LastIndexOf('/') + 1)
        $version = $tag -replace '^v', ''

        $work = Join-Path ([IO.Path]::GetTempPath()) "pii-guard-$([guid]::NewGuid())"
        New-Item -ItemType Directory $work | Out-Null
        $zip = Join-Path $work "$package.zip"
        $sums = Join-Path $work 'SHA256SUMS'
        Write-Host "Downloading PII Guard $version..."
        try {
            Invoke-WebRequest "$releases/download/$tag/SHA256SUMS" -UseBasicParsing -OutFile $sums
            Invoke-WebRequest "$releases/download/$tag/$package.zip" -UseBasicParsing -OutFile $zip
        } catch {
            throw "The download failed. $($_.Exception.Message)"
        }

        $expected = Get-Content $sums | ForEach-Object { if ($_ -match "^([0-9a-f]{64}) [ *]$package\.zip$") { $Matches[1] } }
        if (-not $expected -or (Get-FileHash $zip -Algorithm SHA256).Hash -ne $expected) {
            throw 'The download does not match the SHA-256 sum of the release, so it was not used.'
        }
        Expand-Archive $zip $work
        $package = Join-Path $work $package

        $programs = Join-Path $env:LOCALAPPDATA 'Programs\PII Guard'
        $item = Add-Item (Join-Path $package 'PII Guard') $programs
        try {
            & (Join-Path $item.New 'pii-guard.exe') --version | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "It stopped with code $LASTEXITCODE." }
        } catch {
            throw ("Windows did not run PII Guard: $($_.Exception.GetBaseException().Message)`n" +
                'PII Guard is not signed, because a certificate costs money. Smart App Control blocks such ' +
                'programs and allows no exceptions, so PII Guard only runs while it is off. You can check ' +
                'it in Windows Security > App & browser control.')
        }
        $hasApp = Test-Path (Join-Path $item.New 'pii-guard-app.exe')

        $plugin = Join-Path $env:ProgramData 'obs-studio\plugins\pii_guard_obs'
        $obs = (Test-Path (Join-Path $env:APPDATA 'obs-studio')) -or
            (Test-Path (Join-Path $env:ProgramFiles 'obs-studio\bin\64bit\obs64.exe'))
        if ($obs) {
            if ((Test-Path $plugin) -and (Get-Process obs64 -ErrorAction SilentlyContinue)) {
                throw 'OBS is open and uses the PII Guard plugin. Close OBS, then run this again.'
            }
            try {
                Add-Item (Join-Path $package 'pii_guard_obs') $plugin | Out-Null
            } catch [UnauthorizedAccessException] {
                Remove-Item $items[-1].New -Recurse -Force -ErrorAction SilentlyContinue
                $items.RemoveAt($items.Count - 1)
                $obs = $false
                Write-Host ("The OBS plugin was left out, because your account can't write to $(Split-Path $plugin). " +
                    'Ask an administrator to give your account access to that folder, then run this again.')
            }
        }

        # Windows can't rename the folder of a program that is running.
        Get-Process pii-guard-app, pii-guard -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -and (Split-Path $_.Path) -eq $programs } |
            ForEach-Object { Stop-Process $_ -Force; $_.WaitForExit(5000) | Out-Null }

        $state = 'replacing'
        foreach ($item in $items) {
            if (Test-Path $item.Target) { Move-Item $item.Target $item.Old }
            Move-Item $item.New $item.Target
        }
        $state = 'finished'

        Write-Host "`nPII Guard $version is installed." -ForegroundColor Green

        # PII Guard also works without a shortcut and without being on the PATH.
        if ($hasApp) {
            $app = Join-Path $programs 'pii-guard-app.exe'
            try {
                $link = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\PII Guard.lnk'
                $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
                $shortcut.TargetPath = $app
                $shortcut.Save()
                Write-Host 'Open it from the Start menu.'
            } catch {
                Write-Host "It could not be added to the Start menu. Open it here: $app" -ForegroundColor Yellow
            }
        }
        $command = 'pii-guard'
        try {
            # Keeps entries like %USERPROFILE% as they are.
            $key = Get-Item 'HKCU:\Environment'
            $path = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
            if (($path -split ';') -notcontains $programs) {
                Set-ItemProperty $key.PSPath Path (($path.TrimEnd(';'), $programs | Where-Object { $_ }) -join ';') -Type ExpandString
                # Setting and removing a variable this way tells open programs that the PATH changed.
                [Environment]::SetEnvironmentVariable('PII_GUARD_INSTALL', '1', 'User')
                [Environment]::SetEnvironmentVariable('PII_GUARD_INSTALL', [NullString]::Value, 'User')
            }
        } catch {
            $command = "& `"$(Join-Path $programs 'pii-guard.exe')`""
            Write-Host 'It could not be added to your PATH.' -ForegroundColor Yellow
        }
        if ($obs) {
            Write-Host "`nOBS: restart it, then choose Sources > + > PII Guard to add the protected picture."
        }
        Write-Host "`nTo see whether everything works on this computer, open a new terminal and run: $command doctor"
    } catch {
        Write-Host $_.Exception.Message -ForegroundColor Red
        $failed = $true
    } finally {
        # This also runs after Ctrl+C.
        $restored = $true
        foreach ($item in $items) {
            try {
                if ($state -eq 'replacing' -and (Test-Path $item.Old)) {
                    if (Test-Path $item.Target) { Remove-Item $item.Target -Recurse -Force }
                    Move-Item $item.Old $item.Target
                } elseif ($state -eq 'replacing' -and -not (Test-Path $item.New)) {
                    # There was no previous version, and the new one is already in place.
                    Remove-Item $item.Target -Recurse -Force
                }
            } catch {
                $restored = $false
                Write-Host "Could not put back $($item.Target). The previous version is at $($item.Old)." -ForegroundColor Red
            }
            foreach ($rest in $item.New, $(if ($state -eq 'finished') { $item.Old })) {
                if ($rest -and (Test-Path $rest)) {
                    Remove-Item $rest -Recurse -Force -ErrorAction SilentlyContinue
                    if (Test-Path $rest) { Write-Host "Could not delete $rest. You can delete it yourself." }
                }
            }
        }
        if ($state -eq 'preparing') {
            Write-Host 'Nothing was changed.'
        } elseif ($state -eq 'replacing' -and $restored) {
            Write-Host 'The installation did not finish. Everything was put back as it was.'
        }
        if ($work) { Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue }
    }
    # Pasted into a terminal, "exit" would close the window.
    if ($failed -and $PSCommandPath) { exit 1 }
}
