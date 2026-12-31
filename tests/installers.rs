//! The installers, run for real: this machine's own, against a release served
//! from it.
//!
//! They only ever run on somebody else's machine, after a release, so a mistake
//! in them arrives as a confused user rather than a failed build. What can be
//! read off their text is in `release_consistency.rs`; reading a script proves
//! what it says, and only running it proves that it works on this system.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

fn installer(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tools").join(name)
}

/// The release served here: one tag, whose page answers and whose one file is
/// the archive the installer for this machine asks for.
const TAG: &str = "v1.2.3";

/// The target of the archive the installer for this machine downloads, or
/// `None` where no build is released - which the installer has to say too.
/// Windows takes the x86_64 build whatever the processor: it runs under
/// emulation on Arm.
fn this_target() -> Option<&'static str> {
    if cfg!(windows) {
        return Some("x86_64-pc-windows-msvc");
    }
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-musl"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-musl"),
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        _ => None,
    }
}

/// The release archive for `target`, packed the way the release workflow
/// packs it - a directory named for the release, the program inside - by the
/// tar of the system: a zip on Windows, a gzipped tarball elsewhere.
fn pack(dir: &Path, target: &str, program: &[u8]) -> (String, Vec<u8>) {
    let folder = format!("turnout-{TAG}-{target}");
    let exe = if cfg!(windows) { "turnout.exe" } else { "turnout" };
    std::fs::create_dir_all(dir.join(&folder)).unwrap();
    std::fs::write(dir.join(&folder).join(exe), program).unwrap();
    let (file, tar, compress) = if cfg!(windows) {
        let system = std::env::var_os("SystemRoot").expect("Windows says where it lives");
        (format!("{folder}.zip"), PathBuf::from(system).join("System32").join("tar.exe"), "-a")
    } else {
        (format!("{folder}.tar.gz"), PathBuf::from("tar"), "-z")
    };
    let status = Command::new(tar)
        .current_dir(dir)
        .args([compress, "-cf", file.as_str(), folder.as_str()])
        .status()
        .unwrap();
    assert!(status.success(), "tar could not pack {file}");
    let bytes = std::fs::read(dir.join(&file)).unwrap();
    (file, bytes)
}

/// Serves a release the way GitHub does, from this machine: `/latest`
/// redirects to the tag's page, and the tag's one file downloads. Returns the
/// address of the releases and every path asked for, in order.
fn serve(file: String, archive: Vec<u8>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let releases = format!("http://{}/releases", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            if reader.read_line(&mut request).is_err() {
                continue;
            }
            // The headers, up to the blank line; nothing here sends a body.
            let mut header = String::new();
            while reader.read_line(&mut header).is_ok_and(|read| read > 2) {
                header.clear();
            }
            let mut words = request.split_whitespace();
            let method = words.next().unwrap_or_default().to_string();
            let path = words.next().unwrap_or_default().to_string();
            log.lock().unwrap().push(path.clone());
            let (status, location, body) = if path == "/releases/latest" {
                ("302 Found", Some(format!("/releases/tag/{TAG}")), Vec::new())
            } else if path == format!("/releases/tag/{TAG}") {
                ("200 OK", None, b"the page of the release".to_vec())
            } else if path == format!("/releases/download/{TAG}/{file}") {
                ("200 OK", None, archive.clone())
            } else {
                ("404 Not Found", None, Vec::new())
            };
            let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
            if let Some(location) = location {
                head.push_str(&format!("Location: {location}\r\n"));
            }
            head.push_str("\r\n");
            let _ = stream.write_all(head.as_bytes());
            if method != "HEAD" {
                let _ = stream.write_all(&body);
            }
        }
    });
    (releases, asked)
}

/// This machine's installer, run against a release that carries `program`:
/// what it left in `installed`, what it said and whether it went well, and
/// every path it asked for.
fn install(program: &[u8], target: &str, installed: &Path) -> (bool, String, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let (file, archive) = pack(dir.path(), target, program);
    let (releases, asked) = serve(file, archive);
    let mut run = if cfg!(windows) {
        // Windows PowerShell, which every Windows has: the oldest shell a
        // stranger pastes the line into.
        let mut command = Command::new("powershell");
        command.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]);
        command.arg(installer("install.ps1"));
        command
    } else {
        let mut command = Command::new("sh");
        command.arg(installer("install.sh"));
        command
    };
    let out = run
        .env("TURNOUT_RELEASES_URL", &releases)
        .env("TURNOUT_INSTALL_DIR", installed)
        .env("TURNOUT_NO_PATH", "1")
        .env_remove("TURNOUT_VERSION")
        .output()
        .expect("cannot run the installer");
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let asked = asked.lock().unwrap().clone();
    (out.status.success(), said, asked)
}

/// Where the installer puts the program.
fn exe_in(installed: &Path) -> PathBuf {
    installed.join(if cfg!(windows) { "turnout.exe" } else { "turnout" })
}

/// The installer for this machine, run against a release served from it: it
/// reads the newest tag from the redirect, downloads that tag's archive,
/// unpacks it and puts the program where it was told to. Reading a script
/// proves what it says; only running it proves that a quoting slip, a changed
/// URL or an unpacker that fails on this system is not in it - here, on every
/// system the release builds for, rather than on a stranger's after a release.
#[test]
fn the_installer_installs_the_release_it_is_pointed_at() {
    let Some(target) = this_target() else {
        // No build is released for this machine: the installer says so, and
        // points at a way that works, rather than downloading nothing.
        let out = Command::new("sh").arg(installer("install.sh")).output().expect("cannot run sh");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && said.contains("cargo install"), "{said}");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    // The program itself: the installer starts what it brought.
    let program = std::fs::read(env!("CARGO_BIN_EXE_turnout")).unwrap();
    let (well, said, asked) = install(&program, target, dir.path());
    assert!(well, "the installer failed:\n{said}");

    let exe = exe_in(dir.path());
    let got = std::fs::read(&exe).unwrap_or_default();
    assert!(got == program, "{} is not the program the release carries:\n{said}", exe.display());
    assert!(said.contains(TAG), "the installer never named the release it installed:\n{said}");
    let alias = dir.path().join(if cfg!(windows) { "tn.exe" } else { "tn" });
    assert!(
        std::fs::read(&alias).unwrap_or_default() == program,
        "{} is not the same program:\n{said}",
        alias.display()
    );
    assert_eq!(
        asked.first().map(String::as_str),
        Some("/releases/latest"),
        "the newest tag was not read from the redirect of /releases/latest: {asked:?}"
    );
}

/// A release that does not start on this machine - built against a newer C
/// library, for another processor - is told as that, and the program that was
/// there goes on working. "Installed" and a program that does not run is the
/// worst first minute there is.
#[test]
fn a_program_that_does_not_start_takes_nothing_s_place() {
    let Some(target) = this_target() else { return };
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(exe_in(dir.path()), "the program that was there").unwrap();
    let (well, said, _) = install(b"#!/bin/sh\nexit 1\n", target, dir.path());
    assert!(!well && said.contains("does not start on this system"), "{said}");
    assert!(!said.contains("Installed"), "{said}");
    let left: Vec<PathBuf> = std::fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(left, [exe_in(dir.path())], "{said}");
    assert_eq!(std::fs::read_to_string(&left[0]).unwrap(), "the program that was there");
}
