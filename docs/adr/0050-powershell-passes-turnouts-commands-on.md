# ADR 0050: PowerShell passes turnout's commands on, and reads the user's

- Status: accepted
- Date: 2026-12-31

## Context

OpenSSH on Windows answers with `cmd.exe` unless an administrator sets `DefaultShell`. Up to v1.9 turnout refused a server that had been given PowerShell: every command it sends is phrased for `sh` or `cmd.exe`, and PowerShell would make something else of `mkdir`, `del` and the quotes around a path.

A third phrasing beside those two is the obvious way out. It would be a second set of Windows commands to keep equal to the first: some thirty of them, and in two versions of the language, since Windows PowerShell 5.1 has no `&&` and PowerShell 7 quotes differently.

## Decision

**turnout's own commands stay `cmd.exe`'s, and PowerShell passes them on.** A session to such a server wraps each command in one line that starts `cmd.exe` through .NET with the command as its raw argument. Its output goes to the session's own handles, so an archive or a hash comes back byte for byte; its exit code becomes PowerShell's. The line is base64 inside single quotes: the releases of sshd in the field differ in how they escape a double quote for PowerShell, and there is none.

The profile of the account runs before the command and may print. The line prints a mark first, and what comes before the mark is dropped.

sshd reaches its SFTP server through the same shell, and there the profile's words come in front of the protocol - on any server, a `.bashrc` that echoes does it too. The stream is read from its first zero byte: the server's first packet is its version, the length in front of it begins with one, and text has none.

**What a person wrote for the server is run by the server's shell**: a restart, a health command, what `exec` is given. That is the rule everywhere else - a restart is written for the shell that answers - and an administrator who chose PowerShell means to write PowerShell. It is run by the very shell that answered, by its path, so Windows PowerShell and PowerShell 7 need not be told apart. Two lines after it pass on the exit code of the program it ended on, where PowerShell would say 1.

**The answer is remembered under a key of its own**, `powershell`, and `shell` is left out. A release before v1.10 knows two words for `shell` and refuses the whole `servers.json` over a third, and a gateway started before an update goes on reading that file. It passes over a key it does not know, asks the server, and refuses it as it did.

**`doctor --server` always asks for the shell**, and has PowerShell parse the restart. A stand that was moved to PowerShell keeps restarts written for `cmd.exe`, and the deploy is the wrong place to find out.

## Consequences

- Each of turnout's commands costs such a server the start of a PowerShell, about a third of a second.
- PowerShell in constrained language mode calls no .NET, and such a server cannot be worked with; its own message says so.
- The end-to-end run (ADR 0029) goes three times: `cmd.exe`, Windows PowerShell, PowerShell 7 - the last two with a profile that prints.
