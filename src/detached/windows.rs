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
use crate::shell::{Dialect, POWERSHELL_SCRIPT_CHARS, SERVER_SHELL, powershell, powershell_in, powershell_literal};

/// The run's files without their extension, in PowerShell.
fn base(run: &Run) -> String {
    format!("(Join-Path $env:USERPROFILE '.turnout\\runs\\{}')", run.id)
}

/// Prints a line in UTF-8, whatever code page the server's console has: an
/// error of a localized Windows is words the person has to read.
const SAY: &str = "function Say($t) { $b = [Text.Encoding]::UTF8.GetBytes($t + \"`n\"); $o = [Console]::OpenStandardOutput(); $o.Write($b, 0, $b.Length) }\n";

/// The command that starts `command` in `dir` in the server's shell, apart
/// from this session, or `None` when it is too long to be carried there.
///
/// The redirections come before the command: after it, the blanks around them
/// would be read as the end of its last argument.
///
/// It answers with one word and what there is to say after it: `launched`;
/// `refused` - nothing was started, and running it another way would not help
/// (no home to keep the log in); or `attached` - this server does not let a
/// process leave the session, so the command has to be run in it.
pub fn launch_command(run: &Run, dialect: Dialect, dir: &str, command: &str) -> Option<String> {
    let shell = if dialect == Dialect::PowerShell {
        // The script waits in a variable of its own: PowerShell's command
        // line would need its quotes escaped, and a variable needs nothing.
        format!(
            "$env:TURNOUT_RUN_SHELL = $env:{SERVER_SHELL}\n$env:TURNOUT_RUN_ARGS = '-c \"iex $env:TURNOUT_RUN_COMMAND\"'\n$env:TURNOUT_RUN_COMMAND = {}",
            powershell_literal(&powershell_in(dir, command))
        )
    } else {
        format!(
            "$env:TURNOUT_RUN_SHELL = $env:ComSpec\n$env:TURNOUT_RUN_ARGS = {}",
            powershell_literal(&format!("/s /c \"{}\"", dialect.run_in(dir, command)))
        )
    };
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
{shell}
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
/// there. How long the server has been up is the performance counter's word,
/// which starts from nothing with the system and runs on while it sleeps.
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
if ('gone', 'absent' -contains $s) {{ $s += ' ' + [math]::Floor([Diagnostics.Stopwatch]::GetTimestamp() / [Diagnostics.Stopwatch]::Frequency) }}
$b = [Text.Encoding]::ASCII.GetBytes("$s`n"); $o.Write($b, 0, $b.Length)
if (-not $log) {{ $log = [IO.File]::Open("$f.log", 'Open', 'Read', 'ReadWrite, Delete') }}
if ($log) {{ [void]$log.Seek({offset}, 'Begin'); $log.CopyTo($o) }}
"#,
        base = base(run),
    ))
}

/// The command that removes a finished run's files, and those of runs nobody
/// came back for: whose log was last written to before yesterday.
pub fn forget_command(run: &Run) -> String {
    let runs = "%USERPROFILE%\\.turnout\\runs";
    format!(
        "(del /f /q \"{runs}\\{}.*\" >nul 2>&1 & forfiles /p \"{runs}\" /m *.log /d -2 /c \"cmd /c del /f /q @fname.*\" >nul 2>&1 & (call ))",
        run.id
    )
}

/// The log, as a person types it.
pub fn log(run: &Run, dialect: Dialect) -> String {
    let home = if dialect == Dialect::PowerShell {
        "$env:USERPROFILE"
    } else {
        "%USERPROFILE%"
    };
    format!("{home}\\.turnout\\runs\\{}.log", run.id)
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
        let dir = r"D:\Sites\a customer's portal\public";
        for (dialect, least) in [(Dialect::Windows, 750), (Dialect::PowerShell, 550)] {
            let longest = (0..3000)
                .rev()
                .find(|chars| launch_command(&run, dialect, dir, &"x".repeat(*chars)).is_some())
                .expect("an ordinary command fits");
            assert!(longest >= least, "{dialect}: only {longest} characters are left for a command");
            let line = launch_command(&run, dialect, dir, &"x".repeat(longest)).unwrap();
            assert!(line.len() < 8_100, "{dialect}: {} characters", line.len());
        }
        assert!(poll_command(&run, u64::MAX).len() < 8_100);
    }
}
