# turnout installer for Windows:
#   irm https://raw.githubusercontent.com/lacodda/turnout/main/tools/install.ps1 | iex
$ErrorActionPreference = "Stop"

$repo = "lacodda/turnout"

# Where the releases are: GitHub's page of them, unless
# $env:TURNOUT_RELEASES_URL names another - a mirror, or the test that serves
# a release from the machine it runs on.
$releases = if ($env:TURNOUT_RELEASES_URL) { $env:TURNOUT_RELEASES_URL } else { "https://github.com/$repo/releases" }

# The tag comes from the /releases/latest redirect rather than the REST API:
# unauthenticated API calls are capped at 60 per hour per IP, and an installer
# that fails because someone else on the same address ran it is no installer.
# $env:TURNOUT_VERSION pins a specific release.
$tag = $env:TURNOUT_VERSION
if (-not $tag) {
    $request = [Net.HttpWebRequest]::Create("$releases/latest")
    $request.AllowAutoRedirect = $false
    $request.UserAgent = "turnout-installer"
    try {
        $response = $request.GetResponse()
        $tag = ($response.Headers["Location"] -split "/")[-1]
        $response.Close()
    } catch {
        throw "Cannot resolve the latest release of ${repo}: $($_.Exception.Message)"
    }
}
if (-not $tag -or $tag -notmatch '^v\d') {
    throw "Cannot resolve the latest release of $repo - set `$env:TURNOUT_VERSION to a release tag (vX.Y.Z)"
}

$name = "turnout-$tag-x86_64-pc-windows-msvc"
$url = "$releases/download/$tag/$name.zip"
$dir = if ($env:TURNOUT_INSTALL_DIR) { $env:TURNOUT_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\turnout" }
$tmp = Join-Path ([IO.Path]::GetTempPath()) "turnout-install-$([guid]::NewGuid())"
New-Item -ItemType Directory -Force $tmp | Out-Null

$binary = Join-Path $dir "turnout.exe"
$alias = Join-Path $dir "tn.exe"
# Asked before anything moves: an alias of ours that steps aside below must
# not make another `tn` further down the PATH look like the one that answers.
$existing = Get-Command tn -ErrorAction SilentlyContinue
try {
    Write-Host "Downloading $url"
    # -UseBasicParsing: Windows PowerShell otherwise wants Internet Explorer's
    # engine, which Server Core and a fresh machine do not have.
    Invoke-WebRequest $url -OutFile (Join-Path $tmp "turnout.zip") -UseBasicParsing
    # Not Expand-Archive: Windows PowerShell 5.1 started from PowerShell 7
    # inherits PS7's module path, loads PS7's Archive module and dies in it.
    # The two-argument ExtractToDirectory exists on .NET Framework 4.5 and
    # .NET alike; $tmp is new, so there is nothing for it to overwrite.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::ExtractToDirectory((Join-Path $tmp "turnout.zip"), $tmp)
    New-Item -ItemType Directory -Force $dir | Out-Null
    # Started once before it takes the place of the one that is there: a
    # program that does not run on this machine changes nothing on it.
    $new = Join-Path $dir "turnout.new.exe"
    Copy-Item (Join-Path $tmp "$name\turnout.exe") $new -Force
    $starts = $false
    try {
        # Not with `&`: what Windows cannot load, PowerShell hands on to the
        # shell, which answers with a window and waits for a click.
        $start = New-Object Diagnostics.ProcessStartInfo $new, "--version"
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $run = [Diagnostics.Process]::Start($start)
        $run.StandardOutput.ReadToEnd() | Out-Null
        $run.WaitForExit()
        $starts = $run.ExitCode -eq 0
    } catch {
        Write-Host $_.Exception.Message
    }
    if (-not $starts) {
        Remove-Item $new -Force -ErrorAction SilentlyContinue
        throw "turnout $tag does not start on this system, so nothing was changed; build it here instead: cargo install turnout"
    }
    # A running turnout.exe cannot be overwritten or deleted, but it can be
    # renamed: the old one steps aside, so an update does not fail while a
    # gateway or a dev server runs. tn.exe is the same file under a second
    # name, and a process started as `tn` holds it just the same. What stepped
    # aside is deleted below, or by the next install once it no longer runs.
    foreach ($old in $binary, $alias) {
        if (Test-Path $old) {
            Move-Item $old "$old.old-$([guid]::NewGuid())" -Force
        }
    }
    Move-Item $new $binary -Force
} finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
# What stepped aside, and the copies updates left before the alias became a
# link. One that still runs stays until the next install.
Get-ChildItem $dir -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -match '^(turnout|tn)\.exe\.old' } |
    Remove-Item -Force -ErrorAction SilentlyContinue

# $env:TURNOUT_NO_PATH leaves the PATH alone: an install into a scratch
# directory - the release check that proves the installer works - must not
# add that directory to the user's PATH.
if (-not $env:TURNOUT_NO_PATH) {
# The user PATH is edited in the registry, not through the .NET environment
# API: that call rewrites the value as REG_SZ, and a PATH stored as REG_SZ no
# longer expands entries such as
# %JAVA_HOME%\bin - they turn into literal text and silently stop working.
# Reading the raw value keeps those entries as typed; writing it back as
# ExpandString keeps the type. A PATH that cannot be edited is not a failed
# install: the binary is in place, the user is told where.
try {
    $key = Get-Item "HKCU:\Environment"
    $raw = [string]$key.GetValue("Path", "", "DoNotExpandEnvironmentNames")
    $entries = @($raw -split ";" | Where-Object { $_ })
    $wanted = $dir.TrimEnd("\")
    $present = $entries | Where-Object { $_.TrimEnd("\") -ieq $wanted }
    if (-not $present) {
        $value = if ($entries.Count -gt 0) { ($entries + $wanted) -join ";" } else { $wanted }
        Set-ItemProperty -Path "HKCU:\Environment" -Name Path -Value $value -Type ExpandString
        # Tell running shells and Explorer that the environment changed, the
        # way the System Properties dialog does; without it only new logins see
        # the entry.
        if (-not ("TurnoutInstall.Env" -as [type])) {
            Add-Type -Namespace TurnoutInstall -Name Env -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll", SetLastError = true, CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern System.IntPtr SendMessageTimeout(System.IntPtr hWnd, uint Msg, System.UIntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out System.UIntPtr lpdwResult);
'@
        }
        $result = [System.UIntPtr]::Zero
        # HWND_BROADCAST = 0xffff, WM_SETTINGCHANGE = 0x1A, SMTO_ABORTIFHUNG = 0x2
        [TurnoutInstall.Env]::SendMessageTimeout([IntPtr]0xffff, 0x1A, [UIntPtr]::Zero, "Environment", 0x2, 5000, [ref]$result) | Out-Null
        Write-Host "Added $dir to your user PATH - open a new terminal to pick it up."
    }
} catch {
    Write-Host "Note: could not update the user PATH ($($_.Exception.Message)); add $dir to it yourself."
}
}
Write-Host "Installed turnout $tag to $binary"

# Short alias `tn` as a hard link, not a copy: a copy doubles the install for
# no new code and goes stale the moment self-update replaces the binary. A
# symlink would need elevation on Windows; a hard link does not, as long as
# both names are on one volume - and they are, since the alias lands beside the
# binary. Skipped when another `tn` already answers in PATH - unless the PATH
# is left alone, when this directory is not on it and competes with nothing;
# $env:TURNOUT_NO_ALIAS=1 opts out.
if (-not $env:TURNOUT_NO_ALIAS) {
    if ($env:TURNOUT_NO_PATH -or -not $existing -or $existing.Source -eq $alias) {
        try {
            New-Item -ItemType HardLink -Path $alias -Target $binary -ErrorAction Stop | Out-Null
            Write-Host "Alias tn -> turnout"
        } catch {
            # A different volume, or a filesystem without hard links: a copy
            # still works, it just has to be refreshed by the installer.
            Copy-Item $binary $alias -Force
            Write-Host "Alias tn -> turnout (copied - this filesystem has no hard links)"
        }
    } else {
        Write-Host "Note: 'tn' already resolves to $($existing.Source) - alias skipped."
    }
}
