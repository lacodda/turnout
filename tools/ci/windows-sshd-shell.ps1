# Gives the sshd windows-sshd.ps1 stood up a PowerShell to answer with, the way
# an administrator does it: DefaultShell in the registry. With a profile that
# has something to say, as a real server's may.
#
# CI only, as windows-sshd.ps1 is.

param([Parameter(Mandatory)][string]$Shell)

$ErrorActionPreference = 'Stop'

if (-not $env:GITHUB_ENV) {
    throw 'windows-sshd-shell.ps1 changes the shell of a throwaway CI runner and refuses to run anywhere else'
}

$path = (Get-Command $Shell).Source
New-ItemProperty -Path 'HKLM:\SOFTWARE\OpenSSH' -Name DefaultShell -Value $path -PropertyType String -Force | Out-Null
# Of every account, and not of a host: read before every command.
[IO.File]::WriteAllText((Join-Path (Split-Path $path) 'profile.ps1'), "'Welcome to this server'`n")
Restart-Service sshd
[IO.File]::AppendAllText($env:GITHUB_ENV, "TURNOUT_E2E_SHELL=powershell`n")
Write-Host "sshd answers with $path"
