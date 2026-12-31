//! A detached run on a Windows server.
//!
//! OpenSSH for Windows puts what a session runs into a job object, and ends
//! everything in it when the session goes. The job lets a process leave it,
//! though - `JOB_OBJECT_LIMIT_BREAKAWAY_OK`, in every release since 7.7 - to
//! one that is started so. That is what a run is: the server's own
//! `CreateProcess` with `CREATE_BREAKAWAY_FROM_JOB`, called from PowerShell,
//! as this account and with this session's environment. A launch through WMI,
//! the usual advice, would lose the environment, is refused to an ordinary
//! account that signs in over the network, and is what a hardened server
//! blocks first (ADR 0049).
//!
//! The process is a `cmd.exe` that runs the command in the server's shell,
//! with its output in the log and nothing on its standard input, then writes
//! the exit code beside it. What it runs travels in environment variables and
//! is expanded last (`!NAME!`), after `cmd.exe` has read its own line: the
//! command reaches its shell exactly as sshd would hand it over, whatever it
//! is quoted with.

use super::Run;
use crate::shell::{POWERSHELL_SCRIPT_CHARS, powershell, powershell_literal};

/// The run's files without their extension, in PowerShell.
fn base(run: &Run) -> String {
    format!("(Join-Path $env:USERPROFILE '.turnout\\runs\\{}')", run.id)
}

/// Prints a line in UTF-8, whatever code page the server's console has: an
/// error of a localized Windows is words the person has to read.
const SAY: &str = "function Say($t) { $b = [Text.Encoding]::UTF8.GetBytes($t + \"`n\"); $o = [Console]::OpenStandardOutput(); $o.Write($b, 0, $b.Length) }\n";

/// The command that starts `line` in the server's `cmd.exe`, apart from this
/// session, or `None` when it is too long to be carried there.
///
/// The redirections come before the command: after it, the blanks around them
/// would be read as the end of its last argument.
///
/// It answers with one word and what there is to say after it: `launched`;
/// `refused` - nothing was started, and running it another way would not help
/// (no home to keep the log in); or `attached` - this server does not let a
/// process leave the session, so the command has to be run in it.
pub fn launch_command(run: &Run, line: &str) -> Option<String> {
    let script = format!(
        r#"{SAY}$ErrorActionPreference = 'Stop'
$f = {base}
try {{
[void][IO.Directory]::CreateDirectory((Split-Path $f))
[IO.File]::WriteAllText("$f.log", '')
[IO.File]::WriteAllText("$f.pid", '')
}} catch {{ Say "refused $($_.Exception.GetBaseException().Message)"; exit 0 }}
try {{
$k = Add-Type -PassThru -Namespace Turnout -Name Kernel -MemberDefinition '[DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] public static extern bool CreateProcess(IntPtr app, System.Text.StringBuilder line, IntPtr p, IntPtr t, bool inherit, uint flags, IntPtr env, string dir, byte[] start, byte[] made);'
$env:PSModulePath = [Environment]::GetEnvironmentVariable('PSModulePath', 'Machine')
$env:TURNOUT_RUN = $f
$env:TURNOUT_RUN_SHELL = $env:ComSpec
$env:TURNOUT_RUN_ARGS = {args}
$word = [IntPtr]::Size
$start = New-Object byte[] 104
$start[0] = $(if ($word -eq 8) {{ 104 }} else {{ 68 }})
$made = New-Object byte[] 24
$c = '"' + $env:ComSpec + '" /d /v:on /c "> "!TURNOUT_RUN!.log" 2>&1 < nul "!TURNOUT_RUN_SHELL!" !TURNOUT_RUN_ARGS!& > "!TURNOUT_RUN!.part" echo !errorlevel!& move /y "!TURNOUT_RUN!.part" "!TURNOUT_RUN!.code" > nul"'
if (-not $k::CreateProcess(0, $c, 0, 0, $false, 0x09000000, 0, $env:USERPROFILE, $start, $made)) {{ throw [ComponentModel.Win32Exception][Runtime.InteropServices.Marshal]::GetLastWin32Error() }}
}} catch {{ Remove-Item "$f.*" -ErrorAction SilentlyContinue; Say "attached $($_.Exception.GetBaseException().Message)"; exit 0 }}
$id = [BitConverter]::ToInt32($made, 2 * $word)
try {{ [IO.File]::WriteAllText("$f.pid", "$id $((Get-Process -Id $id).StartTime.ToFileTimeUtc())") }} catch {{ }}
Say 'launched'
"#,
        base = base(run),
        args = powershell_literal(&format!("/s /c \"{line}\"")),
    );
    (script.chars().count() <= POWERSHELL_SCRIPT_CHARS).then(|| powershell(&script))
}

/// How long one poll waits on the server for something to say. Each poll
/// starts a PowerShell there: asked twice a second through a long build, they
/// would be a load of their own.
const POLL_TICKS: u32 = 20;

/// The command that reports on a run: `exit=N`, `running`, `gone` or `absent`
/// on the first line, then the log from byte `offset` on - as the poll of a
/// POSIX server does, in the same order and for the same reasons.
///
/// It answers at once when the run has ended, after a moment when there is new
/// output, and otherwise after four seconds. The process is the one whose
/// number *and* start time the launch kept: Windows gives a number away again
/// as soon as it is free. One whose start time may not be read counts as
/// there.
pub fn poll_command(run: &Run, offset: u64) -> String {
    powershell(&format!(
        r#"$f = {base}
function Alive {{
$p = @("$(Get-Content -LiteralPath "$f.pid")" -split ' ')
$q = $(if ($p[0]) {{ Get-Process -Id $p[0] }})
if (-not $q) {{ return $false }}
try {{ -not $p[1] -or $q.StartTime.ToFileTimeUtc() -eq [long]$p[1] }} catch {{ $true }}
}}
function Code {{ if (Test-Path -LiteralPath "$f.code") {{ 'exit=' + "$(Get-Content -LiteralPath "$f.code")".Trim() }} }}
$log = $null
for ($i = 0; ; $i++) {{
$s = Code; if ($s) {{ break }}
if (-not (Test-Path -LiteralPath "$f.log")) {{ $s = 'absent'; break }}
if (-not (Alive)) {{ $s = Code; if (-not $s) {{ $s = 'gone' }}; break }}
if (-not $log) {{ $log = [IO.File]::Open("$f.log", 'Open', 'Read', 'ReadWrite, Delete') }}
if ($i -ge {POLL_TICKS} -or ($i -ge 2 -and $log.Length -gt {offset})) {{ $s = 'running'; break }}
Start-Sleep -Milliseconds 200
}}
$o = [Console]::OpenStandardOutput()
$b = [Text.Encoding]::ASCII.GetBytes("$s`n"); $o.Write($b, 0, $b.Length)
if (-not $log) {{ $log = [IO.File]::Open("$f.log", 'Open', 'Read', 'ReadWrite, Delete') }}
if ($log) {{ [void]$log.Seek({offset}, 'Begin'); $log.CopyTo($o) }}
"#,
        base = base(run),
    ))
}

/// The command that removes a finished run's files.
pub fn forget_command(run: &Run) -> String {
    format!("(del /f /q \"%USERPROFILE%\\.turnout\\runs\\{}.*\" >nul 2>&1 & (call ))", run.id)
}

/// The log, as a person types it.
pub fn log(run: &Run) -> String {
    format!("%USERPROFILE%\\.turnout\\runs\\{}.log", run.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cmd.exe` cuts a line off at 8191 characters, and what does not fit is
    /// run in the session rather than sent in half.
    #[test]
    fn the_launch_fits_the_line_cmd_reads_or_is_not_sent() {
        let run = Run {
            id: "20261231-235959-4294967295-4294967295".into(),
        };
        let dir = r#"cd /d "D:\Sites\a customer's portal\public" && "#;
        let longest = (0..3000)
            .rev()
            .find(|extra| launch_command(&run, &format!("{dir}{}", "x".repeat(*extra))).is_some())
            .expect("an ordinary command fits");
        assert!(longest >= 750, "only {longest} characters are left for a command");
        let line = launch_command(&run, &format!("{dir}{}", "x".repeat(longest))).unwrap();
        assert!(line.len() < 8_100, "{} characters", line.len());
        assert!(poll_command(&run, u64::MAX).len() < 8_100);
    }
}
