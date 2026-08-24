//! Where a pane is sitting, so a pane opened from it can start in the same place.
//!
//! There are two answers and they are not equally good. A shell that sends OSC 7 reports the path
//! the user typed, symlinks and all, but only if it has been set up to send it. The operating
//! system always knows where a process is, and needs nothing from the shell, but only ever answers
//! with the resolved path. Prefer the shell's answer and fall back to the operating system's.

use std::path::PathBuf;
#[cfg(unix)]
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

/// The directory named by an OSC 7 report: `ESC ] 7 ; file://host/path ST`. `None` for any other
/// sequence, and for a report from the far side of an ssh session, which names a directory that is
/// not on this machine.
pub(crate) fn reported(params: &[&[u8]]) -> Option<PathBuf> {
    let (code, rest) = params.split_first()?;
    if *code != *b"7" {
        return None;
    }
    // Shells expand the path into the report without escaping it, so a directory with a semicolon
    // in its name arrives split across parameters.
    let url = rest.join(&b';');
    let url = url.strip_prefix(b"file://")?;
    let separator = url.iter().position(|byte| *byte == b'/')?;
    let (host, path) = url.split_at(separator);
    if !host_is_local(host) {
        return None;
    }
    path_from_bytes(percent_decode(path)?)
}

/// Where the operating system says a process is sitting.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "netbsd",
    windows
))]
pub(crate) fn of_process(pid: u32) -> Option<PathBuf> {
    use std::path::Path;
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    // One process, one field. The tracker's sweep runs twice a second over everything on the
    // machine, and paying for every process's directory there to answer this now and then would
    // cost far more than asking when a pane is actually opened.
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    let refresh = ProcessRefreshKind::nothing()
        .without_tasks()
        .with_cwd(UpdateKind::Always);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, refresh);
    system.process(pid)?.cwd().map(Path::to_path_buf)
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "netbsd",
    windows
)))]
pub(crate) const fn of_process(_pid: u32) -> Option<PathBuf> {
    None
}

/// A report is ours if it names no host, the loopback name, or this machine.
fn host_is_local(host: &[u8]) -> bool {
    if host.is_empty() || host.eq_ignore_ascii_case(b"localhost") {
        return true;
    }
    // A shell reports whatever its prompt expansion gives it, which may be the short name where
    // the system knows a fully qualified one, or the other way about.
    hostname().is_some_and(|name| first_label(name).eq_ignore_ascii_case(first_label(host)))
}

fn first_label(host: &[u8]) -> &[u8] {
    let end = host
        .iter()
        .position(|byte| *byte == b'.')
        .unwrap_or(host.len());
    &host[..end]
}

fn hostname() -> Option<&'static [u8]> {
    static HOSTNAME: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
    HOSTNAME.get_or_init(read_hostname).as_deref()
}

#[cfg(unix)]
fn read_hostname() -> Option<Vec<u8>> {
    let mut buffer: [libc::c_char; 256] = [0; 256];
    // SAFETY: the pointer is to a buffer of exactly the length being passed alongside it.
    if unsafe { libc::gethostname(buffer.as_mut_ptr(), buffer.len()) } != 0 {
        return None;
    }
    // A name that filled the buffer is not required to have been terminated.
    *buffer.last_mut()? = 0;
    // SAFETY: the buffer is NUL terminated, by `gethostname` or by the line above.
    let name = unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) };
    Some(name.to_bytes().to_vec())
}

#[cfg(windows)]
fn read_hostname() -> Option<Vec<u8>> {
    std::env::var("COMPUTERNAME").ok().map(String::into_bytes)
}

#[cfg(not(any(unix, windows)))]
const fn read_hostname() -> Option<Vec<u8>> {
    None
}

/// Decodes the percent escapes a URL path is written with. A stray `%` means the shell sent a raw
/// path rather than a URL, and there is no telling what it meant, so the report is refused.
fn percent_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(input.len());
    let mut bytes = input.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            output.push(byte);
            continue;
        }
        let high = hex_digit(bytes.next()?)?;
        let low = hex_digit(bytes.next()?)?;
        output.push(high << 4 | low);
    }
    Some(output)
}

const fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(unix)]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    (!bytes.is_empty()).then(|| PathBuf::from(OsString::from_vec(bytes)))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    // A report from Windows reads `file:///C:/…`: the path of a URL, so the drive letter arrives
    // behind a slash that is no part of the path itself.
    let path = String::from_utf8(bytes).ok()?;
    let path = path
        .strip_prefix('/')
        .filter(|rest| starts_with_a_drive(rest))
        .unwrap_or(path.as_str());
    (!path.is_empty()).then(|| PathBuf::from(path))
}

#[cfg(not(unix))]
fn starts_with_a_drive(path: &str) -> bool {
    let mut characters = path.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && characters.next() == Some(':')
}

#[cfg(test)]
mod tests {
    use super::*;

    // The conversion from a URL path to a path is what differs between platforms.
    #[cfg(unix)]
    #[test]
    fn a_local_report_names_its_directory() {
        assert_eq!(
            reported(&[b"7", b"file://localhost/tmp/work"]),
            Some(PathBuf::from("/tmp/work"))
        );
        assert_eq!(
            reported(&[b"7", b"file:///tmp/work"]),
            Some(PathBuf::from("/tmp/work"))
        );
    }

    // The conversion from a URL path to a path is what differs between platforms.
    #[cfg(unix)]
    #[test]
    fn a_report_from_this_machine_is_taken_however_it_is_qualified() {
        let name = hostname().expect("read this machine's name");
        let short = String::from_utf8_lossy(first_label(name)).into_owned();

        assert_eq!(
            reported(&[b"7", format!("file://{short}/tmp").as_bytes()]),
            Some(PathBuf::from("/tmp"))
        );
        assert_eq!(
            reported(&[b"7", format!("file://{short}.local/tmp").as_bytes()]),
            Some(PathBuf::from("/tmp"))
        );
    }

    #[test]
    fn a_report_from_another_machine_is_refused() {
        assert_eq!(reported(&[b"7", b"file://elsewhere/home/knpwrs"]), None);
    }

    // The conversion from a URL path to a path is what differs between platforms.
    #[cfg(unix)]
    #[test]
    fn escapes_are_decoded() {
        assert_eq!(
            reported(&[b"7", b"file:///tmp/two%20words/%E2%98%85"]),
            Some(PathBuf::from("/tmp/two words/★"))
        );
    }

    #[test]
    fn a_raw_percent_is_refused_rather_than_guessed_at() {
        assert_eq!(reported(&[b"7", b"file:///tmp/100%"]), None);
        assert_eq!(reported(&[b"7", b"file:///tmp/%zz"]), None);
    }

    // The conversion from a URL path to a path is what differs between platforms.
    #[cfg(unix)]
    #[test]
    fn a_semicolon_in_the_path_survives_being_split_into_parameters() {
        assert_eq!(
            reported(&[b"7", b"file:///tmp/one", b"two"]),
            Some(PathBuf::from("/tmp/one;two"))
        );
    }

    #[test]
    fn other_sequences_and_empty_reports_are_ignored() {
        assert_eq!(reported(&[b"0", b"a window title"]), None);
        assert_eq!(reported(&[b"7"]), None);
        assert_eq!(reported(&[b"7", b""]), None);
        assert_eq!(reported(&[b"7", b"file://localhost"]), None);
        assert_eq!(reported(&[]), None);
    }

    #[test]
    fn this_process_is_found_where_it_is_running() {
        let expected = std::env::current_dir().expect("read the test's directory");
        let found = of_process(std::process::id()).expect("read this process's directory");

        assert_eq!(
            found
                .canonicalize()
                .expect("resolve the reported directory"),
            expected
                .canonicalize()
                .expect("resolve the test's directory")
        );
    }
}
