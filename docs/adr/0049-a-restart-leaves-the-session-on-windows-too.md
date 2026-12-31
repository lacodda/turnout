# ADR 0049: A restart leaves the session on Windows too

- Status: accepted
- Date: 2026-12-31

## Context

ADR 0025 lets a restart outlive the connection on a POSIX server and left Windows attached: OpenSSH for Windows puts what a session runs into a job object that is ended with the session, and the known way out is to have WMI create the process.

WMI has a price. The process it makes gets the account's default environment, not the session's. An ordinary account that signed in over the network may not call it without a grant. And "a process created by WMI" is one of the first things a hardened server blocks, because it is how break-ins move between machines.

The source of OpenSSH for Windows says something else: since 7.7, the version Windows Server 2019 came with, the job is made with `JOB_OBJECT_LIMIT_BREAKAWAY_OK`. A process may leave it, if it is created with `CREATE_BREAKAWAY_FROM_JOB`.

## Decision

**The restart is created with `CREATE_BREAKAWAY_FROM_JOB`**, by a short PowerShell script in the session: the same account, the same token, the same environment, no service in between. No shell of Windows has a word for the flag, so the script declares `CreateProcess` and calls it.

What is created is a `cmd.exe` that runs the command in the server's shell and then writes its exit code to `ID.code`, by way of `ID.part` and a rename; output goes to `ID.log`, both under `%USERPROFILE%\.turnout\runs`. The command reaches it in an environment variable, expanded last, after `cmd.exe` has read its own line: nothing in it has to be quoted once more.

`ID.pid` keeps the process's number and its start time. Windows gives a number away again at once, so a number alone would mistake another program for the run.

**A poll waits on the server**, up to four seconds, for the end or for new output. Every poll starts a PowerShell there; twice a second through a long build they would be a load of their own.

**A server that refuses runs the command in the session**, as before, and the person is told that the connection has to hold: no PowerShell, a policy that lets it run no scripts, a job that lets nothing go. Refusing the deploy over it would take away what worked.

## Consequences

- The proof is a real sshd in CI: the restart is cut off by the network and by the end of turnout itself, for an administrator and for an ordinary account.
- `TURNOUT_RUN`, `TURNOUT_RUN_SHELL` and `TURNOUT_RUN_ARGS` are in the environment of the restart on Windows.
- A command longer than about eight hundred characters does not fit the script `cmd.exe` can carry, and runs in the session.
