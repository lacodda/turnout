use std::future::Future;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// Normalize a project directory for storing and for spawning tools in it.
/// Canonicalized via dunce so the result carries no `\\?\` prefix; this also
/// fixes a lowercase drive letter, which would otherwise reach dev servers as
/// a lowercase cwd and break them (Vite resolves imports against it).
pub fn project_dir(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path).with_context(|| format!("cannot resolve {}", path.display()))?;
    if !path.is_dir() {
        bail!("directory {} does not exist", path.display());
    }
    dunce::canonicalize(&path).with_context(|| format!("cannot canonicalize {}", path.display()))
}

/// The port an address names, if it names one: `http://localhost:5101/`
/// gives 5101, `http://myapp.localhost` nothing.
pub fn url_port(url: &str) -> Option<u16> {
    let authority = url.split("://").nth(1)?.split(['/', '?', '#']).next()?;
    authority.rsplit_once(':')?.1.parse().ok()
}

/// The port of an address on this machine: what a dev server says about
/// itself, and not the stand or the docs it may name beside.
pub fn local_port(url: &str) -> Option<u16> {
    let authority = url.split("://").nth(1)?.split(['/', '?', '#']).next()?;
    let (host, port) = authority.rsplit_once(':')?;
    matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]" | "[::]").then(|| port.parse().ok())?
}

/// Days since 1970-01-01 to a calendar date, by Howard Hinnant's `civil_from_days`.
///
/// Written out rather than pulled in: a date crate would be a dependency for
/// two timestamps - the backup names in `remote` and the journal entries - and
/// this is the same arithmetic every one of them performs.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Shift the epoch to 0000-03-01 so leap days land at the end of the cycle.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    // March is month 0 in this scheme; roll it back to the calendar.
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Drive one async operation to completion from synchronous code.
///
/// The sync command layer needs the network a handful of times per run at
/// most (a reachability probe, an update check, a release download); each
/// call gets a fresh current-thread runtime rather than the process keeping a
/// global one alive for work this rare. The SSH transport and the gateway own
/// their runtimes separately - theirs live as long as a connection does.
pub fn run_blocking<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start a runtime")?;
    runtime.block_on(future)
}

/// Keep our own standard handles out of a child we are about to detach.
///
/// On Windows a child inherits every inheritable handle of its parent, and
/// the pipes a shell, an IDE task or a test harness gave us for stdout and
/// stderr are inheritable - that is how they reached us. A detached gateway
/// that inherits them keeps the pipe open for as long as it lives, and
/// whoever is reading `turnout gateway start | ...` never sees the end of
/// output: the command has returned, the reader is still waiting. Setting the
/// child's own stdio to null does not help - that only decides what the child
/// calls stdout, not which handles it carries.
///
/// Unix closes every descriptor Rust opens on exec (CLOEXEC), so there is
/// nothing to do there.
pub fn stop_inheriting_stdio() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation};
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: both calls take a handle we do not own memory behind and
            // touch only its kernel-side flags; a missing handle is skipped.
            unsafe {
                let handle = GetStdHandle(which);
                if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
                    SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{civil_from_days, local_port, url_port};

    #[test]
    fn the_port_comes_out_of_an_address() {
        assert_eq!(url_port("http://localhost:5100/"), Some(5100));
        assert_eq!(url_port("http://127.0.0.1:3000"), Some(3000));
        assert_eq!(url_port("http://127.0.0.1:3000?ready"), Some(3000));
        assert_eq!(url_port("http://myapp.localhost"), None);
        assert_eq!(url_port("http://web.localhost/"), None);
        assert_eq!(url_port("not a url"), None);
        assert_eq!(local_port("http://localhost:5100/"), Some(5100));
        assert_eq!(local_port("http://[::1]:5100"), Some(5100));
        assert_eq!(local_port("http://192.0.2.7:5100/"), None, "Vite's Network line, or a stand");
        assert_eq!(local_port("https://staging.example.com:8443/"), None);
    }

    /// Dates the tooling will actually see, plus the leap-year cases that
    /// catch a wrong civil-date conversion.
    #[test]
    fn days_since_the_epoch_become_calendar_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        // 2000-02-29: a leap year despite being divisible by 100.
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        // 2000-03-01, just past that leap day.
        assert_eq!(civil_from_days(11_017), (2000, 3, 1));
        // 2024-02-29, the ordinary leap case.
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_313), (2025, 8, 13));
    }
}
