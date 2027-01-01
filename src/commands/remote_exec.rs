use anyhow::{Result, bail};

use crate::shell::Dialect;
use crate::{model, remote};

/// Run one command on a server, in its deploy directory when the name is a
/// target, streaming the output and exiting with the remote code.
pub fn run(name: Option<String>, credential: Option<String>, dir: Option<String>, command: Vec<String>) -> Result<()> {
    // Git Bash hands over `/srv/app` as a path of this machine's: as a folder
    // to run in it is refused like one being added, and `//srv/app`, which it
    // leaves alone, is `/srv/app`.
    let dir = match dir {
        Some(dir) => {
            model::refuse_rewritten(&dir)?;
            Some(model::normalize_remote_path(&dir))
        }
        None => None,
    };
    let rewritten = model::rewritten_in_command(&command).map(|(became, typed)| (became.to_string(), typed));
    let host = remote::resolve_host(name, credential)?;
    let command = command.join(" ");
    // Announced before dialing, so a refused connection still says where it
    // was going and as whom.
    let dir = dir.or_else(|| host.dir.clone());
    match &dir {
        Some(dir) => eprintln!("[{}] {dir}$ {command}", host.label()),
        None => eprintln!("[{}] {command}", host.label()),
    }
    let session = remote::connect(&host.server, &host.credential)?;
    // A Windows server may have such a path; no other can.
    if let Some((became, typed)) = rewritten
        && remote::dialect(&session, &host.server) == Dialect::Posix
    {
        bail!(
            "'{became}' looks like Git Bash rewrote '{typed}' into a local path before turnout saw it, and nothing was run.\n\
             Prefix the command with MSYS_NO_PATHCONV=1, give what comes after `--` as one quoted string, or use PowerShell."
        );
    }
    // An explicit --dir wins over the target's; a plain server name has no
    // directory and the command runs where the login lands.
    let remote_command = match &dir {
        Some(dir) => {
            let dialect = remote::dialect(&session, &host.server);
            remote::check_quotable(dialect, &[dir])?;
            dialect.typed_in(dir, &remote::on_stand(dialect, host.stand_port, &command))
        }
        None => command.clone(),
    };
    let code = session.run(&remote_command)?;
    crate::journal::record("exec", Some(&host.server.name), None, Some(&command));
    // Transparent in scripts: the remote exit code is ours.
    std::process::exit(code as i32);
}
