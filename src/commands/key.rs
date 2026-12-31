//! `turnout key setup` - put a key on a server and switch the credential to it.
//!
//! Its own top-level command rather than a branch of `server` or `credential`,
//! for the reason ADR 0013 gave `target` one: the operation joins two entities
//! and belongs to neither. It reads a server (where to install) and writes a
//! credential (what it authenticates with), and a subcommand of either would be
//! quietly editing the other.
//!
//! The order of the steps is the whole design. Signing in with the password is
//! the *only* way to install the key in the first place, and the check
//! afterwards opens a second, separate session that offers nothing but the key:
//! a check riding on the already-authenticated connection would pass whether or
//! not the key works.

use anyhow::{Context, Result, bail};
use dialoguer::{Input, Password};

use crate::keysetup::{self, AuthorizedKeysFile};
use crate::model::{Auth, Credential, Server};
use crate::progress::Step;
use crate::shell::Dialect;
use crate::ssh::Session;
use crate::{pick, progress, remote, secrets, store};

/// Install the key of `credential` on `server`.
pub fn setup(server_name: Option<String>, credential_name: Option<String>, key_path: Option<String>) -> Result<()> {
    let servers = store::load_servers()?;
    let server_name = match server_name {
        Some(name) => name,
        None => pick::server(&servers, "Set up key access to")?,
    };
    let server = servers
        .into_iter()
        .find(|s| s.name == server_name)
        .ok_or_else(|| anyhow::anyhow!("no server named '{server_name}' - see `turnout server list`"))?;

    // The server's own credential is the default, because "set up key access to
    // this stand" almost always means the account already configured for it.
    let credentials = store::load_credentials()?;
    let credential_name = match credential_name.or_else(|| server.credential.clone()) {
        Some(name) => name,
        None => pick::credential(&credentials, "Set up key access for")?,
    };
    let mut credential = credentials
        .iter()
        .find(|c| c.name == credential_name)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no credential named '{credential_name}' - see `turnout credential list`"))?;

    progress::intro(format!("Key access for {}@{}", credential.user, server.ssh_host()));

    // 1. Can we get in at all? Asked before anything is created, because
    //    generating first is what a live run caught: with no password stored,
    //    the command failed *after* writing a key pair to disk, and the next
    //    run then refused to start because that key was in the way. Nothing is
    //    written until the way in is known to exist.
    check_first_sign_in(&credential)?;

    // 2. The key itself, still before the network: a key that cannot be
    //    produced is not worth a round trip. A new one is made in memory
    //    only - it goes to disk once the server has let us in (step 5).
    let key = obtain_key(&credential, key_path)?;

    // 3. Sign in the way that still works. This is the last time the password
    //    is needed, which is the point of the whole command.
    let session = connect_for_setup(&server, &credential, &key)?;

    // 4. Where the key goes. Both answers come from the server rather than
    //    from a guess: the shell it speaks, and the home of the account.
    let dialect = remote::dialect(&session, &server);
    keysetup::check_line(&key.public)?;
    let placed = locate(&session, dialect)?;
    if placed.administrators {
        progress::info("This account is an administrator: OpenSSH reads only C:\\ProgramData\\ssh\\administrators_authorized_keys for it.");
    }

    // 5. A generated key is written now, and not before: step 1 only knows a
    //    password is stored, not that it works. Up to v0.26 the pair was
    //    written in step 2, so a wrong password, a server that was down or an
    //    account sshd does not let in left a key on disk and the credential
    //    unswitched - and the next run refused to start because the key was
    //    in the way.
    if let Some(private) = &key.generated {
        write_generated(&key.path, private, &key.public)?;
    }

    // 6. Install, unless it is already there.
    install(&session, dialect, &placed, &key.public)?;

    // 7. Prove it. A fresh session, key only.
    let step = Step::start("Checking that the key signs in");
    match Session::open_with_key(&server, &credential.user, &key.path, key.passphrase.as_deref()) {
        Ok(_) => step.done("The key signs in"),
        Err(err) => {
            step.clear();
            // The key is installed either way; what failed is the sign-in. The
            // credential is deliberately *not* switched, so the working
            // password stays in place.
            return Err(err).context(key_sign_in_failed(dialect, &placed));
        }
    }

    // 8. Only now is the credential moved over.
    credential.auth = Auth::Key;
    credential.key = Some(key.path.clone());
    let mut credentials = store::load_credentials()?;
    let index = credentials
        .iter()
        .position(|c| c.name == credential.name)
        .ok_or_else(|| anyhow::anyhow!("credential '{}' vanished while it was being set up", credential.name))?;
    credentials[index] = credential.clone();
    store::save_credentials(&credentials)?;

    progress::outro(format!("'{}' now signs in with {}", credential.name, key.path));
    if secrets::get(&credential.name).is_ok() && key.passphrase.is_none() {
        // The stored password is now unused but still valid - and still the way
        // back in if the key is ever lost. Removing it is the user's call.
        progress::info(&format!(
            "The stored password is no longer used; remove it with `turnout pass remove {}` once you are sure.",
            credential.name
        ));
    }
    Ok(())
}

/// The key this setup will install: where it lives and how it is unlocked.
struct KeyInHand {
    path: String,
    public: String,
    passphrase: Option<String>,
    /// The private half of a key generated for this setup, not on disk yet.
    generated: Option<String>,
}

/// Find the key to install, generating one in memory when there is none.
///
/// A credential that already names a key file uses it - re-running the command
/// to authorize an existing key on one more server is a normal thing to want,
/// and generating a second key for it would be surprising.
fn obtain_key(credential: &Credential, key_path: Option<String>) -> Result<KeyInHand> {
    let existing = key_path
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .or_else(|| credential.key.clone());

    if let Some(path) = existing {
        if !std::path::Path::new(&path).exists() {
            bail!("the key file {path} does not exist - point --key at one, or leave it out to generate a key");
        }
        // A passphrase-protected key has its passphrase under the credential's
        // name; an unprotected one has nothing stored, which is not an error.
        let passphrase = secrets::get(&credential.name).ok().filter(|_| credential.auth == Auth::Key);
        let public = keysetup::public_line(&path, passphrase.as_deref(), &comment())?;
        progress::info(&format!("Using the existing key {path}"));
        return Ok(KeyInHand {
            path,
            public,
            passphrase,
            generated: None,
        });
    }

    let default = keysetup::default_key_path(&credential.name)?;
    let path = if pick::interactive() {
        let answer: String = Input::new()
            .with_prompt("Generate a key at")
            .default(default.display().to_string())
            .interact_text()?;
        answer.trim().to_string()
    } else {
        default.display().to_string()
    };

    if std::path::Path::new(&path).exists() {
        let key = key_left_at(path)?;
        progress::info(&format!("Using the key already at {} - it is not overwritten", key.path));
        return Ok(key);
    }
    let generated = keysetup::generate(&comment())?;
    Ok(KeyInHand {
        path,
        public: generated.public,
        passphrase: None,
        generated: Some(generated.private),
    })
}

/// The key already at the path a new one was to be generated at.
///
/// A key there is never overwritten. One that opens without a passphrase is
/// used instead: it is most often the key an earlier run wrote before its
/// install or its check failed, and refusing it - as up to v0.27 - left that
/// run's own key in the way of every run after it. Using it also keeps the
/// server from collecting a key per attempt. One that does not open is
/// refused here, before the network.
fn key_left_at(path: String) -> Result<KeyInHand> {
    // The private half itself, not its `.pub`: the sign-in check after the
    // install opens it, and a `.pub` beside a locked key says nothing.
    russh::keys::load_secret_key(&path, None).map_err(|_| {
        anyhow::anyhow!("{path} already exists and does not open without a passphrase - remove it, or point the credential at it with its passphrase stored")
    })?;
    let public = keysetup::public_line(&path, None, &comment())?;
    Ok(KeyInHand {
        path,
        public,
        passphrase: None,
        generated: None,
    })
}

/// Write a generated key pair to disk.
pub(crate) fn write_generated(path: &str, private: &str, public: &str) -> Result<()> {
    keysetup::write_private_key(std::path::Path::new(path), private)?;
    // The `.pub` sibling is what every other tool reads; writing it means a key
    // turnout generated is an ordinary key, not a turnout-only one.
    let pub_path = format!("{path}.pub");
    std::fs::write(&pub_path, format!("{public}\n")).with_context(|| format!("cannot write {pub_path}"))?;
    progress::info(&format!("Generated an ed25519 key at {path}"));
    Ok(())
}

/// The comment written into the public key: who made it, on which machine.
pub(crate) fn comment() -> String {
    let host = hostname().unwrap_or_else(|| "unknown".to_string());
    format!("turnout@{host}")
}

/// This machine's name, for the key comment only.
fn hostname() -> Option<String> {
    // Not worth a dependency: both platforms hand it to the environment, and a
    // missing value costs a comment, not a key.
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|h| !h.trim().is_empty())
}

/// Whether there is anything to sign in with at all.
///
/// Checked before a key is generated, not when the connection is opened. A live
/// run made the difference plain: with no password stored, the command wrote a
/// key pair to disk and *then* failed, and the next attempt refused to start
/// because that key was now in the way. The user had to go and delete a file
/// they never asked for.
fn check_first_sign_in(credential: &Credential) -> Result<()> {
    // An agent credential already signs in by key - through the agent - so
    // there is nothing for this command to set up, and running it would trade
    // a working login for a key file on disk. That is a downgrade, not a
    // setup, so it is refused rather than done quietly.
    if credential.auth == Auth::Agent {
        bail!(
            "credential '{0}' already signs in with a key from the SSH agent - to authorize that key on this server, add it with `ssh-copy-id`, or point '{0}' at a key file first",
            credential.name
        );
    }
    if credential.auth == Auth::Password && secrets::get(&credential.name).is_err() {
        bail!(
            "no password stored for '{0}', and the first sign-in needs one - save it with `turnout pass set {0}`",
            credential.name
        );
    }
    Ok(())
}

/// Open the session the installation rides on.
///
/// Password auth, because a key credential with no key on the server yet cannot
/// sign in - which is the situation this command exists to end.
///
/// A credential already set to `key` is being put on one more server. Its key
/// is tried first - it may be there already - and a server that refuses it is
/// a server the key is not on yet: the account's password is the way in, as
/// it was on the first server. Up to v1.6 the refusal ended the command with
/// "the first connection still uses the password", which had stopped being
/// true. The password is the one still stored when the key opens without a
/// passphrase - `key setup` leaves it in place - or, on a terminal, typed once
/// and not kept. A key's passphrase, stored under the same name, is never
/// offered to a server as a password.
fn connect_for_setup(server: &Server, credential: &Credential, key: &KeyInHand) -> Result<Session> {
    let address = format!("{}:{}", server.ssh_host(), server.port);
    let step = Step::start(format!("Connecting to {address}"));
    let first = remote::connect(server, credential);
    let refused = match first {
        Ok(session) => {
            step.done(format!("Connected to {address}"));
            return Ok(session);
        }
        Err(err) => {
            step.clear();
            if credential.auth != Auth::Key {
                return Err(err).with_context(|| {
                    format!(
                        "cannot sign in as '{}' to install the key - the first connection uses the stored password",
                        credential.user
                    )
                });
            }
            if !crate::ssh::is_rejection(&err) {
                return Err(err).with_context(|| format!("cannot sign in as '{}' to install the key", credential.user));
            }
            err
        }
    };
    let label = format!("{}@{}", credential.user, server.ssh_host());
    let password = match stored_password(credential, key) {
        Some(password) => {
            progress::info(&format!(
                "{label} refuses the key - it is not there yet; signing in with the stored password to put it there"
            ));
            password
        }
        None if pick::interactive() => {
            progress::info(&format!("{label} refuses the key - it is not there yet; the account's password puts it there"));
            Password::new()
                .with_prompt(format!("Password for {label} (used once, not stored)"))
                .interact()?
        }
        None => {
            return Err(refused).context(format!(
                "{label} refuses the key {} - it is not on this server yet - and no password is stored to sign in with and put it there; run `turnout key setup {}` in a terminal to type the password once",
                key.path, server.name
            ));
        }
    };
    let step = Step::start(format!("Connecting to {address} with the password"));
    let session = Session::open_with_password(server, &credential.user, password)
        .with_context(|| format!("cannot sign in as '{}' with the password to install the key", credential.user))?;
    step.done(format!("Connected to {address}"));
    Ok(session)
}

/// The account's password, when it is what the credential has stored: a key
/// that opens without a passphrase leaves the secret under the credential's
/// name to be the password `key setup` switched away from.
fn stored_password(credential: &Credential, key: &KeyInHand) -> Option<String> {
    let secret = secrets::get(&credential.name).ok()?;
    russh::keys::load_secret_key(&key.path, None).ok()?;
    Some(secret)
}

/// Ask the server where its authorized-keys file is.
pub(crate) fn locate(session: &Session, dialect: Dialect) -> Result<AuthorizedKeysFile> {
    let home = remote::exec(session, dialect.home_dir())
        .context("cannot read the remote home directory")?
        .trim()
        .to_string();
    if home.is_empty() {
        bail!("the server did not report a home directory for this account");
    }
    let administrator = match dialect {
        Dialect::Posix => false,
        Dialect::Windows | Dialect::PowerShell => keysetup::reads_as_administrator(remote::exec(session, keysetup::WINDOWS_ADMIN_PROBE)),
    };
    Ok(AuthorizedKeysFile::locate(dialect, &home, administrator))
}

/// Append the public key to the server's authorized-keys file, unless it is
/// already there, and give the file the permissions sshd requires.
fn install(session: &Session, dialect: Dialect, placed: &AuthorizedKeysFile, public: &str) -> Result<()> {
    let step = Step::start(format!("Installing the key in {}", placed.file));
    match authorize(session, dialect, placed, public) {
        Ok(true) => step.done(format!("Key installed in {}", placed.file)),
        Ok(false) => step.done(format!("The key is already authorized in {}", placed.file)),
        Err(err) => {
            step.clear();
            return Err(err);
        }
    }
    Ok(())
}

/// Add `public` to the authorized keys in `placed`, with the permissions sshd
/// requires; `false` when it was already there.
pub(crate) fn authorize(session: &Session, dialect: Dialect, placed: &AuthorizedKeysFile, public: &str) -> Result<bool> {
    let existing = remote::exec(session, &dialect.read_file(&placed.file)).unwrap_or_default();
    if keysetup::already_authorized(&existing, public) {
        return Ok(false);
    }

    remote::exec(session, &dialect.mkdir_p(&placed.dir)).with_context(|| format!("cannot create {} on the server", placed.dir))?;
    remote::exec(session, &dialect.append_line(&placed.file, public)).with_context(|| cannot_write(placed))?;
    // sshd ignores a key file that others can write, and says so only in its
    // own log - so the permissions are part of installing, not an afterthought.
    // The administrators' file is shared, and belongs to the group rather than
    // to whoever wrote to it first.
    let restrict = if placed.administrators {
        dialect.restrict_to_administrators(&placed.file)
    } else {
        dialect.restrict_to_owner(&placed.dir, &placed.file)
    };
    remote::exec(session, &restrict).with_context(|| format!("the key was written to {} but its permissions could not be set", placed.file))?;
    Ok(true)
}

/// Take `public` out of the authorized keys in `placed`, wherever its line
/// is and whatever its comment says; `false` when it was not there.
///
/// The file is replaced whole, never rewritten in place: the keys that stay
/// are written beside it and moved over it, so a connection lost half-way
/// leaves the file as it was - not cut short, with the key that just signed
/// in gone from it. The replacement keeps what sshd checks: the mode on
/// POSIX, and on Windows the file's own ACL, which a copy over it leaves.
pub(crate) fn deauthorize(session: &Session, dialect: Dialect, placed: &AuthorizedKeysFile, public: &str) -> Result<bool> {
    // Not `unwrap_or_default`, as before an append: a file that cannot be
    // read must not be taken for an empty one and replaced with nothing.
    let existing = remote::exec(session, &dialect.read_file(&placed.file)).with_context(|| format!("cannot read {}", placed.file))?;
    let Some(kept) = keysetup::without_key(&existing, public) else {
        return Ok(false);
    };
    let beside = format!("{}.turnout-new", placed.file);
    session
        .upload_bytes(kept.as_bytes(), &beside, |_| {})
        .with_context(|| format!("cannot write {beside}"))?;
    if let Err(err) = remote::exec(session, &dialect.replace_file(&beside, &placed.file)) {
        let _ = remote::exec(session, &dialect.remove_file(&beside));
        return Err(err).with_context(|| format!("cannot replace {}", placed.file));
    }
    Ok(true)
}

/// What to say when the key cannot be added to the file.
///
/// For the administrators' file the usual cause is its ACL: turnout before
/// v0.26, and anyone following an older guide, granted it to the single
/// administrator who set it up, which locks every other administrator out.
/// The fix is one command, run by an administrator the file still admits.
fn cannot_write(placed: &AuthorizedKeysFile) -> String {
    if placed.administrators {
        format!(
            "cannot write the key to {0} - if it admits only some administrators, open it to the group as one it admits:\n  icacls \"{0}\" /grant *S-1-5-32-544:F",
            placed.file
        )
    } else {
        format!("cannot write the key to {}", placed.file)
    }
}

/// What to say when the key was installed but does not sign in.
///
/// Every line here is a cause that actually produces this exact symptom, and
/// each one names where to look - the point is that the user does not have to
/// go and read someone's blog post about it.
fn key_sign_in_failed(dialect: Dialect, placed: &AuthorizedKeysFile) -> String {
    let mut reasons = vec![format!("the key was installed in {} but the server still refuses it", placed.file)];
    reasons.push("likely causes:".to_string());
    reasons.push("  - sshd has `PubkeyAuthentication no` (check /etc/ssh/sshd_config and restart sshd)".to_string());
    match dialect {
        Dialect::Posix => {
            reasons.push("  - the home directory or ~/.ssh is group-writable, which sshd refuses (chmod go-w ~ ~/.ssh)".to_string());
            reasons.push("  - sshd's AuthorizedKeysFile points somewhere else than ~/.ssh/authorized_keys".to_string());
        }
        Dialect::Windows | Dialect::PowerShell if placed.administrators => {
            reasons.push("  - the file's ACL lets someone besides the Administrators group and SYSTEM write to it, which Windows sshd refuses".to_string());
            reasons.push("  - the `Match Group administrators` block in %ProgramData%\\ssh\\sshd_config was removed or repointed".to_string());
        }
        Dialect::Windows | Dialect::PowerShell => {
            reasons.push("  - this account is in the administrators group after all, in which case only administrators_authorized_keys is read".to_string());
        }
    }
    reasons.push("the credential was left on its password, so access is unchanged".to_string());
    reasons.join("\n")
}

/// `turnout key check` - does key sign-in work for this pair?
pub fn check(server_name: Option<String>, credential_name: Option<String>) -> Result<()> {
    let servers = store::load_servers()?;
    let server_name = match server_name {
        Some(name) => name,
        None => pick::server(&servers, "Check key access to")?,
    };
    let server = servers
        .into_iter()
        .find(|s| s.name == server_name)
        .ok_or_else(|| anyhow::anyhow!("no server named '{server_name}' - see `turnout server list`"))?;
    let credentials = store::load_credentials()?;
    let credential_name = match credential_name.or_else(|| server.credential.clone()) {
        Some(name) => name,
        None => pick::credential(&credentials, "Check key access for")?,
    };
    let credential = credentials
        .into_iter()
        .find(|c| c.name == credential_name)
        .ok_or_else(|| anyhow::anyhow!("no credential named '{credential_name}' - see `turnout credential list`"))?;

    // Named by account and machine rather than by the two entity names: a
    // credential and a server often share a name, and "'staging' signs in to
    // 'staging'" reads like a bug in the sentence rather than a result.
    let who = format!("{}@{}", credential.user, server.ssh_host());

    // An agent credential has no key file to name, and checking it means
    // asking the agent to sign - the same route the daily commands take. It
    // goes through the credential rather than around it, which for `agent` is
    // exactly what proves the thing under test.
    if credential.auth == Auth::Agent {
        let step = Step::start(format!("Signing in as {who} with a key from the SSH agent"));
        return match remote::connect(&server, &credential) {
            Ok(_) => {
                step.done(format!("{who} signs in with an agent key ({})", credential.name));
                Ok(())
            }
            Err(err) => {
                step.clear();
                Err(err).with_context(|| format!("{who} cannot sign in through the SSH agent (credential '{}')", credential.name))
            }
        };
    }

    let Some(path) = credential.key.clone() else {
        bail!(
            "credential '{0}' has no key file - set one up with `turnout key setup {1} --credential {0}`",
            credential.name,
            server.name
        );
    };
    let passphrase = secrets::get(&credential.name).ok();
    let step = Step::start(format!("Signing in as {who} with {path}"));
    match Session::open_with_key(&server, &credential.user, &path, passphrase.as_deref()) {
        Ok(_) => {
            step.done(format!("{who} signs in with its key ({}, key {path})", credential.name));
            Ok(())
        }
        Err(err) => {
            step.clear();
            Err(err).with_context(|| format!("{who} cannot sign in with {path} (credential '{}')", credential.name))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A credential that already has its key needs no password: it is being
    /// authorized on one more server, and the key it already has is what signs
    /// in there.
    /// A key an earlier, failed run left behind is used by the next run, not
    /// in its way; a locked one is refused before anything is asked of the
    /// server.
    #[test]
    fn a_key_left_at_the_path_is_used_unless_it_is_locked() {
        use russh::keys::ssh_key::LineEnding;
        use russh::keys::ssh_key::private::{Ed25519Keypair, KeypairData};
        let scratch = tempfile::tempdir().unwrap();
        let key = russh::keys::PrivateKey::new(KeypairData::Ed25519(Ed25519Keypair::from_seed(&[5; 32])), "left").unwrap();
        let open = scratch.path().join("id_ed25519_deploy");
        std::fs::write(&open, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        let reused = key_left_at(open.display().to_string()).expect("an open key is used");
        assert!(reused.generated.is_none(), "nothing is generated over it");
        assert!(reused.public.starts_with("ssh-ed25519 "), "{}", reused.public);

        let locked = scratch.path().join("id_locked");
        let encrypted = key.encrypt(&mut rand::rng(), "passphrase").unwrap();
        std::fs::write(&locked, encrypted.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        // A `.pub` beside it must not pass for an open key.
        std::fs::write(format!("{}.pub", locked.display()), reused.public.clone()).unwrap();
        let refused = match key_left_at(locked.display().to_string()) {
            Ok(_) => panic!("a locked key was taken as one to use"),
            Err(err) => err.to_string(),
        };
        assert!(refused.contains("does not open without a passphrase"), "{refused}");
    }

    /// The old key comes off a server without a scratch on the rest of the
    /// file: every other line stays, the file is replaced whole, nothing is
    /// left beside it - and a key that is not there is not an error.
    #[test]
    fn a_key_is_taken_off_and_the_rest_of_the_file_stays() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let session = stand.session();
        let dialect = if cfg!(windows) { Dialect::Windows } else { Dialect::Posix };
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".ssh");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("authorized_keys");
        let placed = AuthorizedKeysFile {
            dir: dir.display().to_string(),
            file: file.display().to_string(),
            administrators: false,
        };
        let old = "ssh-ed25519 AAAAOldKeyBody turnout@desktop";
        let ending = if cfg!(windows) { "\r\n" } else { "\n" };
        let lines = |lines: &[&str]| lines.iter().map(|line| format!("{line}{ending}")).collect::<String>();
        std::fs::write(
            &file,
            lines(&[
                "# keys of the deploy account",
                "ssh-ed25519 AAAAOtherBody someone@laptop",
                "no-pty ssh-ed25519 AAAAOldKeyBody renamed by hand",
                "ssh-ed25519 AAAANewKeyBody turnout@desktop",
            ]),
        )
        .unwrap();

        assert!(deauthorize(&session, dialect, &placed, old).expect("the key comes off"));
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            lines(&[
                "# keys of the deploy account",
                "ssh-ed25519 AAAAOtherBody someone@laptop",
                "ssh-ed25519 AAAANewKeyBody turnout@desktop"
            ])
        );
        let beside: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(beside, ["authorized_keys"], "nothing is left beside the file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600, "what sshd demands of it");
        }
        // Gone already: nothing to do, and nothing rewritten.
        assert!(!deauthorize(&session, dialect, &placed, old).expect("a key that is not there is no error"));
    }

    #[test]
    fn a_key_credential_needs_no_stored_password() {
        let credential = Credential {
            name: "already-on-a-key".into(),
            user: "deploy".into(),
            auth: Auth::Key,
            key: Some("/home/me/.ssh/id_ed25519".into()),
        };
        assert!(check_first_sign_in(&credential).is_ok());
    }

    /// The failure message has to name the file it wrote to and leave the user
    /// pointed at a cause, not at a search engine.
    #[test]
    fn a_refused_key_names_the_file_and_the_usual_causes() {
        let placed = AuthorizedKeysFile::locate(Dialect::Posix, "/home/deploy", false);
        let message = key_sign_in_failed(Dialect::Posix, &placed);
        assert!(message.contains("/home/deploy/.ssh/authorized_keys"), "{message}");
        assert!(message.contains("PubkeyAuthentication no"), "{message}");
        assert!(message.contains("group-writable"), "{message}");
        // The most important line: nothing was taken away.
        assert!(message.contains("access is unchanged"), "{message}");
    }

    /// On a Windows administrator the advice is about the ACL and the Match
    /// block, because the POSIX advice would send the user to files that do
    /// not exist there.
    #[test]
    fn windows_advice_is_about_windows() {
        let placed = AuthorizedKeysFile::locate(Dialect::Windows, "C:\\Users\\deploy", true);
        let message = key_sign_in_failed(Dialect::Windows, &placed);
        assert!(message.contains("administrators_authorized_keys"), "{message}");
        assert!(message.contains("ACL"), "{message}");
        assert!(!message.contains("chmod"), "chmod means nothing on Windows: {message}");
    }

    /// An administrator refused write access to the shared file is told the
    /// one command that opens it to the group; an ordinary account's own file
    /// has no such cause.
    #[test]
    fn a_shared_file_that_refuses_a_write_names_the_grant() {
        let shared = AuthorizedKeysFile::locate(Dialect::Windows, "C:\\Users\\deploy", true);
        let message = cannot_write(&shared);
        assert!(
            message.contains("icacls \"C:\\ProgramData\\ssh\\administrators_authorized_keys\" /grant *S-1-5-32-544:F"),
            "{message}"
        );
        let own = AuthorizedKeysFile::locate(Dialect::Windows, "C:\\Users\\deploy", false);
        assert!(!cannot_write(&own).contains("icacls"));
    }

    /// A non-administrator Windows account that is refused is most often an
    /// administrator after all - that is the one cause worth naming there.
    #[test]
    fn an_ordinary_windows_account_is_told_about_the_group() {
        let placed = AuthorizedKeysFile::locate(Dialect::Windows, "C:\\Users\\deploy", false);
        let message = key_sign_in_failed(Dialect::Windows, &placed);
        assert!(message.contains("administrators group"), "{message}");
    }

    /// The comment is what a human reads in `authorized_keys` a year later; it
    /// must say the key came from turnout and from which machine.
    #[test]
    fn the_key_comment_names_turnout_and_the_machine() {
        let comment = comment();
        assert!(comment.starts_with("turnout@"), "{comment}");
        assert!(!comment.ends_with('@'), "an empty host leaves a dangling at-sign: {comment}");
        // It goes into a single-line file, and onto a cmd.exe command line.
        assert_eq!(comment.lines().count(), 1);
        assert!(!comment.contains(' '), "{comment}");
    }
}
