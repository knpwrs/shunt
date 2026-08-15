use std::{
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread,
    time::Duration,
};

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd"
    ))
))]
use std::process::Command;
#[cfg(windows)]
use std::sync::Arc;

#[cfg(windows)]
use parking_lot::RwLock;

#[cfg(windows)]
use sysinfo::UpdateKind;
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "netbsd",
    windows
))]
use sysinfo::{ProcessRefreshKind, RefreshKind, System};

const REFRESH_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Eq, PartialEq)]
struct ProcessInfo {
    pid: u32,
    parent: Option<u32>,
    #[cfg(unix)]
    group: Option<u32>,
    started_at: u64,
    #[cfg(windows)]
    executable: Option<std::path::PathBuf>,
    #[cfg(windows)]
    console: bool,
    name: String,
}

#[derive(Default)]
struct ProcessSnapshot {
    processes: Vec<ProcessInfo>,
}

pub(crate) struct ProcessTracker {
    receiver: Receiver<ProcessSnapshot>,
    snapshot: ProcessSnapshot,
    #[cfg(windows)]
    roots: Arc<RwLock<Vec<u32>>>,
}

impl ProcessTracker {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = mpsc::sync_channel(1);
        #[cfg(windows)]
        let roots = Arc::new(RwLock::new(Vec::new()));
        #[cfg(windows)]
        let roots_for_scanner = Arc::clone(&roots);
        #[cfg(windows)]
        let worker = move || scan_loop(sender, roots_for_scanner);
        #[cfg(not(windows))]
        let worker = move || scan_loop(sender);
        thread::Builder::new()
            .name("shunt-process-tracker".into())
            .spawn(worker)
            .expect("failed to start process tracker");
        Self {
            receiver,
            snapshot: ProcessSnapshot::default(),
            #[cfg(windows)]
            roots,
        }
    }

    pub(crate) fn refresh(&mut self) -> bool {
        let mut refreshed = false;
        while let Ok(snapshot) = self.receiver.try_recv() {
            self.snapshot = snapshot;
            refreshed = true;
        }
        refreshed
    }

    #[cfg(windows)]
    pub(crate) fn set_roots(&self, roots: Vec<u32>) {
        let mut current = self.roots.write();
        if *current != roots {
            *current = roots;
        }
    }
    #[cfg(unix)]
    pub(crate) fn application_in_group(&self, group: u32) -> Option<&str> {
        self.snapshot.application_in_group(group)
    }

    #[cfg(not(unix))]
    pub(crate) fn application_below(&self, root: u32) -> Option<&str> {
        self.snapshot.application_below(root)
    }
}

fn scan_loop(sender: SyncSender<ProcessSnapshot>, #[cfg(windows)] roots: Arc<RwLock<Vec<u32>>>) {
    loop {
        #[cfg(windows)]
        let roots = roots.read().clone();
        #[cfg(windows)]
        let snapshot = scan_processes(&roots);
        #[cfg(not(windows))]
        let snapshot = scan_processes();
        if let Some(snapshot) = snapshot {
            match sender.try_send(snapshot) {
                Ok(()) | Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
        thread::sleep(REFRESH_INTERVAL);
    }
}

impl ProcessSnapshot {
    #[cfg(unix)]
    fn application_in_group(&self, group: u32) -> Option<&str> {
        self.processes
            .iter()
            .filter(|process| process.group == Some(group))
            .filter(|process| {
                process.parent.is_none_or(|parent| {
                    !self
                        .processes
                        .iter()
                        .any(|candidate| candidate.pid == parent && candidate.group == Some(group))
                })
            })
            .max_by_key(|process| (process.started_at, process.pid))
            .or_else(|| {
                self.processes
                    .iter()
                    .filter(|process| process.group == Some(group))
                    .max_by_key(|process| (process.started_at, process.pid))
            })
            .map(|process| process.name.as_str())
    }

    #[cfg(any(not(unix), test))]
    fn application_below(&self, root: u32) -> Option<&str> {
        self.descendant_candidate(root, true)
            .or_else(|| self.descendant_candidate(root, false))
            .or_else(|| self.processes.iter().find(|process| process.pid == root))
            .map(|process| process.name.as_str())
    }

    #[cfg(any(not(unix), test))]
    fn descendant_candidate(&self, root: u32, skip_wrappers: bool) -> Option<&ProcessInfo> {
        self.processes
            .iter()
            .filter_map(|process| {
                self.depth_below(process, root)
                    .map(|depth| (process, depth))
            })
            .filter(|(process, _)| is_terminal_application(process))
            .filter(|(process, _)| !skip_wrappers || !is_process_wrapper(&process.name))
            .max_by_key(|(process, depth)| {
                (std::cmp::Reverse(*depth), process.started_at, process.pid)
            })
            .map(|(process, _)| process)
    }

    #[cfg(any(not(unix), test))]
    fn depth_below(&self, process: &ProcessInfo, root: u32) -> Option<usize> {
        let mut parent = process.parent?;
        for depth in 1..=self.processes.len() {
            if parent == root {
                return Some(depth);
            }
            parent = self
                .processes
                .iter()
                .find(|candidate| candidate.pid == parent)?
                .parent?;
        }
        None
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "netbsd",
    windows
))]
fn scan_processes(#[cfg(windows)] roots: &[u32]) -> Option<ProcessSnapshot> {
    let refreshes = RefreshKind::nothing().with_processes(process_refresh_kind());
    let system = System::new_with_specifics(refreshes);
    let processes = system
        .processes()
        .iter()
        .map(|(pid, process)| ProcessInfo {
            pid: pid.as_u32(),
            parent: process.parent().map(|parent| parent.as_u32()),
            #[cfg(unix)]
            group: process_group(pid.as_u32()),
            started_at: process.start_time(),
            name: process.name().to_string_lossy().into_owned(),
            #[cfg(windows)]
            executable: process.exe().map(std::path::Path::to_path_buf),
            #[cfg(windows)]
            console: true,
        })
        .collect();
    let snapshot = ProcessSnapshot { processes };
    #[cfg(windows)]
    let mut snapshot = snapshot;
    #[cfg(windows)]
    {
        let console: Vec<_> = snapshot
            .processes
            .iter()
            .map(|process| {
                let belongs_to_session = roots
                    .iter()
                    .any(|root| snapshot.depth_below(process, *root).is_some());
                !belongs_to_session
                    || process
                        .executable
                        .as_deref()
                        .is_none_or(is_console_executable)
            })
            .collect();
        for (process, console) in snapshot.processes.iter_mut().zip(console) {
            process.console = console;
        }
    }
    Some(snapshot)
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "netbsd",
    windows
))]
fn process_refresh_kind() -> ProcessRefreshKind {
    let refresh = ProcessRefreshKind::nothing().without_tasks();
    #[cfg(windows)]
    let refresh = refresh.with_exe(UpdateKind::Always);
    refresh
}

#[cfg(all(not(windows), any(not(unix), test)))]
const fn is_terminal_application(_process: &ProcessInfo) -> bool {
    true
}

#[cfg(windows)]
const fn is_terminal_application(process: &ProcessInfo) -> bool {
    process.console
}

#[cfg(any(not(unix), test))]
fn is_process_wrapper(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    matches!(
        name,
        "bash"
            | "cmd"
            | "conhost"
            | "dash"
            | "doas"
            | "env"
            | "powershell"
            | "pwsh"
            | "script"
            | "sh"
            | "sudo"
            | "winpty"
            | "wsl"
            | "wslhost"
    )
}

#[cfg(windows)]
fn is_console_executable(path: &std::path::Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};

    const PE_OFFSET_LOCATION: u64 = 0x3c;
    const OPTIONAL_HEADER_OFFSET: u64 = 24;
    const SUBSYSTEM_OFFSET: u64 = 68;
    const WINDOWS_GUI: u16 = 2;

    let Ok(mut executable) = std::fs::File::open(path) else {
        return true;
    };
    if executable
        .seek(SeekFrom::Start(PE_OFFSET_LOCATION))
        .is_err()
    {
        return true;
    }
    let mut offset = [0_u8; 4];
    if executable.read_exact(&mut offset).is_err() {
        return true;
    }
    let subsystem_offset =
        u64::from(u32::from_le_bytes(offset)) + OPTIONAL_HEADER_OFFSET + SUBSYSTEM_OFFSET;
    if executable.seek(SeekFrom::Start(subsystem_offset)).is_err() {
        return true;
    }
    let mut subsystem = [0_u8; 2];
    executable.read_exact(&mut subsystem).is_err() || u16::from_le_bytes(subsystem) != WINDOWS_GUI
}
#[cfg(unix)]
fn process_group(pid: u32) -> Option<u32> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    let group = unsafe { libc::getpgid(pid) };
    u32::try_from(group).ok()
}

#[cfg(target_os = "ios")]
fn scan_processes() -> Option<ProcessSnapshot> {
    None
}

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd"
    ))
))]
fn scan_processes() -> Option<ProcessSnapshot> {
    let output = Command::new("ps")
        .args(["-axo", "pid=,ppid=,pgid=,comm="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let output = String::from_utf8(output.stdout).ok()?;
    let processes = output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse().ok();
            let group = fields.next()?.parse().ok();
            let name = fields.collect::<Vec<_>>().join(" ");
            (!name.is_empty()).then_some(ProcessInfo {
                pid,
                parent,
                group,
                started_at: 0,
                name,
            })
        })
        .collect();
    Some(ProcessSnapshot { processes })
}

#[cfg(not(any(unix, windows)))]
fn scan_processes() -> Option<ProcessSnapshot> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, parent: Option<u32>, _group: u32, name: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent,
            #[cfg(unix)]
            group: Some(_group),
            #[cfg(windows)]
            executable: None,
            #[cfg(windows)]
            console: true,
            started_at: pid.into(),
            name: name.into(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn foreground_group_prefers_the_last_pipeline_root() {
        let snapshot = ProcessSnapshot {
            processes: vec![
                process(10, Some(1), 10, "cat"),
                process(11, Some(1), 10, "nvim"),
                process(12, Some(11), 10, "language-server"),
            ],
        };

        assert_eq!(snapshot.application_in_group(10), Some("nvim"));
    }

    #[cfg(unix)]
    #[test]
    fn foreground_group_survives_an_exited_leader() {
        let snapshot = ProcessSnapshot {
            processes: vec![process(11, Some(1), 10, "sleep")],
        };

        assert_eq!(snapshot.application_in_group(10), Some("sleep"));
    }

    #[test]
    fn descendant_lookup_traverses_wrappers() {
        let snapshot = ProcessSnapshot {
            processes: vec![
                process(20, Some(1), 20, "shell"),
                process(21, Some(20), 20, "cmd"),
                process(22, Some(21), 20, "nvim"),
            ],
        };

        assert_eq!(snapshot.application_below(20), Some("nvim"));
    }

    #[test]
    fn descendant_lookup_ignores_application_helpers() {
        let snapshot = ProcessSnapshot {
            processes: vec![
                process(20, Some(1), 20, "shell"),
                process(21, Some(20), 20, "nvim"),
                process(22, Some(21), 20, "node"),
            ],
        };

        assert_eq!(snapshot.application_below(20), Some("nvim"));
    }
}
