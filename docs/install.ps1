# remuda installer for Windows — also the upgrader. `remuda upgrade` re-runs
# this exact script, so there is one download-and-verify path rather than two.
# remuda-install-components-v1
#
#   $env:REMUDA_CHANNEL='nightly'; $env:REMUDA_INSTALL_BUTLER='1'; irm https://warmblood-kr.github.io/remuda/install.ps1 | iex
#
#   $env:REMUDA_CHANNEL     stable|nightly  default: the channel already installed, else stable
#   $env:REMUDA_INSTALL_COMPONENT          cli|daemon|all, default: all
#   $env:REMUDA_INSTALL_DIR <dir>           default: %LOCALAPPDATA%\Programs\remuda\bin
#   $env:REMUDA_INSTALL_BUTLER=1            also install warmblood-kr/remuda-butler with all
#   $env:REMUDA_NO_MODIFY_PATH=1            leave PATH alone; say so if the install dir is not on it
#
# This mirrors docs/install.sh: resolve the channel version first, then verify
# its checksum before installing the binary.

$ErrorActionPreference = 'Stop'

$Repo  = 'warmblood-kr/remuda'
$Index = 'https://warmblood-kr.github.io/remuda/latest.json'

# Not `exit`: piped to iex, this script IS the user's session, and exit closes
# their window with the message in it. An uncaught throw stops the script,
# leaves the error on screen, and still exits 1 when run as a file - which is
# how `remuda upgrade` runs it.
function Die($message) {
    throw "install.ps1: $message"
}

$component = if ($env:REMUDA_INSTALL_COMPONENT) { $env:REMUDA_INSTALL_COMPONENT } else { 'all' }
if ($component -cnotin 'cli', 'daemon', 'all') {
    Die "unknown install component '$component' - cli, daemon or all"
}
if ($component -ne 'all' -and $env:REMUDA_INSTALL_BUTLER -eq '1') {
    Die 'REMUDA_INSTALL_BUTLER requires the all component'
}

function File-Sha256($path) {
    $stream = [IO.File]::OpenRead($path)
    $hash = [Security.Cryptography.SHA256]::Create()
    try {
        return [BitConverter]::ToString($hash.ComputeHash($stream)) -replace '-', ''
    } finally {
        $stream.Dispose()
        $hash.Dispose()
    }
}

# `-UseBasicParsing` for Windows PowerShell 5.1, which is what a fresh machine
# has. With $ErrorActionPreference = 'Stop' a 404 raises rather than writing an
# error page to the output file — the shell script's `curl | sh` bug, avoided.
function TryFetch($url, $outFile) {
    try {
        if ($env:REMUDA_STAGE_DAEMON -ceq '1') {
            Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $outFile -TimeoutSec 120
        } else {
            Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $outFile
        }
        return $true
    } catch {
        return $false
    }
}

function Fetch($url, $outFile) {
    if (-not (TryFetch $url $outFile)) {
        Die "cannot download $url"
    }
}

# Per-user app data, where the remuda binary itself looks for the channel file
# (dist.rs): XDG_DATA_HOME, else %LOCALAPPDATA%, else <profile>\AppData\Local.
$profileDir = if ($env:USERPROFILE) { $env:USERPROFILE } else { $HOME }
$localAppData = if ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { Join-Path $profileDir 'AppData\Local' }
$dataDir = if ($env:XDG_DATA_HOME) { $env:XDG_DATA_HOME } else { $localAppData }
$dataDir = Join-Path $dataDir 'remuda'
$cliChannelFile = Join-Path $dataDir 'channel'
$daemonChannelFile = Join-Path $dataDir 'daemon-channel'
$channelFile = if ($component -eq 'daemon') { $daemonChannelFile } else { $cliChannelFile }

$channel = $env:REMUDA_CHANNEL
if (-not $channel) {
    foreach ($file in $channelFile, $cliChannelFile) {
        if (Test-Path -LiteralPath $file -PathType Leaf) {
            $raw = Get-Content -Raw -LiteralPath $file
            if ($raw) { $channel = $raw.Trim() }
            if ($channel) { break }
        }
    }
}
if (-not $channel) { $channel = 'stable' }
if ($channel -ne 'stable' -and $channel -ne 'nightly') {
    Die "unknown channel '$channel' - stable or nightly"
}

# The triples here must match the release workflow's build matrix exactly, or a
# platform this script offers has no asset to download. `scripts/check-install.py`
# fails the build when they drift.
$targets = @{
    'AMD64' = 'x86_64-pc-windows-msvc'
}
# Not [RuntimeInformation]::OSArchitecture: in an interactive session,
# PowerShell can bind that type name to PSReadLine's own same-named shadow
# class instead of the real .NET type — a silent $null member read, then this
# exact "cannot call a method on a null-valued expression" from .ToString().
# PROCESSOR_ARCHITEW6432 carries the true OS architecture when the process is
# 32-bit under WOW64; PROCESSOR_ARCHITECTURE otherwise.
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
$target = $targets[$arch]
if (-not $target) {
    Die "no prebuilt binary for Windows/$arch - build from source: cargo install --git https://github.com/$Repo"
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("remuda-install-" + [guid]::NewGuid())
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
try {
    $pinned = $env:REMUDA_INSTALL_VERSION
    $stage = $env:REMUDA_STAGE_DAEMON
    if ($stage -or $pinned) {
        if ($stage -cne '1' -or $component -cne 'daemon' -or -not $pinned) {
            Die 'an exact release requires daemon preparation'
        }
        if (($channel -eq 'nightly') -ne ($pinned -cmatch '-nightly\.')) {
            Die "specified release does not belong to $channel"
        }
    }
    $version = $pinned
    if (-not $version) {
        $indexFile = Join-Path $tmp 'latest.json'
        Fetch $Index $indexFile
        $version = (Get-Content -Raw $indexFile | ConvertFrom-Json).$channel
    }
    # "0.0.0" is a placeholder, not a version: the field being present ('0.0.0'
    # is truthy) is not the same question as whether it names a real release.
    if (-not $version -or $version -eq '0.0.0') {
        if ($channel -eq 'stable') {
            Die "no stable version published at $Index - install nightly instead: `$env:REMUDA_CHANNEL='nightly'; irm https://warmblood-kr.github.io/remuda/install.ps1 | iex"
        }
        Die "no '$channel' version published at $Index"
    }

    if ($version -isnot [string] -or $version -cnotmatch '^[0-9]+\.[0-9]+\.[0-9]+(-nightly\.[0-9]{14}\.[0-9a-f]{7})?$') {
        Die "invalid '$channel' version in $Index"
    }
    $tag = if ($channel -eq 'stable') { "node-v$version" } else { $version }
    $base = "https://github.com/$Repo/releases/download/$tag"

    $manifestPath = Join-Path $tmp 'SHA256SUMS'
    if (TryFetch "$base/SHA256SUMS" $manifestPath) {
        $asset = "remuda-$version-$target.tar.gz"
    } elseif ($pinned) {
        Die "cannot fetch checksums for the exact release $pinned"
    } elseif ($channel -eq 'nightly') {
        # Migration bridge for indexes published before nightly releases became
        # immutable version tags. New indexes resolve above; old ones keep
        # working through the rolling compatibility alias.
        $tag = 'nightly'
        $base = "https://github.com/$Repo/releases/download/$tag"
        Fetch "$base/SHA256SUMS" $manifestPath
        $asset = $null
        foreach ($line in Get-Content $manifestPath) {
            $fields = $line -split '\s+', 2
            if ($fields.Count -lt 2) { continue }
            $name = $fields[1].Trim() -replace '^\./', ''
            if ($name -match "^remuda-.*-$target\.tar\.gz$") { $asset = $name; break }
        }
        if (-not $asset) { Die "no nightly build published for $target" }
        $version = $asset -replace "^remuda-(.*)-$target\.tar\.gz$", '$1'
    } else {
        # Retain access to stable releases published under the original tags.
        $base = "https://github.com/$Repo/releases/download/v$version"
        Fetch "$base/SHA256SUMS" $manifestPath
        $asset = "remuda-$version-$target.tar.gz"
    }

    if ($env:REMUDA_UPDATE_PROGRESS -eq '1') { [Console]::Error.WriteLine('remuda-update-v1 download 0 ?') }
    Write-Host "install.ps1: fetching remuda $version ($channel, $target)"
    Fetch "$base/$asset" (Join-Path $tmp $asset)

    if ($env:REMUDA_UPDATE_PROGRESS -eq '1') { [Console]::Error.WriteLine('remuda-update-v1 verifying') }

    # Exact string equality on the filename, not a regex match: the asset name
    # is full of dots, and `sha256sum ./*` writes a `./` prefix that a naive
    # pattern misses entirely - which is how this line was found, by installing
    # for real.
    $expected = $null
    foreach ($line in Get-Content (Join-Path $tmp 'SHA256SUMS')) {
        $fields = $line -split '\s+', 2
        if ($fields.Count -lt 2) { continue }
        $name = $fields[1].Trim() -replace '^\./', ''
        if ($name -eq $asset) { $expected = $fields[0].Trim() }
    }
    if (-not $expected) { Die "$asset is not listed in SHA256SUMS" }

    # Not Get-FileHash: Windows PowerShell started underneath PowerShell 7 -
    # `remuda upgrade` typed into pwsh - does not find it. .NET is always there.
    $actual = File-Sha256 (Join-Path $tmp $asset)
    if ($actual -ine $expected) {
        Die "checksum mismatch on $asset - refusing to install"
    }

    if ($env:REMUDA_UPDATE_PROGRESS -eq '1') { [Console]::Error.WriteLine('remuda-update-v1 installing') }

    # `tar` has shipped in Windows since 1803, so there is no extra dependency
    # here and one asset shape serves every platform.
    try {
        tar -xzf (Join-Path $tmp $asset) -C $tmp
    } catch {
        Die "cannot unpack $asset - $($_.Exception.Message)"
    }
    if ($LASTEXITCODE -ne 0) { Die "cannot unpack $asset" }
    $unpacked = Join-Path $tmp 'remuda.exe'
    if ($component -ne 'daemon' -and -not (Test-Path -LiteralPath $unpacked -PathType Leaf)) {
        Die "$asset does not contain remuda.exe"
    }
    $hostFile = Join-Path $tmp 'remuda-session-host.exe'
    $daemonFile = Join-Path $tmp 'remuda-daemon.exe'
    $hasDaemon = Test-Path -LiteralPath $daemonFile
    if ($hasDaemon) {
        foreach ($file in $daemonFile, $hostFile) {
            if (-not (Test-Path -LiteralPath $file -PathType Leaf) -or
                ((Get-Item -Force -LiteralPath $file).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                Die "$asset does not contain a valid daemon and session host pair"
            }
        }
        if ($component -ne 'cli') {
            $hostBuild = @(& $hostFile version) -join "`n"
            if ($LASTEXITCODE -ne 0 -or $hostBuild.Length -gt 200 -or
                $hostBuild -cnotmatch ('^' + [regex]::Escape($version) + '\+[A-Za-z0-9._+-]+$')) {
                Die 'session host build does not match release version'
            }
            $daemonBuild = @(& $daemonFile --version) -join "`n"
            if ($LASTEXITCODE -ne 0 -or $daemonBuild -cne "remuda $hostBuild") {
                Die 'daemon does not match session host build'
            }
        }
    } elseif ($component -ne 'all') {
        Die "$asset predates separate CLI and daemon installation"
    }

    if ($stage -ceq '1') {
        $destination = $env:REMUDA_INSTALL_DIR
        if (-not $destination -or -not [IO.Path]::IsPathRooted($destination) -or
            -not (Test-Path -LiteralPath $destination -PathType Container) -or
            ((Get-Item -Force -LiteralPath $destination).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            @(Get-ChildItem -Force -LiteralPath $destination).Count -ne 0) {
            Die 'candidate directory must be an absolute, empty directory'
        }
        if (-not (Test-Path -LiteralPath $unpacked -PathType Leaf) -or
            ((Get-Item -Force -LiteralPath $unpacked).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            Die 'candidate is missing its companion CLI'
        }
        $cliBuild = @(& $unpacked --version) -join "`n"
        if ($LASTEXITCODE -ne 0 -or $cliBuild -cne "remuda $hostBuild") {
            Die 'candidate CLI does not match daemon build'
        }
        Copy-Item -LiteralPath $unpacked, $daemonFile, $hostFile -Destination $destination
        [IO.File]::WriteAllText((Join-Path $destination 'SHA256'), $actual.ToLowerInvariant())
        return
    }

    $installDir = if ($env:REMUDA_INSTALL_DIR) { $env:REMUDA_INSTALL_DIR } else { Join-Path $localAppData 'Programs\remuda\bin' }
    if ($component -eq 'all' -and -not $hasDaemon -and
        (Test-Path -LiteralPath (Join-Path $installDir 'remuda-daemon.exe'))) {
        Die 'this release predates the installed dedicated daemon; select a release with a daemon and session host pair'
    }
    New-Item -ItemType Directory -Force -Path $installDir, $dataDir | Out-Null
    # Absolute, because it is about to be written to PATH, where a relative
    # entry means a different directory in every shell.
    $installDir = (Get-Item -Force -LiteralPath $installDir).FullName
    $installed = Join-Path $installDir 'remuda.exe'
    $marker = Join-Path $installDir '.remuda-cli-only'
    if ($component -ne 'daemon' -and (Test-Path -LiteralPath $marker)) {
        if (-not (Test-Path -LiteralPath $marker -PathType Leaf) -or
            ((Get-Item -Force -LiteralPath $marker).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            Die "invalid CLI-only marker: $marker"
        }
    }

    # Keep each Browser GUI beside its build ID so running windows and CLI
    # rollback keep their matching binary. Older releases have no GUI payload.
    $gui = Join-Path $tmp 'remuda-gui.exe'
    $guiIdFile = Join-Path $tmp 'remuda-gui.build'
    if ($component -eq 'all' -and ((Test-Path -LiteralPath $gui) -or (Test-Path -LiteralPath $guiIdFile))) {
        foreach ($path in @($gui, $guiIdFile)) {
            if (!(Test-Path -LiteralPath $path -PathType Leaf) -or
                ((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                Die "invalid GUI archive member: $path"
            }
        }
        if ((Get-Item -LiteralPath $guiIdFile).Length -gt 201) { Die 'invalid GUI build identifier' }
        $guiBuild = [IO.File]::ReadAllText($guiIdFile).TrimEnd([char[]]"`r`n")
        if ($guiBuild.Length -gt 200 -or
            $guiBuild -cnotmatch ('^' + [regex]::Escape($version) + '\+[A-Za-z0-9._+-]+$')) {
            Die 'GUI build does not match release version'
        }
        $guiSlot = $installDir
        foreach ($slotPart in @('.remuda-gui', 'builds', "build-$guiBuild")) {
            $guiSlot = Join-Path $guiSlot $slotPart
            [IO.Directory]::CreateDirectory($guiSlot) | Out-Null
            if ((Get-Item -LiteralPath $guiSlot -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
                Die "invalid managed GUI directory: $guiSlot"
            }
        }
        $slotGui = Join-Path $guiSlot 'remuda-gui.exe'
        $stagedGui = Join-Path $guiSlot ('.incoming-' + [guid]::NewGuid())
        try {
            [IO.File]::Copy($gui, $stagedGui)
            try { [IO.File]::Move($stagedGui, $slotGui) } catch [IO.IOException] {
                if (!(Test-Path -LiteralPath $slotGui -PathType Leaf)) { throw }
            }
            if (((Get-Item -LiteralPath $slotGui -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
                (File-Sha256 $slotGui) -cne (File-Sha256 $gui)) {
                Die "managed GUI build collision: $slotGui"
            }
        } finally {
            [IO.File]::Delete($stagedGui)
        }
        Write-Host "install.ps1: Browser GUI -> $slotGui"
    }

    $nodeBins = @('remuda-session-host.exe')
    if ($hasDaemon) { $nodeBins += 'remuda-daemon.exe' }
    $bins = switch ($component) {
        'cli' { 'remuda.exe' }
        'daemon' { $nodeBins }
        'all' { $nodeBins + 'remuda.exe' }
    }

    if ($hasDaemon -and $component -ne 'daemon' -and
        (Test-Path -LiteralPath $installed -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $installDir '.remuda-gui\builds') -PathType Container)) {
        & $unpacked _retain-browser $installed
        if ($LASTEXITCODE -ne 0) { Die 'cannot retain the installed Browser' }
    }

    # Keep the prior binaries in the selected component for rollback.
    foreach ($bin in $bins) {
        $current = Join-Path $installDir $bin
        if (Test-Path -LiteralPath $current) {
            Copy-Item -Force -LiteralPath $current -Destination "$current.prev"
        } elseif ($component -eq 'all' -and (Test-Path -LiteralPath $installed)) {
            Remove-Item -Force -ErrorAction SilentlyContinue -LiteralPath "$current.prev"
        }
    }

    if ($component -eq 'cli') {
        $markerStage = Join-Path $installDir (".remuda-cli-only.incoming-" + [guid]::NewGuid())
        Set-Content -LiteralPath $markerStage -Value 'cli' -NoNewline
        Move-Item -Force -LiteralPath $markerStage -Destination $marker
    }
    # Windows refuses to overwrite a RUNNING executable but allows renaming it,
    # which is this platform's version of install.sh's land-by-rename: `remuda
    # upgrade` runs this while that very binary is executing. The host lands
    # first, so a new daemon never starts beside an old host.
    foreach ($bin in $bins) {
        $source = Join-Path $tmp $bin
        $target = Join-Path $installDir $bin
        $retired = Join-Path $installDir (".$bin.old-" + [guid]::NewGuid())
        if (Test-Path -LiteralPath $target) {
            Move-Item -Force -LiteralPath $target -Destination $retired
        }
        if (Test-Path -LiteralPath $source -PathType Leaf) {
            try {
                Move-Item -Force -LiteralPath $source -Destination $target
            } catch {
                if (Test-Path -LiteralPath $retired) {
                    Move-Item -Force -LiteralPath $retired -Destination $target
                }
                Die "cannot place $bin in $installDir - $($_.Exception.Message)"
            }
        }
        Get-ChildItem -Path $installDir -Filter ".$bin.old-*" -Force -ErrorAction SilentlyContinue |
            Remove-Item -Force -ErrorAction SilentlyContinue
    }

    if ($component -eq 'all') {
        if (Test-Path -LiteralPath $marker) { Remove-Item -Force -LiteralPath $marker }
        if ($hasDaemon) { Set-Content -LiteralPath $daemonChannelFile -Value $channel -NoNewline }
    }
    Set-Content -LiteralPath $channelFile -Value $channel -NoNewline

    if ($component -eq 'daemon') {
        Write-Host "install.ps1: remuda daemon $version -> $(Join-Path $installDir 'remuda-daemon.exe') ($channel channel)"
        return
    }
    Write-Host "install.ps1: remuda $version -> $installed ($channel channel)"
    # Nothing on a stock Windows has %LOCALAPPDATA%\Programs\remuda\bin on PATH, and a hint to add it
    # is one more step between the one-liner and `remuda` being a command. So
    # persist it for the user, and add it to this session for the next step.
    # The session's PATH is not asked whether to persist: a launcher can put
    # the dir there for one shell only. REMUDA_NO_MODIFY_PATH opts out, and
    # `remuda upgrade` runs this too - set it for the user to opt out for good.
    $onPath = ($env:PATH -split ';') -contains $installDir
    if ($env:REMUDA_NO_MODIFY_PATH) {
        if (-not $onPath) {
            Write-Host "install.ps1: $installDir is not on your PATH - add it, or run this again without REMUDA_NO_MODIFY_PATH to have it added"
        }
    } else {
        # Read from the registry unexpanded and written back as the kind it
        # was, so the user's own entries survive as-is; only the User PATH is
        # touched.
        $envKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
        $userPath = $envKey.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        $pathKind = if ($envKey.GetValueNames() -contains 'Path') { $envKey.GetValueKind('Path') } else { 'ExpandString' }
        if (($userPath -split ';') -notcontains $installDir) {
            $newUserPath = if ($userPath) { $userPath.TrimEnd(';') + ';' + $installDir } else { $installDir }
            $envKey.SetValue('Path', $newUserPath, $pathKind)
            # A registry write alone reaches nobody. Explorer re-reads the
            # environment on WM_SETTINGCHANGE, which .NET broadcasts when it
            # sets a User variable - so set and clear a throwaway one.
            $nudge = 'REMUDA_PATH_' + [guid]::NewGuid().ToString('N')
            [Environment]::SetEnvironmentVariable($nudge, '1', 'User')
            [Environment]::SetEnvironmentVariable($nudge, [NullString]::Value, 'User')
            Write-Host "install.ps1: added $installDir to your user PATH - a terminal app that is already open may need a restart to see it"
        }
        $envKey.Close()
        if (-not $onPath) { $env:PATH = $env:PATH.TrimEnd(';') + ';' + $installDir }
    }

    if ($env:REMUDA_INSTALL_BUTLER -eq '1') {
        # `remuda mod install` clones with git, and a stock Windows has none.
        # Remuda itself is installed by now, so say what is missing and how to
        # finish, rather than fail the install on git's behalf.
        # git.exe as an application, because that is all `remuda` will look
        # for: a `git` function, alias or .cmd shim would not help it.
        if (-not (Get-Command git.exe -CommandType Application -ErrorAction SilentlyContinue)) {
            Write-Host 'install.ps1: the Butler mod needs git, which is not installed - install it (winget install --id Git.Git -e, or https://git-scm.com/download/win), open a new PowerShell, then: remuda mod install warmblood-kr/remuda-butler --force'
        } else {
            & $installed mod install warmblood-kr/remuda-butler --force
            if ($LASTEXITCODE -ne 0) { Die 'could not install the Butler mod (Next: remuda mod install warmblood-kr/remuda-butler --force)' }
            Write-Output 'Next: remuda butler doctor'
        }
    }
} finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmp
}
