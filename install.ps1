# music-cli installer for Windows (PowerShell)
# Usage: irm https://raw.githubusercontent.com/noobsera13-hash/music-cli/main/install.ps1 | iex
param(
    [Alias("Name")]
    [ValidatePattern('^[a-zA-Z0-9][a-zA-Z0-9_-]*$')]
    [string]$CommandName = "music",
    [switch]$Uninstall,
    [switch]$PurgeData
)

$explicitName = $PSBoundParameters.ContainsKey("CommandName")
& {
    $ErrorActionPreference = "Stop"
    $repo = "noobsera13-hash/music-cli"
    $binDir = Join-Path $env:LOCALAPPDATA "music-cli"
    $oldHashes = @(
        "132466ce3055117b7c92c6cb58f59619c12e8648c67123e2bec75465a8838315",
        "5f2a2b293ab62ea19865a6b6529655aa70be98fa71a97fe02862ee06060aa687",
        "f455c24690fd3b081613130c1d0b6688eda0f3545c1242c6da66915c996bddbc",
        "cc301a51b194ab3209816ed339099585e17f8f04e98ea9682a57520823adc00f",
        "dc385f238a952733f2a55af9cd1c00f81e5dacc15a6f64d930a17e86c0e373a4"
    )

    function Get-MusicHash([string]$Path) {
        (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    }

    function Test-MusicOwned([string]$Path) {
        $file = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
        if (!$file -or $file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            return $false
        }
        $digest = Get-MusicHash $Path
        if ($oldHashes -contains $digest) { return $true }
        $marker = Get-Item -LiteralPath "$Path.music-cli.sha256" -Force -ErrorAction SilentlyContinue
        return ($marker -and !$marker.PSIsContainer -and
            !($marker.Attributes -band [IO.FileAttributes]::ReparsePoint) -and
            ((Get-Content -LiteralPath $marker.FullName) -contains $digest))
    }

    function Test-MusicConflict([string]$Name) {
        $target = Join-Path $binDir "$Name.exe"
        $file = Get-Item -LiteralPath $target -Force -ErrorAction SilentlyContinue
        if ($file -and !(Test-MusicOwned $target)) { return $true }
        $resolved = Get-Command $Name -ErrorAction SilentlyContinue
        return ($resolved -and ($resolved.CommandType -ne "Application" -or $resolved.Path -ne $target))
    }

    function Get-MusicPathParts([string]$Path, [string]$Directory) {
        $Path -split ";" | Where-Object {
            $_ -and [Environment]::ExpandEnvironmentVariables($_.Trim('"')).TrimEnd('\') -ne $Directory
        }
    }

    function Assert-MusicDirectory([string]$Directory) {
        $item = Get-Item -LiteralPath $Directory -Force -ErrorAction SilentlyContinue
        if ($item -and (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint))) {
            throw "Expected a regular directory: $Directory"
        }
    }

    function Remove-MusicData {
        $data = Join-Path $env:LOCALAPPDATA "term-player"
        $lyrics = Join-Path $data "lyrics_cache"
        $helpers = Join-Path $data "bin"
        Assert-MusicDirectory $data
        Assert-MusicDirectory $lyrics
        Assert-MusicDirectory $helpers
        # Soloist, its key and its Spotify login
        $soloist = Join-Path $data "soloist"
        Assert-MusicDirectory $soloist
        if (Test-Path -LiteralPath $soloist) { Remove-Item -LiteralPath $soloist -Recurse -Force }
        $files = @("config.json", "config.lock", "library_cache.json", "ytm-session",
            "spotify-session", "spotify-session.lock", "spotify.log") |
            ForEach-Object { Join-Path $data $_ }
        $files += Join-Path $helpers "yt-dlp.exe"
        if (Test-Path -LiteralPath $lyrics) {
            $files += Get-ChildItem -LiteralPath $lyrics -File -Force |
                Where-Object Name -Match '^[0-9a-f]{16}\.json$' | ForEach-Object FullName
        }
        foreach ($file in $files) {
            if (Test-Path -LiteralPath $file -PathType Leaf) { Remove-Item -LiteralPath $file -Force }
        }
        foreach ($directory in @($lyrics, $helpers, $data)) {
            if ((Test-Path -LiteralPath $directory -PathType Container) -and
                !(Get-ChildItem -LiteralPath $directory -Force | Select-Object -First 1)) {
                [IO.Directory]::Delete($directory)
            }
        }
        Write-Host "Purged settings, caches, session and helper. Library and downloads remain in place."
    }

    if ($PurgeData -and !$Uninstall) { throw "-PurgeData requires -Uninstall." }
    Assert-MusicDirectory $binDir
    if ($Uninstall) {
        $target = Join-Path $binDir "$CommandName.exe"
        if (Get-Item -LiteralPath $target -Force -ErrorAction SilentlyContinue) {
            if (!(Test-MusicOwned $target)) {
                throw "Cannot verify ownership of $target. Choose the installed name with -CommandName."
            }
            Remove-Item -LiteralPath $target -Force
            if (Test-Path -LiteralPath "$target.music-cli.sha256" -PathType Leaf) {
                Remove-Item -LiteralPath "$target.music-cli.sha256" -Force
            }
            Write-Host "Removed $target"
        } else {
            Write-Host "No installation at $target"
        }
        if (!(Get-ChildItem -LiteralPath $binDir -File -Filter "*.exe" -ErrorAction SilentlyContinue)) {
            $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
            $newPath = (Get-MusicPathParts $userPath $binDir) -join ";"
            if ($userPath -and $userPath -ne $newPath) {
                [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
            }
            $env:Path = (Get-MusicPathParts $env:Path $binDir) -join ";"
            if ((Test-Path -LiteralPath $binDir) -and !(Get-ChildItem -LiteralPath $binDir -Force)) {
                [IO.Directory]::Delete($binDir)
            }
        }
        if ($PurgeData) { Remove-MusicData }
        return
    }

    if (Test-MusicConflict $CommandName) {
        Write-Warning "Command $CommandName already belongs to another installation, alias or function."
        if ($explicitName) { throw "Choose a free name with -CommandName (for example music-cli)." }
        $CommandName = "music-cli"
        if (Test-MusicConflict $CommandName) { throw "music-cli is taken too. Choose a free name with -CommandName." }
        Write-Host "Installing as $CommandName."
    }

    function Test-MusicLaunch([string]$Path, [string]$Tag) {
        # Older builds treat --version as a path. Test in a hidden process so
        # those builds reach Rust startup without taking over the user's TUI.
        $legacy = $Tag -in @("v0.1.0", "v0.2.0", "v0.2.1", "v0.3.0", "v0.3.1")
        $deadline = if ($legacy) { 4000 } else { 10000 }
        $start = New-Object System.Diagnostics.ProcessStartInfo
        $start.FileName = $Path
        $start.Arguments = "--version"
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        $start.RedirectStandardInput = $true
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $process = [Diagnostics.Process]::Start($start)
        try {
            $process.StandardInput.Close()
            $output = $process.StandardOutput.ReadToEndAsync()
            $errors = $process.StandardError.ReadToEndAsync()
            $exited = $process.WaitForExit($deadline)
            if (!$exited) {
                $process.Kill()
                $process.WaitForExit()
            }
            if ($exited -and $process.ExitCode -eq 0 -and $output.Result -match '^music-cli [0-9]') {
                return $true
            }
            if (!$legacy) { return $false }
            $escape = [char]27
            return (($output.Result.Contains("$escape[?1049h") -and $output.Result.Contains("$escape[1;1H")) -or
                ($exited -and $errors.Result -match '(?m)^Error: '))
        } finally {
            $process.Dispose()
        }
    }

    New-Item -ItemType Directory -Force -Path $binDir | Out-Null
    $stage = Join-Path $binDir (".music-cli-" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $stage | Out-Null
    $previousTls = [Net.ServicePointManager]::SecurityProtocol
    try {
        [Net.ServicePointManager]::SecurityProtocol = $previousTls -bor [Net.SecurityProtocolType]::Tls12
        $release = $null
        $tag = $null
        try {
            $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/latest" -UseBasicParsing -Headers @{ "User-Agent" = "music-cli-installer" }
            $tag = $release.tag_name
        } catch {
            # Fallback to web redirect when GitHub API rate-limits shared VPN/NAT IPs.
            $req = [Net.HttpWebRequest]::Create("https://github.com/$repo/releases/latest")
            $req.AllowAutoRedirect = $false
            $req.UserAgent = "music-cli-installer"
            $resp = $null
            try {
                $resp = $req.GetResponse()
                $loc = $resp.Headers["Location"]
            } finally {
                if ($resp) { $resp.Close() }
            }
            if ($loc -and $loc -match '/releases/tag/([a-zA-Z0-9][a-zA-Z0-9._-]*)$') {
                $tag = $Matches[1]
            } else {
                throw
            }
        }
        if (!$tag -or $tag -notmatch '^[a-zA-Z0-9][a-zA-Z0-9._-]*$') { throw "Invalid release tag." }
        $assetName = if ([Environment]::Is64BitOperatingSystem) { "music.exe" } else { "music-windows-x86.exe" }
        $asset = if ($release) { $release.assets | Where-Object Name -EQ $assetName | Select-Object -First 1 } else { $null }
        if ($release -and !$asset) { throw "No $assetName in $tag. A manual source build needs Rust and MSVC and may use several GB." }
        $candidate = Join-Path $stage $assetName
        $baseUrl = "https://github.com/$repo/releases/download/$tag"
        try {
            Invoke-WebRequest -Uri "$baseUrl/$assetName" -OutFile $candidate -UseBasicParsing
        } catch {
            throw "No $assetName in $tag (or download failed). A manual source build needs Rust and MSVC and may use several GB."
        }
        $actual = Get-MusicHash $candidate
        $hasSums = $false
        $sums = Join-Path $stage "SHA256SUMS"
        if ($release) {
            if ($release.assets | Where-Object Name -EQ "SHA256SUMS") {
                Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS" -OutFile $sums -UseBasicParsing
                $hasSums = $true
            }
        } else {
            try {
                Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS" -OutFile $sums -UseBasicParsing
                $hasSums = $true
            } catch {
                $hasSums = $false
            }
        }
        if ($hasSums) {
            $checksumPattern = '^([a-fA-F0-9]{64})\s+\*?(?:\./)?' + [regex]::Escape($assetName) + '\s*$'
            $expected = @(Get-Content -LiteralPath $sums | ForEach-Object {
                if ($_ -match $checksumPattern) { $Matches[1] }
            })
            if ($expected.Count -ne 1 -or $expected[0] -ne $actual) {
                throw "SHA-256 mismatch or missing/duplicate checksum for $assetName."
            }
        } elseif ($asset -and $asset.digest -match '^sha256:([a-fA-F0-9]{64})$') {
            if ($Matches[1] -ne $actual) { throw "SHA-256 mismatch for $assetName." }
        } else {
            Write-Warning "$tag has no SHA256SUMS asset or SHA-256 metadata."
        }
        if (!(Test-MusicLaunch $candidate $tag)) {
            throw "The release binary could not launch. Check Windows architecture and the Visual C++ runtime."
        }

        $target = Join-Path $binDir "$CommandName.exe"
        if (Test-MusicConflict $CommandName) { throw "Command $CommandName became occupied. Choose another name." }
        $marker = "$target.music-cli.sha256"
        $markerItem = Get-Item -LiteralPath $marker -Force -ErrorAction SilentlyContinue
        if ($markerItem -and ($markerItem.PSIsContainer -or ($markerItem.Attributes -band [IO.FileAttributes]::ReparsePoint))) {
            throw "Installation metadata path is occupied: $marker"
        }
        $hashes = @($actual)
        if (Test-MusicOwned $target) { $hashes += Get-MusicHash $target }
        Set-Content -LiteralPath $marker -Value $hashes -Encoding Ascii
        if ([IO.File]::Exists($target)) {
            [IO.File]::Replace($candidate, $target, [NullString]::Value)
        } else {
            [IO.File]::Move($candidate, $target)
        }
        if (!(Test-MusicLaunch $target $tag)) { throw "Installed file could not launch: $target" }
    } finally {
        [Net.ServicePointManager]::SecurityProtocol = $previousTls
        Get-ChildItem -LiteralPath $stage -File -Force | Remove-Item -Force
        [IO.Directory]::Delete($stage)
    }

    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $userParts = @(Get-MusicPathParts $userPath $binDir)
    if ($userParts.Count -eq @($userPath -split ";" | Where-Object { $_ }).Count) {
        [Environment]::SetEnvironmentVariable("Path", (@($userParts) + $binDir) -join ";", "User")
    }
    $pathParts = @(Get-MusicPathParts $env:Path $binDir)
    if ($pathParts.Count -eq @($env:Path -split ";" | Where-Object { $_ }).Count) {
        $env:Path = (@($pathParts) + $binDir) -join ";"
    }
    Write-Host "Installed $tag at $target"
    $resolved = Get-Command $CommandName -ErrorAction SilentlyContinue
    if ($resolved -and $resolved.CommandType -eq "Application" -and $resolved.Path -eq $target) {
        Write-Host "Run: $CommandName. If you ran this from CMD or another shell, reopen it to pick up PATH."
    } else {
        Write-Host "Run now in PowerShell: & '$($target.Replace("'", "''"))'"
        Write-Host "Open a new terminal and run: $CommandName"
    }
}
