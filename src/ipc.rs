use std::{env, ffi::OsString, io, path::PathBuf};

use interprocess::local_socket::{ListenerOptions, Name, Stream, prelude::*};

use crate::protocol::CONTRACT_VERSION;

pub(crate) const DEFAULT_SESSION: &str = "default";

/// Socket paths live under a directory named for the wire contract rather than the crate version,
/// so a rebuilt binary reattaches to a running server whenever the protocol has not moved.
fn contract_directory_name() -> String {
    format!("contract-{CONTRACT_VERSION}")
}

#[cfg(unix)]
fn runtime_root() -> PathBuf {
    if let Some(directory) = env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty()) {
        return PathBuf::from(directory);
    }
    let base = env::var_os("TMPDIR")
        .filter(|value| !value.is_empty())
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    // A world-writable base needs the owner in the path so two users cannot collide on one name.
    base.join(format!("shunt-{}", unsafe { libc::getuid() }))
}

#[cfg(unix)]
pub(crate) fn socket_directory(override_directory: Option<&PathBuf>) -> PathBuf {
    override_directory.map_or_else(
        || runtime_root().join("shunt").join(contract_directory_name()),
        |directory| directory.join(contract_directory_name()),
    )
}

#[cfg(unix)]
pub(crate) fn socket_path(session: &str, override_directory: Option<&PathBuf>) -> PathBuf {
    socket_directory(override_directory).join(format!("{session}.sock"))
}

#[cfg(unix)]
fn prepare_socket_directory(directory: &PathBuf) -> io::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};

    fs::create_dir_all(directory)?;
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
}

#[cfg(unix)]
fn socket_name(session: &str, override_directory: Option<&PathBuf>) -> io::Result<Name<'static>> {
    use interprocess::local_socket::GenericFilePath;

    let path = socket_path(session, override_directory);
    OsString::from(path).to_fs_name::<GenericFilePath>()
}

#[cfg(windows)]
pub(crate) fn socket_directory(_override_directory: Option<&PathBuf>) -> PathBuf {
    PathBuf::from(r"\\.\pipe")
}

#[cfg(windows)]
pub(crate) fn socket_path(session: &str, _override_directory: Option<&PathBuf>) -> PathBuf {
    PathBuf::from(format!(r"\\.\pipe\{}", pipe_name(session)))
}

#[cfg(windows)]
fn pipe_name(session: &str) -> String {
    format!("shunt-{}-{session}", contract_directory_name())
}

#[cfg(windows)]
fn prepare_socket_directory(_directory: &PathBuf) -> io::Result<()> {
    Ok(())
}

#[cfg(windows)]
fn socket_name(session: &str, _override_directory: Option<&PathBuf>) -> io::Result<Name<'static>> {
    use interprocess::local_socket::GenericNamespaced;

    OsString::from(pipe_name(session)).to_ns_name::<GenericNamespaced>()
}

/// Binds the session's socket. Failing because the name is already taken means another server owns
/// this session, which the caller reports rather than stomping on.
pub(crate) fn bind(
    session: &str,
    override_directory: Option<&PathBuf>,
) -> io::Result<interprocess::local_socket::Listener> {
    prepare_socket_directory(&socket_directory(override_directory))?;
    let name = socket_name(session, override_directory)?;
    ListenerOptions::new().name(name).create_sync()
}

pub(crate) fn connect(session: &str, override_directory: Option<&PathBuf>) -> io::Result<Stream> {
    Stream::connect(socket_name(session, override_directory)?)
}

/// Sessions are discovered from the contract directory, then probed, because a socket file outlives
/// a server that was killed.
#[cfg(unix)]
pub(crate) fn list_sessions(override_directory: Option<&PathBuf>) -> io::Result<Vec<String>> {
    let directory = socket_directory(override_directory);
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };

    let mut sessions = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "sock") {
            continue;
        }
        let Some(session) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if connect(session, override_directory).is_ok() {
            sessions.push(session.to_owned());
        }
    }
    sessions.sort();
    Ok(sessions)
}

// Named pipes are not enumerable the way a directory is, so probing the default name is the best
// available answer until sessions are tracked in a side file.
#[cfg(windows)]
pub(crate) fn list_sessions(override_directory: Option<&PathBuf>) -> io::Result<Vec<String>> {
    Ok(connect(DEFAULT_SESSION, override_directory)
        .is_ok()
        .then(|| vec![DEFAULT_SESSION.to_owned()])
        .unwrap_or_default())
}

/// Removes the socket a server owns as it stops. Unlike `remove_stale_socket` this does not probe
/// first, because the server's own listener would answer that probe.
#[cfg(unix)]
pub(crate) fn release_socket(session: &str, override_directory: Option<&PathBuf>) {
    let _ = std::fs::remove_file(socket_path(session, override_directory));
}

#[cfg(windows)]
pub(crate) fn release_socket(_session: &str, _override_directory: Option<&PathBuf>) {}

#[cfg(unix)]
pub(crate) fn remove_stale_socket(session: &str, override_directory: Option<&PathBuf>) {
    let path = socket_path(session, override_directory);
    if connect(session, override_directory).is_err() {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(windows)]
pub(crate) fn remove_stale_socket(_session: &str, _override_directory: Option<&PathBuf>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_contract_version_names_the_socket_directory() {
        let directory = socket_directory(Some(&PathBuf::from("/run/example")));

        assert_eq!(
            directory,
            PathBuf::from("/run/example").join(format!("contract-{CONTRACT_VERSION}"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn each_session_gets_its_own_socket_inside_the_contract_directory() {
        let base = PathBuf::from("/run/example");

        let first = socket_path("work", Some(&base));
        let second = socket_path("play", Some(&base));

        assert_ne!(first, second);
        assert_eq!(first.parent(), second.parent());
        assert_eq!(first.file_name().unwrap(), "work.sock");
    }

    #[cfg(unix)]
    #[test]
    fn listing_ignores_files_that_are_not_sockets() {
        let directory = std::env::temp_dir().join(format!("shunt-list-{}", std::process::id()));
        let contract = directory.join(format!("contract-{CONTRACT_VERSION}"));
        std::fs::create_dir_all(&contract).expect("create contract directory");
        std::fs::write(contract.join("notes.txt"), b"ignore me").expect("write decoy");
        std::fs::write(contract.join("dead.sock"), b"stale").expect("write stale socket");

        let sessions = list_sessions(Some(&directory)).expect("list sessions");

        assert!(sessions.is_empty());
        std::fs::remove_dir_all(&directory).expect("clean up");
    }
}
