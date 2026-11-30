use std::fmt;
use std::io;
use std::path::Path;
#[cfg(any(unix, windows))]
use std::process::Child;
use std::process::ExitStatus;
#[cfg(any(unix, windows))]
use std::thread;
use std::time::Duration;
#[cfg(any(unix, windows))]
use std::time::Instant;

pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_PROBE_MAX_STDOUT_BYTES: usize = 256 * 1024;

#[cfg(any(unix, windows))]
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const TEARDOWN_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const TEARDOWN_READER_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub struct BoundedProbeOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
}

#[derive(Debug)]
pub struct TeardownFailure {
    pub operation: &'static str,
    pub cleanup: io::Error,
    pub original_cause: Option<String>,
}

impl TeardownFailure {
    fn with_original_cause(mut self, cause: String) -> Self {
        self.original_cause = Some(cause);
        self
    }
}

impl fmt::Display for TeardownFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.original_cause.as_deref() {
            Some(cause) => write!(
                formatter,
                "probe teardown failed during {} ({}); original error: {}",
                self.operation, self.cleanup, cause
            ),
            None => write!(
                formatter,
                "probe teardown failed during {}: {}",
                self.operation, self.cleanup
            ),
        }
    }
}

impl std::error::Error for TeardownFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cleanup)
    }
}

#[derive(Debug)]
pub enum BoundedProbeError {
    #[cfg_attr(any(unix, windows), allow(dead_code))]
    UnsupportedPlatform,
    Spawn(io::Error),
    Wait(io::Error),
    Timeout(Duration),
    OutputLimitExceeded {
        stream: &'static str,
        limit: usize,
    },
    ReadError {
        stream: &'static str,
        error: io::Error,
    },
    Cleanup(TeardownFailure),
}

impl fmt::Display for BoundedProbeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => {
                formatter.write_str("bounded process-tree probe is unsupported on this platform")
            }
            Self::Spawn(error) => write!(formatter, "failed to spawn probe command: {error}"),
            Self::Wait(error) => write!(formatter, "failed waiting on probe command: {error}"),
            Self::Timeout(timeout) => write!(
                formatter,
                "probe command timed out after {} ms",
                timeout.as_millis()
            ),
            Self::OutputLimitExceeded { stream, limit } => {
                write!(formatter, "probe {stream} exceeded {limit} byte limit")
            }
            Self::ReadError { stream, error } => {
                write!(formatter, "failed reading probe {stream}: {error}")
            }
            Self::Cleanup(failure) => fmt::Display::fmt(failure, formatter),
        }
    }
}

impl std::error::Error for BoundedProbeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn(error) | Self::Wait(error) | Self::ReadError { error, .. } => Some(error),
            Self::Cleanup(failure) => Some(failure),
            Self::UnsupportedPlatform | Self::Timeout(_) | Self::OutputLimitExceeded { .. } => None,
        }
    }
}

#[cfg(any(unix, windows))]
fn combine_io_errors(errors: Vec<io::Error>) -> Option<io::Error> {
    let mut iter = errors.into_iter();
    let first = iter.next()?;
    match iter.next() {
        None => Some(first),
        Some(second) => {
            let mut parts = vec![first.to_string(), second.to_string()];
            parts.extend(iter.map(|error| error.to_string()));
            Some(io::Error::other(parts.join("; ")))
        }
    }
}

#[cfg(any(unix, windows))]
fn wait_for_child_exit_bounded(child: &mut Child, timeout: Duration) -> io::Result<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "probe child {} did not exit within {} ms after termination",
                            child.id(),
                            timeout.as_millis()
                        ),
                    ));
                }
                thread::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(now)));
            }
            Err(error) => return Err(error),
        }
    }
}

fn finalize_teardown_outcome(
    cause: BoundedProbeError,
    process_teardown: Result<(), (&'static str, io::Error)>,
    pipe_teardown: Result<(), TeardownFailure>,
) -> Result<BoundedProbeOutput, BoundedProbeError> {
    match (process_teardown, pipe_teardown) {
        (Err((operation, cleanup)), Err(pipe_failure)) => {
            let combined = io::Error::other(format!(
                "{cleanup}; {}: {}",
                pipe_failure.operation, pipe_failure.cleanup
            ));
            Err(BoundedProbeError::Cleanup(TeardownFailure {
                operation,
                cleanup: combined,
                original_cause: Some(cause.to_string()),
            }))
        }
        (Err((operation, cleanup)), Ok(())) => Err(BoundedProbeError::Cleanup(TeardownFailure {
            operation,
            cleanup,
            original_cause: Some(cause.to_string()),
        })),
        (Ok(()), Err(pipe_failure)) => Err(BoundedProbeError::Cleanup(
            pipe_failure.with_original_cause(cause.to_string()),
        )),
        (Ok(()), Ok(())) => Err(cause),
    }
}

#[cfg(unix)]
mod unix_probe {
    use super::{
        combine_io_errors, finalize_teardown_outcome, wait_for_child_exit_bounded,
        BoundedProbeError, BoundedProbeOutput, TeardownFailure, POLL_INTERVAL,
    };
    use std::io::{self, Read};
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::process::CommandExt as _;
    use std::path::Path;
    use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    const MAX_DISCARD_CHUNKS_PER_TICK: usize = 16;

    fn set_fd_cloexec(fd: RawFd, cloexec: bool) -> io::Result<()> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        let next = if cloexec {
            flags | libc::FD_CLOEXEC
        } else {
            flags & !libc::FD_CLOEXEC
        };
        if unsafe { libc::fcntl(fd, libc::F_SETFD, next) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn set_fd_nonblocking(fd: RawFd) -> io::Result<()> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn create_cloexec_nonblocking_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [-1; 2];
        let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn create_cloexec_nonblocking_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [-1; 2];
        let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        set_fd_cloexec(read_fd.as_raw_fd(), true)?;
        set_fd_cloexec(write_fd.as_raw_fd(), true)?;
        set_fd_nonblocking(read_fd.as_raw_fd())?;
        set_fd_nonblocking(write_fd.as_raw_fd())?;
        Ok((read_fd, write_fd))
    }

    #[cfg(target_os = "linux")]
    fn siginfo_matches_child(info: &libc::siginfo_t, expected_pid: libc::pid_t) -> bool {
        info.si_signo == libc::SIGCHLD && unsafe { info.si_pid() } == expected_pid
    }

    #[cfg(target_os = "macos")]
    fn siginfo_matches_child(info: &libc::siginfo_t, expected_pid: libc::pid_t) -> bool {
        info.si_signo == libc::SIGCHLD && info.si_pid == expected_pid
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn siginfo_matches_child(info: &libc::siginfo_t, _expected_pid: libc::pid_t) -> bool {
        info.si_signo == libc::SIGCHLD
    }

    fn child_exited_without_reap(child_pid: libc::pid_t) -> io::Result<bool> {
        if child_pid <= 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("probe child PID {child_pid} is invalid"),
            ));
        }
        let id = libc::id_t::try_from(child_pid).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("probe child PID {child_pid} cannot be represented as id_t"),
            )
        })?;
        loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    id,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if rc == 0 {
                return Ok(siginfo_matches_child(&info, child_pid));
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
    }

    struct SupervisedUnixChild {
        child: Child,
        pgid: libc::pid_t,
        reaped: bool,
    }

    #[cfg(target_os = "macos")]
    fn verify_macos_group_has_only_exited_members(pgid: libc::pid_t) -> io::Result<()> {
        const PROCESS_GROUP_FILTER: u32 = 2;
        let mut pids = [0 as libc::pid_t; 1024];
        let buffer_bytes = std::mem::size_of_val(&pids) as libc::c_int;
        let bytes = unsafe {
            libc::proc_listpids(
                PROCESS_GROUP_FILTER,
                pgid as u32,
                pids.as_mut_ptr().cast(),
                buffer_bytes,
            )
        };
        if bytes < 0 {
            let error = io::Error::last_os_error();
            return Err(io::Error::new(
                error.kind(),
                format!("could not inspect retained probe process group {pgid}: {error}"),
            ));
        }
        if bytes == 0 {
            return Err(io::Error::other(format!(
                "retained probe process group {pgid} returned no members"
            )));
        }
        if bytes >= buffer_bytes
            || !(bytes as usize).is_multiple_of(std::mem::size_of::<libc::pid_t>())
        {
            return Err(io::Error::other(
                "probe process-group membership exceeds inspection bound",
            ));
        }
        let members = &pids[..bytes as usize / std::mem::size_of::<libc::pid_t>()];
        if !members.contains(&pgid) {
            return Err(io::Error::other(format!(
                "retained probe leader {pgid} is absent from group membership {members:?}"
            )));
        }
        for &pid in members {
            if pid <= 0 {
                return Err(io::Error::other(format!(
                    "invalid member {pid} in retained probe group {pgid}"
                )));
            }
            let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
            let expected = std::mem::size_of_val(&info) as libc::c_int;
            let received = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDT_SHORTBSDINFO,
                    1,
                    (&mut info as *mut libc::proc_bsdshortinfo).cast(),
                    expected,
                )
            };
            if received <= 0 {
                let error = io::Error::last_os_error();
                if pid != pgid && error.raw_os_error() == Some(libc::ESRCH) {
                    continue;
                }
                return Err(io::Error::new(
                    error.kind(),
                    format!(
                        "inspect process {pid} in retained probe group {pgid} (received={received}): {error}"
                    ),
                ));
            }
            if received != expected
                || info.pbsi_pid != pid as u32
                || info.pbsi_pgid != pgid as u32
                || info.pbsi_status != libc::SZOMB
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "cannot prove process {pid} in retained probe group {pgid} exited: received={received}, expected={expected}, observed_pid={}, observed_pgid={}, status={}",
                        info.pbsi_pid, info.pbsi_pgid, info.pbsi_status,
                    ),
                ));
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[derive(Debug)]
    enum MacosGroupKillAttempt {
        Done,
        Transient(io::Error),
        Fatal(io::Error),
    }

    #[cfg(target_os = "macos")]
    fn retry_macos_group_kill_until(
        deadline: Instant,
        mut attempt: impl FnMut() -> MacosGroupKillAttempt,
    ) -> io::Result<()> {
        loop {
            match attempt() {
                MacosGroupKillAttempt::Done => return Ok(()),
                MacosGroupKillAttempt::Fatal(error) => return Err(error),
                MacosGroupKillAttempt::Transient(error) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(error);
                    }
                    thread::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(now)));
                }
            }
        }
    }

    impl SupervisedUnixChild {
        fn spawn(
            program: &Path,
            args: &[&str],
            teardown_wait_timeout: Duration,
        ) -> Result<(Self, ChildStdout, OwnedFd), BoundedProbeError> {
            let (sentinel_read, sentinel_write) =
                create_cloexec_nonblocking_pipe().map_err(BoundedProbeError::Spawn)?;
            let sentinel_write_raw = sentinel_write.as_raw_fd();

            let mut command = Command::new(program);
            command
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0);
            unsafe {
                command.pre_exec(move || set_fd_cloexec(sentinel_write_raw, false));
            }

            let mut child = command.spawn().map_err(BoundedProbeError::Spawn)?;
            drop(sentinel_write);

            let pgid = match libc::pid_t::try_from(child.id()) {
                Ok(pgid) if pgid > 0 => pgid,
                _ => {
                    let _ = child.kill();
                    let reap = wait_for_child_exit_bounded(&mut child, teardown_wait_timeout);
                    let cause = BoundedProbeError::Spawn(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("probe child returned invalid PID {}", child.id()),
                    ));
                    return match reap {
                        Ok(_) => Err(cause),
                        Err(error) => Err(BoundedProbeError::Cleanup(TeardownFailure {
                            operation: "reap probe child with invalid PID",
                            cleanup: error,
                            original_cause: Some(cause.to_string()),
                        })),
                    };
                }
            };

            let mut supervised = Self {
                child,
                pgid,
                reaped: false,
            };

            let stdout = match supervised.child.stdout.take() {
                Some(stdout) => stdout,
                None => {
                    return Err(supervised.abort_spawn_without_stdout(
                        &sentinel_read,
                        BoundedProbeError::Spawn(io::Error::other(
                            "probe child stdout pipe missing",
                        )),
                        teardown_wait_timeout,
                    ));
                }
            };

            if let Err(error) = set_fd_nonblocking(stdout.as_raw_fd()) {
                drop(stdout);
                return Err(supervised.abort_spawn_without_stdout(
                    &sentinel_read,
                    BoundedProbeError::Spawn(error),
                    teardown_wait_timeout,
                ));
            }

            Ok((supervised, stdout, sentinel_read))
        }

        #[cfg(target_os = "macos")]
        fn try_kill_process_group_once(&self) -> MacosGroupKillAttempt {
            if self.reaped {
                return MacosGroupKillAttempt::Done;
            }
            let Some(neg_pgid) = self.pgid.checked_neg() else {
                return MacosGroupKillAttempt::Fatal(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("probe process group {} cannot be negated", self.pgid),
                ));
            };
            let rc = unsafe { libc::kill(neg_pgid, libc::SIGKILL) };
            if rc >= 0 {
                return MacosGroupKillAttempt::Done;
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return MacosGroupKillAttempt::Done;
            }
            if error.raw_os_error() != Some(libc::EPERM) {
                return MacosGroupKillAttempt::Fatal(error);
            }
            match self.has_exited_without_reap() {
                Ok(true) => match verify_macos_group_has_only_exited_members(self.pgid) {
                    Ok(()) => MacosGroupKillAttempt::Done,
                    Err(verify_error) => MacosGroupKillAttempt::Transient(verify_error),
                },
                Ok(false) => MacosGroupKillAttempt::Transient(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "kill(-{}, SIGKILL) returned EPERM before retained probe leader reached exited state",
                        self.pgid
                    ),
                )),
                Err(wait_error) => MacosGroupKillAttempt::Fatal(wait_error),
            }
        }

        #[cfg(target_os = "macos")]
        fn kill_process_group(&self) -> io::Result<()> {
            match self.try_kill_process_group_once() {
                MacosGroupKillAttempt::Done => Ok(()),
                MacosGroupKillAttempt::Transient(error) | MacosGroupKillAttempt::Fatal(error) => {
                    Err(error)
                }
            }
        }

        #[cfg(not(target_os = "macos"))]
        fn kill_process_group(&self) -> io::Result<()> {
            if self.reaped {
                return Ok(());
            }
            let Some(neg_pgid) = self.pgid.checked_neg() else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("probe process group {} cannot be negated", self.pgid),
                ));
            };
            let rc = unsafe { libc::kill(neg_pgid, libc::SIGKILL) };
            if rc < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
            }
            Ok(())
        }

        #[cfg(target_os = "macos")]
        fn kill_process_group_bounded(&self, deadline: Instant) -> io::Result<()> {
            retry_macos_group_kill_until(deadline, || self.try_kill_process_group_once())
        }

        #[cfg(not(target_os = "macos"))]
        fn kill_process_group_bounded(&self, _deadline: Instant) -> io::Result<()> {
            self.kill_process_group()
        }

        fn has_exited_without_reap(&self) -> io::Result<bool> {
            if self.reaped {
                return Ok(true);
            }
            child_exited_without_reap(self.pgid)
        }

        fn reap_bounded(&mut self, wait_timeout: Duration) -> io::Result<ExitStatus> {
            let status = wait_for_child_exit_bounded(&mut self.child, wait_timeout)?;
            self.reaped = true;
            Ok(status)
        }

        fn abort_spawn_without_stdout(
            &mut self,
            sentinel_read: &OwnedFd,
            cause: BoundedProbeError,
            wait_timeout: Duration,
        ) -> BoundedProbeError {
            let mut process_errors: Vec<io::Error> = Vec::new();
            let mut process_op = "kill probe process group";
            let teardown_deadline = Instant::now() + wait_timeout;
            if !self.reaped {
                if let Err(error) = self.kill_process_group_bounded(teardown_deadline) {
                    process_errors.push(error);
                }
                if let Err(error) = self.child.kill() {
                    if error.kind() != io::ErrorKind::InvalidInput
                        && error.raw_os_error() != Some(libc::ESRCH)
                    {
                        if process_errors.is_empty() {
                            process_op = "kill probe child";
                        }
                        process_errors.push(error);
                    }
                }
            }
            let mut closed_stdout = true;
            let mut sentinel_eof = false;
            let pipe_timeout = teardown_deadline.saturating_duration_since(Instant::now());
            let pipe_teardown = wait_for_unix_pipes_closed(
                None,
                &mut closed_stdout,
                Some(sentinel_read),
                &mut sentinel_eof,
                pipe_timeout,
                || self.kill_process_group_bounded(teardown_deadline),
            );
            if !self.reaped {
                if let Err(error) = self.reap_bounded(wait_timeout) {
                    if process_errors.is_empty() {
                        process_op = "reap probe child";
                    }
                    process_errors.push(error);
                }
            }
            let process_teardown = match combine_io_errors(process_errors) {
                Some(error) => Err((process_op, error)),
                None => Ok(()),
            };
            match finalize_teardown_outcome(cause, process_teardown, pipe_teardown) {
                Ok(_) => unreachable!(),
                Err(error) => error,
            }
        }
    }

    impl Drop for SupervisedUnixChild {
        fn drop(&mut self) {
            if !self.reaped {
                let _ = self.kill_process_group();
                let _ = self.child.kill();
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    self.reaped = true;
                }
            }
        }
    }

    enum ReadProgress {
        Pending,
        Eof,
        Exceeded,
    }

    fn drain_stdout_nonblocking(
        stdout: &mut ChildStdout,
        output: &mut Vec<u8>,
        max_bytes: usize,
    ) -> io::Result<ReadProgress> {
        let mut chunk = [0u8; 4096];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => return Ok(ReadProgress::Eof),
                Ok(count) => {
                    if output.len().saturating_add(count) > max_bytes {
                        return Ok(ReadProgress::Exceeded);
                    }
                    output.extend_from_slice(&chunk[..count]);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    return Ok(ReadProgress::Pending);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn drain_fd_discard_nonblocking(fd: RawFd) -> io::Result<bool> {
        let mut chunk = [0u8; 4096];
        for _ in 0..MAX_DISCARD_CHUNKS_PER_TICK {
            let rc = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if rc == 0 {
                return Ok(true);
            }
            if rc > 0 {
                continue;
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::WouldBlock {
                return Ok(false);
            }
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        Ok(false)
    }

    fn poll_fds(fds: &mut [libc::pollfd], wait: Duration) -> io::Result<()> {
        if fds.is_empty() {
            return Ok(());
        }
        let nfds = libc::nfds_t::try_from(fds.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many poll fds"))?;
        let timeout_ms = if wait.is_zero() {
            0
        } else {
            libc::c_int::try_from(wait.as_millis().max(1)).unwrap_or(libc::c_int::MAX)
        };
        loop {
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), nfds, timeout_ms) };
            if rc >= 0 {
                for entry in fds.iter() {
                    if entry.revents & libc::POLLNVAL != 0 {
                        return Err(io::Error::from_raw_os_error(libc::EBADF));
                    }
                }
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
    }

    fn drain_unix_teardown_pipes_once(
        stdout_fd: Option<RawFd>,
        stdout_eof: &mut bool,
        sentinel_fd: Option<RawFd>,
        sentinel_eof: &mut bool,
    ) -> Result<bool, TeardownFailure> {
        if !*stdout_eof {
            if let Some(fd) = stdout_fd {
                match drain_fd_discard_nonblocking(fd) {
                    Ok(true) => *stdout_eof = true,
                    Ok(false) => {}
                    Err(error) => {
                        return Err(TeardownFailure {
                            operation: "drain probe stdout during teardown",
                            cleanup: error,
                            original_cause: None,
                        });
                    }
                }
            } else {
                *stdout_eof = true;
            }
        }
        if !*sentinel_eof {
            if let Some(fd) = sentinel_fd {
                match drain_fd_discard_nonblocking(fd) {
                    Ok(true) => *sentinel_eof = true,
                    Ok(false) => {}
                    Err(error) => {
                        return Err(TeardownFailure {
                            operation: "drain probe sentinel during teardown",
                            cleanup: error,
                            original_cause: None,
                        });
                    }
                }
            } else {
                *sentinel_eof = true;
            }
        }
        Ok(*stdout_eof && *sentinel_eof)
    }

    pub(super) fn wait_for_unix_pipes_closed(
        stdout: Option<&mut ChildStdout>,
        stdout_eof: &mut bool,
        sentinel: Option<&OwnedFd>,
        sentinel_eof: &mut bool,
        timeout: Duration,
        mut terminate_remaining: impl FnMut() -> io::Result<()>,
    ) -> Result<(), TeardownFailure> {
        let stdout_fd = stdout.map(|pipe| pipe.as_raw_fd());
        let sentinel_fd = sentinel.map(AsRawFd::as_raw_fd);
        let deadline = Instant::now() + timeout;

        loop {
            if drain_unix_teardown_pipes_once(stdout_fd, stdout_eof, sentinel_fd, sentinel_eof)? {
                return Ok(());
            }

            terminate_remaining().map_err(|cleanup| TeardownFailure {
                operation: "terminate remaining probe group members",
                cleanup,
                original_cause: None,
            })?;

            let now = Instant::now();
            if now >= deadline {
                if drain_unix_teardown_pipes_once(stdout_fd, stdout_eof, sentinel_fd, sentinel_eof)?
                {
                    return Ok(());
                }
                let open_streams = match (!*stdout_eof, !*sentinel_eof) {
                    (true, true) => "stdout and sentinel pipes",
                    (true, false) => "stdout pipe",
                    (false, true) => "process-group sentinel pipe",
                    (false, false) => unreachable!(),
                };
                return Err(TeardownFailure {
                    operation: "verify probe pipe holders exited",
                    cleanup: io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "probe {open_streams} remained open after {} ms teardown wait",
                            timeout.as_millis()
                        ),
                    ),
                    original_cause: None,
                });
            }

            let mut entries = [
                libc::pollfd {
                    fd: -1,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: -1,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let mut count = 0usize;
            if let Some(fd) = stdout_fd.filter(|_| !*stdout_eof) {
                entries[count].fd = fd;
                count += 1;
            }
            if let Some(fd) = sentinel_fd.filter(|_| !*sentinel_eof) {
                entries[count].fd = fd;
                count += 1;
            }
            let remaining = deadline.saturating_duration_since(now);
            if let Err(error) = poll_fds(&mut entries[..count], POLL_INTERVAL.min(remaining)) {
                return Err(TeardownFailure {
                    operation: "poll probe pipes during teardown",
                    cleanup: error,
                    original_cause: None,
                });
            }
        }
    }

    #[derive(Clone, Copy)]
    struct TeardownTimeouts {
        wait: Duration,
        reader: Duration,
    }

    struct UnixProbePipes {
        stdout: ChildStdout,
        stdout_eof: bool,
        sentinel_read: OwnedFd,
        sentinel_eof: bool,
    }

    fn abort_unix_probe(
        supervised: &mut SupervisedUnixChild,
        pipes: &mut UnixProbePipes,
        cause: BoundedProbeError,
        timeouts: TeardownTimeouts,
    ) -> Result<BoundedProbeOutput, BoundedProbeError> {
        let mut process_errors: Vec<io::Error> = Vec::new();
        let mut process_op = "kill probe process group";
        let pipe_deadline = Instant::now() + timeouts.reader;
        if let Err(error) = supervised.kill_process_group_bounded(pipe_deadline) {
            process_errors.push(error);
        }
        if let Err(error) = supervised.child.kill() {
            if error.kind() != io::ErrorKind::InvalidInput
                && error.raw_os_error() != Some(libc::ESRCH)
            {
                if process_errors.is_empty() {
                    process_op = "kill probe child";
                }
                process_errors.push(error);
            }
        }
        let pipe_timeout = pipe_deadline.saturating_duration_since(Instant::now());
        let pipe_teardown = wait_for_unix_pipes_closed(
            Some(&mut pipes.stdout),
            &mut pipes.stdout_eof,
            Some(&pipes.sentinel_read),
            &mut pipes.sentinel_eof,
            pipe_timeout,
            || supervised.kill_process_group_bounded(pipe_deadline),
        );
        if let Err(error) = supervised.reap_bounded(timeouts.wait) {
            if process_errors.is_empty() {
                process_op = "reap probe child";
            }
            process_errors.push(error);
        }
        let process_teardown = match combine_io_errors(process_errors) {
            Some(error) => Err((process_op, error)),
            None => Ok(()),
        };
        finalize_teardown_outcome(cause, process_teardown, pipe_teardown)
    }

    fn run_spawned_unix_probe(
        mut supervised: SupervisedUnixChild,
        mut pipes: UnixProbePipes,
        timeout: Duration,
        max_stdout_bytes: usize,
        timeouts: TeardownTimeouts,
    ) -> Result<BoundedProbeOutput, BoundedProbeError> {
        let mut stdout_buf = Vec::new();
        let mut child_exited = false;
        let started = Instant::now();

        loop {
            if !pipes.stdout_eof {
                match drain_stdout_nonblocking(&mut pipes.stdout, &mut stdout_buf, max_stdout_bytes)
                {
                    Ok(ReadProgress::Pending) => {}
                    Ok(ReadProgress::Eof) => pipes.stdout_eof = true,
                    Ok(ReadProgress::Exceeded) => {
                        return abort_unix_probe(
                            &mut supervised,
                            &mut pipes,
                            BoundedProbeError::OutputLimitExceeded {
                                stream: "stdout",
                                limit: max_stdout_bytes,
                            },
                            timeouts,
                        );
                    }
                    Err(error) => {
                        return abort_unix_probe(
                            &mut supervised,
                            &mut pipes,
                            BoundedProbeError::ReadError {
                                stream: "stdout",
                                error,
                            },
                            timeouts,
                        );
                    }
                }
            }

            if !pipes.sentinel_eof
                && matches!(
                    drain_fd_discard_nonblocking(pipes.sentinel_read.as_raw_fd()),
                    Ok(true)
                )
            {
                pipes.sentinel_eof = true;
            }

            if !child_exited {
                match supervised.has_exited_without_reap() {
                    Ok(true) => child_exited = true,
                    Ok(false) => {}
                    Err(error) => {
                        return abort_unix_probe(
                            &mut supervised,
                            &mut pipes,
                            BoundedProbeError::Wait(error),
                            timeouts,
                        );
                    }
                }
            }

            if pipes.stdout_eof && child_exited {
                let mut cleanup_errors: Vec<io::Error> = Vec::new();
                let mut cleanup_op = "drain probe process group after exit";
                let teardown_deadline = Instant::now() + timeouts.wait;

                if let Err(error) = supervised.kill_process_group_bounded(teardown_deadline) {
                    cleanup_op = "kill probe process group after exit";
                    cleanup_errors.push(error);
                }

                let mut closed_stdout = true;
                let pipe_timeout = teardown_deadline.saturating_duration_since(Instant::now());
                if let Err(failure) = wait_for_unix_pipes_closed(
                    None,
                    &mut closed_stdout,
                    Some(&pipes.sentinel_read),
                    &mut pipes.sentinel_eof,
                    pipe_timeout,
                    || supervised.kill_process_group_bounded(teardown_deadline),
                ) {
                    cleanup_errors.push(failure.cleanup);
                }

                let status = match supervised.reap_bounded(timeouts.wait) {
                    Ok(status) => Some(status),
                    Err(error) => {
                        if cleanup_errors.is_empty() {
                            cleanup_op = "reap probe child after exit";
                        }
                        cleanup_errors.push(error);
                        None
                    }
                };

                if let Some(cleanup) = combine_io_errors(cleanup_errors) {
                    return Err(BoundedProbeError::Cleanup(TeardownFailure {
                        operation: cleanup_op,
                        cleanup,
                        original_cause: None,
                    }));
                }

                return Ok(BoundedProbeOutput {
                    status: status.expect("reap succeeded without cleanup error"),
                    stdout: stdout_buf,
                });
            }

            if started.elapsed() >= timeout {
                return abort_unix_probe(
                    &mut supervised,
                    &mut pipes,
                    BoundedProbeError::Timeout(timeout),
                    timeouts,
                );
            }

            let remaining = timeout.saturating_sub(started.elapsed());
            let wait = POLL_INTERVAL.min(remaining);
            if !pipes.stdout_eof {
                let mut fds = [libc::pollfd {
                    fd: pipes.stdout.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                }];
                if let Err(error) = poll_fds(&mut fds, wait) {
                    return abort_unix_probe(
                        &mut supervised,
                        &mut pipes,
                        BoundedProbeError::ReadError {
                            stream: "stdout",
                            error,
                        },
                        timeouts,
                    );
                }
            } else {
                thread::sleep(wait);
            }
        }
    }

    pub(super) fn run_unix(
        program: &Path,
        args: &[&str],
        timeout: Duration,
        max_stdout_bytes: usize,
        teardown_wait_timeout: Duration,
        teardown_reader_timeout: Duration,
    ) -> Result<BoundedProbeOutput, BoundedProbeError> {
        let (supervised, stdout, sentinel_read) =
            SupervisedUnixChild::spawn(program, args, teardown_wait_timeout)?;
        let timeouts = TeardownTimeouts {
            wait: teardown_wait_timeout,
            reader: teardown_reader_timeout,
        };
        let pipes = UnixProbePipes {
            stdout,
            stdout_eof: false,
            sentinel_read,
            sentinel_eof: false,
        };
        run_spawned_unix_probe(supervised, pipes, timeout, max_stdout_bytes, timeouts)
    }

    #[cfg(test)]
    pub(super) fn read_positive_pid_file(path: &Path) -> Option<libc::pid_t> {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| text.trim().parse::<libc::pid_t>().ok())
            .filter(|pid| *pid > 0)
    }

    #[cfg(test)]
    #[derive(Clone, Copy)]
    pub(super) struct ReadyProbeLimits {
        pub(super) ready_timeout: Duration,
        pub(super) timeout: Duration,
        pub(super) max_stdout_bytes: usize,
        pub(super) teardown_wait_timeout: Duration,
        pub(super) teardown_reader_timeout: Duration,
    }

    #[cfg(test)]
    pub(super) struct ReadyProbeOutcome {
        pub(super) ready_at: Option<Instant>,
        pub(super) result: Result<BoundedProbeOutput, BoundedProbeError>,
    }

    #[cfg(test)]
    pub(super) fn run_unix_after_ready_file(
        program: &Path,
        args: &[&str],
        ready_file: &Path,
        limits: ReadyProbeLimits,
    ) -> ReadyProbeOutcome {
        let (mut supervised, stdout, sentinel_read) =
            match SupervisedUnixChild::spawn(program, args, limits.teardown_wait_timeout) {
                Ok(spawned) => spawned,
                Err(error) => {
                    return ReadyProbeOutcome {
                        ready_at: None,
                        result: Err(error),
                    };
                }
            };
        let timeouts = TeardownTimeouts {
            wait: limits.teardown_wait_timeout,
            reader: limits.teardown_reader_timeout,
        };
        let mut pipes = UnixProbePipes {
            stdout,
            stdout_eof: false,
            sentinel_read,
            sentinel_eof: false,
        };
        let ready_deadline = Instant::now() + limits.ready_timeout;
        let ready_cause = loop {
            if read_positive_pid_file(ready_file).is_some() {
                let ready_at = Instant::now();
                let result = run_spawned_unix_probe(
                    supervised,
                    pipes,
                    limits.timeout,
                    limits.max_stdout_bytes,
                    timeouts,
                );
                return ReadyProbeOutcome {
                    ready_at: Some(ready_at),
                    result,
                };
            }
            match supervised.has_exited_without_reap() {
                Ok(true) => {
                    if read_positive_pid_file(ready_file).is_some() {
                        continue;
                    }
                    break BoundedProbeError::Wait(io::Error::other(format!(
                        "probe fixture exited before publishing ready file {}",
                        ready_file.display()
                    )));
                }
                Ok(false) => {}
                Err(error) => break BoundedProbeError::Wait(error),
            }
            let now = Instant::now();
            if now >= ready_deadline {
                if read_positive_pid_file(ready_file).is_some() {
                    continue;
                }
                break BoundedProbeError::Wait(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "probe fixture did not publish ready file {} within {} ms",
                        ready_file.display(),
                        limits.ready_timeout.as_millis()
                    ),
                ));
            }
            thread::sleep(POLL_INTERVAL.min(ready_deadline.saturating_duration_since(now)));
        };
        ReadyProbeOutcome {
            ready_at: None,
            result: abort_unix_probe(&mut supervised, &mut pipes, ready_cause, timeouts),
        }
    }
    #[cfg(all(test, target_os = "macos"))]
    mod macos_tests {
        use super::*;

        #[test]
        fn retained_zombie_group_is_distinguished_from_a_live_member_before_reaping() {
            let (mut child, _stdout, _sentinel) = SupervisedUnixChild::spawn(
                Path::new("/bin/sleep"),
                &["10"],
                Duration::from_secs(2),
            )
            .unwrap();
            assert_eq!(
                verify_macos_group_has_only_exited_members(child.pgid)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::PermissionDenied,
            );
            child.kill_process_group().unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !child.has_exited_without_reap().unwrap() {
                assert!(Instant::now() < deadline, "owned probe did not exit");
                thread::sleep(POLL_INTERVAL);
            }
            verify_macos_group_has_only_exited_members(child.pgid).unwrap();
            child.kill_process_group().unwrap();
            assert!(!child.reaped);
            child.reap_bounded(Duration::from_secs(2)).unwrap();
        }

        #[test]
        fn macos_group_kill_retry_converges_and_fails_closed_at_deadline() {
            let mut transient_attempts = 0usize;
            retry_macos_group_kill_until(Instant::now() + Duration::from_secs(1), || {
                transient_attempts += 1;
                if transient_attempts < 3 {
                    MacosGroupKillAttempt::Transient(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "cannot prove process 42 in retained probe group 42 exited: status=2",
                    ))
                } else {
                    MacosGroupKillAttempt::Done
                }
            })
            .expect("transient exit transition must succeed once group proof converges");
            assert_eq!(transient_attempts, 3);

            let mut persistent_attempts = 0usize;
            let started = Instant::now();
            let persistent_err =
                retry_macos_group_kill_until(Instant::now() + Duration::from_millis(40), || {
                    persistent_attempts += 1;
                    MacosGroupKillAttempt::Transient(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "cannot prove process 42 in retained probe group 42 exited: status=2",
                    ))
                })
                .expect_err("persistent non-zombie member must fail closed at deadline");
            assert_eq!(persistent_err.kind(), io::ErrorKind::PermissionDenied);
            assert!(
                persistent_err.to_string().contains("status=2"),
                "{persistent_err}"
            );
            assert!(persistent_attempts >= 2);
            assert!(started.elapsed() < Duration::from_secs(1));

            let mut fatal_attempts = 0usize;
            let fatal_err =
                retry_macos_group_kill_until(Instant::now() + Duration::from_secs(1), || {
                    fatal_attempts += 1;
                    MacosGroupKillAttempt::Fatal(io::Error::from_raw_os_error(libc::EINVAL))
                })
                .expect_err("fatal signal error must fail immediately without retrying");
            assert_eq!(fatal_err.raw_os_error(), Some(libc::EINVAL));
            assert_eq!(fatal_attempts, 1);
        }

        #[test]
        fn macos_immediate_bounded_recheck_after_group_kill_converges_and_retains_ownership() {
            for attempt in 0..16 {
                let (mut child, _stdout, _sentinel) = SupervisedUnixChild::spawn(
                    Path::new("/bin/sleep"),
                    &["10"],
                    Duration::from_secs(2),
                )
                .unwrap();
                assert_eq!(
                    verify_macos_group_has_only_exited_members(child.pgid)
                        .unwrap_err()
                        .kind(),
                    io::ErrorKind::PermissionDenied,
                );
                let deadline = Instant::now() + Duration::from_secs(2);
                child
                    .kill_process_group_bounded(deadline)
                    .unwrap_or_else(|e| panic!("initial kill attempt {attempt} failed: {e}"));
                child
                    .kill_process_group_bounded(deadline)
                    .unwrap_or_else(|e| panic!("immediate recheck attempt {attempt} failed: {e}"));
                let exit_deadline = Instant::now() + Duration::from_secs(2);
                while !child.has_exited_without_reap().unwrap() {
                    assert!(
                        Instant::now() < exit_deadline,
                        "owned probe attempt {attempt} did not reach exited state"
                    );
                    thread::sleep(POLL_INTERVAL);
                }
                child
                    .kill_process_group_bounded(Instant::now() + Duration::from_secs(2))
                    .unwrap_or_else(|e| panic!("post-exit proof attempt {attempt} failed: {e}"));
                assert!(!child.reaped);
                child.reap_bounded(Duration::from_secs(2)).unwrap();
            }
        }
    }
}

#[cfg(windows)]
mod windows_probe {
    use super::{
        combine_io_errors, finalize_teardown_outcome, wait_for_child_exit_bounded,
        BoundedProbeError, BoundedProbeOutput, TeardownFailure, POLL_INTERVAL,
    };
    use std::io::{self, Read};
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt as _;
    use std::path::Path;
    use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
    use std::ptr::{null, null_mut};
    use std::thread;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_BAD_LENGTH, ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF,
        ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NO_MORE_FILES, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
        JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    #[cfg(test)]
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenThread, ResumeThread, WaitForSingleObject, CREATE_NO_WINDOW,
        CREATE_SUSPENDED, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        THREAD_SUSPEND_RESUME,
    };

    const MAX_READ_CHUNKS_PER_TICK: usize = 64;
    const MAX_DISCARD_CHUNKS_PER_TICK: usize = 16;
    const MAX_TRACKED_JOB_PROCESSES: usize = 1024;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum ReadProgress {
        Pending,
        MoreAvailable,
        Eof,
        Exceeded,
    }

    fn is_windows_pipe_eof(error: &io::Error) -> bool {
        matches!(
            error.raw_os_error(),
            Some(code) if code == ERROR_BROKEN_PIPE as i32 || code == ERROR_HANDLE_EOF as i32
        )
    }

    fn peek_pipe_available(handle: HANDLE) -> io::Result<Option<usize>> {
        let mut available: u32 = 0;
        let ok = unsafe {
            PeekNamedPipe(
                handle,
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        };
        if ok != 0 {
            return Ok(Some(usize::try_from(available).unwrap_or(usize::MAX)));
        }
        let error = io::Error::last_os_error();
        if is_windows_pipe_eof(&error) {
            Ok(None)
        } else {
            Err(error)
        }
    }

    pub(super) fn drain_pipe_nonblocking<R: Read + AsRawHandle>(
        pipe: &mut R,
        output: &mut Vec<u8>,
        max_bytes: usize,
    ) -> io::Result<ReadProgress> {
        let mut chunk = [0u8; 4096];
        for _ in 0..MAX_READ_CHUNKS_PER_TICK {
            let Some(available) = peek_pipe_available(pipe.as_raw_handle().cast())? else {
                return Ok(ReadProgress::Eof);
            };
            if available == 0 {
                return Ok(ReadProgress::Pending);
            }
            if output.len().saturating_add(available) > max_bytes {
                return Ok(ReadProgress::Exceeded);
            }
            let to_read = available.min(chunk.len());
            match pipe.read(&mut chunk[..to_read]) {
                Ok(0) => return Ok(ReadProgress::Eof),
                Ok(count) => {
                    if output.len().saturating_add(count) > max_bytes {
                        return Ok(ReadProgress::Exceeded);
                    }
                    output.extend_from_slice(&chunk[..count]);
                }
                Err(error) if is_windows_pipe_eof(&error) => return Ok(ReadProgress::Eof),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(ReadProgress::MoreAvailable)
    }

    fn drain_pipe_discard_nonblocking<R: Read + AsRawHandle>(pipe: &mut R) -> io::Result<bool> {
        let mut chunk = [0u8; 4096];
        for _ in 0..MAX_DISCARD_CHUNKS_PER_TICK {
            let Some(available) = peek_pipe_available(pipe.as_raw_handle().cast())? else {
                return Ok(true);
            };
            if available == 0 {
                return Ok(false);
            }
            let to_read = available.min(chunk.len());
            match pipe.read(&mut chunk[..to_read]) {
                Ok(0) => return Ok(true),
                Ok(_) => continue,
                Err(error) if is_windows_pipe_eof(&error) => return Ok(true),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }

    pub(super) fn wait_for_windows_pipe_closed<R: Read + AsRawHandle>(
        stdout: &mut R,
        stdout_eof: &mut bool,
        timeout: Duration,
    ) -> Result<(), TeardownFailure> {
        if *stdout_eof {
            return Ok(());
        }
        let deadline = Instant::now() + timeout;
        loop {
            match drain_pipe_discard_nonblocking(stdout) {
                Ok(true) => {
                    *stdout_eof = true;
                    return Ok(());
                }
                Ok(false) => {}
                Err(error) => {
                    return Err(TeardownFailure {
                        operation: "drain probe stdout during teardown",
                        cleanup: error,
                        original_cause: None,
                    });
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(TeardownFailure {
                    operation: "verify probe pipe holders exited",
                    cleanup: io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "probe stdout pipe remained open after {} ms teardown wait",
                            timeout.as_millis()
                        ),
                    ),
                    original_cause: None,
                });
            }
            let remaining = deadline.saturating_duration_since(now);
            thread::sleep(POLL_INTERVAL.min(remaining));
        }
    }

    #[cfg(test)]
    pub(super) fn create_test_pipe() -> io::Result<(std::fs::File, std::fs::File)> {
        use std::os::windows::io::FromRawHandle as _;

        let mut read_handle: HANDLE = null_mut();
        let mut write_handle: HANDLE = null_mut();
        let ok = unsafe { CreatePipe(&mut read_handle, &mut write_handle, null(), 0) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let read_file = unsafe { std::fs::File::from_raw_handle(read_handle.cast()) };
        let write_file = unsafe { std::fs::File::from_raw_handle(write_handle.cast()) };
        Ok((read_file, write_file))
    }

    struct ProcessHandle(HANDLE);

    impl Drop for ProcessHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct WindowsJob {
        handle: HANDLE,
    }

    impl WindowsJob {
        fn create_kill_on_close() -> io::Result<Self> {
            let handle = unsafe { CreateJobObjectW(null(), null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self { handle };
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                .map_err(|_| io::Error::other("job limit structure size does not fit in u32"))?;
            let configured = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size,
                )
            };
            if configured == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }

        fn assign_process(&self, process: HANDLE) -> io::Result<()> {
            let assigned = unsafe { AssignProcessToJobObject(self.handle, process) };
            if assigned == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }

        fn query_active_processes(&self) -> io::Result<u32> {
            let size = u32::try_from(size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>())
                .map_err(|_| io::Error::other("job accounting size does not fit in u32"))?;
            let mut accounting: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { zeroed() };
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JobObjectBasicAccountingInformation,
                    (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size,
                    null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(accounting.ActiveProcesses)
        }

        fn query_process_ids(&self) -> io::Result<Vec<u32>> {
            let list_offset = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
            let mut capacity = 64usize;
            loop {
                let pids_bytes = capacity
                    .checked_mul(size_of::<usize>())
                    .ok_or_else(|| io::Error::other("Windows job process-list size overflows"))?;
                let required_bytes = list_offset.checked_add(pids_bytes).ok_or_else(|| {
                    io::Error::other("Windows job process-list buffer size overflows")
                })?;
                let buffer_bytes = required_bytes.max(size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>());
                let buffer_len = u32::try_from(buffer_bytes)
                    .map_err(|_| io::Error::other("Windows job process-list size exceeds u32"))?;
                let elem_count =
                    buffer_bytes.div_ceil(size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>());
                let zero_entry: JOBOBJECT_BASIC_PROCESS_ID_LIST = unsafe { zeroed() };
                let mut storage = vec![zero_entry; elem_count];

                let ok = unsafe {
                    QueryInformationJobObject(
                        self.handle,
                        JobObjectBasicProcessIdList,
                        storage.as_mut_ptr().cast(),
                        buffer_len,
                        null_mut(),
                    )
                };
                let assigned = storage[0].NumberOfAssignedProcesses as usize;
                let listed = storage[0].NumberOfProcessIdsInList as usize;
                if ok == 0 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() == Some(ERROR_MORE_DATA as i32) {
                        if capacity >= MAX_TRACKED_JOB_PROCESSES
                            || assigned > MAX_TRACKED_JOB_PROCESSES
                        {
                            return Err(io::Error::other(format!(
                                "Windows probe job process list exceeds inspection bound (assigned={assigned}, limit={MAX_TRACKED_JOB_PROCESSES})"
                            )));
                        }
                        capacity = assigned
                            .max(capacity.saturating_mul(2))
                            .min(MAX_TRACKED_JOB_PROCESSES);
                        continue;
                    }
                    return Err(error);
                }
                if listed < assigned {
                    if capacity >= MAX_TRACKED_JOB_PROCESSES || assigned > MAX_TRACKED_JOB_PROCESSES
                    {
                        return Err(io::Error::other(format!(
                            "Windows probe job process list was truncated (listed={listed}, assigned={assigned})"
                        )));
                    }
                    capacity = assigned
                        .max(capacity.saturating_mul(2))
                        .min(MAX_TRACKED_JOB_PROCESSES);
                    continue;
                }
                if listed > capacity {
                    return Err(io::Error::other(format!(
                        "Windows probe job reported {listed} PIDs exceeding buffer capacity {capacity}"
                    )));
                }
                let mut raw_pids = vec![0usize; listed];
                if listed > 0 {
                    let copy_bytes = listed * size_of::<usize>();
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            storage.as_ptr().cast::<u8>().add(list_offset),
                            raw_pids.as_mut_ptr().cast::<u8>(),
                            copy_bytes,
                        );
                    }
                }
                let mut pids = Vec::with_capacity(listed);
                for raw_pid in raw_pids {
                    let pid = u32::try_from(raw_pid).map_err(|_| {
                        io::Error::other(format!(
                            "Windows probe job member PID {raw_pid} does not fit in u32"
                        ))
                    })?;
                    if pid == 0 {
                        return Err(io::Error::other(
                            "Windows probe job reported invalid member PID 0",
                        ));
                    }
                    pids.push(pid);
                }
                return Ok(pids);
            }
        }

        fn open_owned_job_member(&self, pid: u32) -> io::Result<Option<ProcessHandle>> {
            let raw = unsafe {
                OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    pid,
                )
            };
            if raw.is_null() {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                    return Ok(None);
                }
                return Err(error);
            }
            let handle = ProcessHandle(raw);
            let mut in_job = 0i32;
            let checked = unsafe { IsProcessInJob(handle.0, self.handle, &mut in_job) };
            if checked == 0 {
                return Err(io::Error::last_os_error());
            }
            if in_job == 0 {
                return Ok(None);
            }
            Ok(Some(handle))
        }

        fn collect_unsignaled_members(
            &self,
            tracked: &mut Vec<(u32, ProcessHandle)>,
            last_inspect_error: &mut Option<io::Error>,
        ) -> io::Result<(usize, usize)> {
            let pids = self.query_process_ids()?;
            let mut added = 0usize;
            let mut uninspected = 0usize;
            for pid in pids {
                if tracked.iter().any(|(existing, _)| *existing == pid) {
                    continue;
                }
                match self.open_owned_job_member(pid) {
                    Ok(None) => {}
                    Ok(Some(handle)) => {
                        let state = unsafe { WaitForSingleObject(handle.0, 0) };
                        match state {
                            WAIT_OBJECT_0 => {}
                            WAIT_TIMEOUT => {
                                if tracked.len() >= MAX_TRACKED_JOB_PROCESSES {
                                    return Err(io::Error::other(format!(
                                        "Windows probe job exceeded tracked handle limit ({MAX_TRACKED_JOB_PROCESSES})"
                                    )));
                                }
                                tracked.push((pid, handle));
                                added += 1;
                            }
                            WAIT_FAILED => {
                                return Err(io::Error::last_os_error());
                            }
                            other => {
                                return Err(io::Error::other(format!(
                                    "unexpected WaitForSingleObject status {other} for Windows probe member {pid}"
                                )));
                            }
                        }
                    }
                    Err(error) => {
                        *last_inspect_error = Some(error);
                        uninspected += 1;
                    }
                }
            }
            Ok((added, uninspected))
        }

        fn wait_until_drained(
            &self,
            deadline: Instant,
            tracked: &mut Vec<(u32, ProcessHandle)>,
            last_inspect_error: &mut Option<io::Error>,
        ) -> io::Result<()> {
            loop {
                let (added, mut uninspected) =
                    self.collect_unsignaled_members(tracked, last_inspect_error)?;
                if added > 0 {
                    let terminated = unsafe { TerminateJobObject(self.handle, 1) };
                    if terminated == 0 {
                        return Err(io::Error::last_os_error());
                    }
                }

                let mut removed_any = false;
                let mut index = 0usize;
                while index < tracked.len() {
                    let (pid, handle) = &tracked[index];
                    let pid = *pid;
                    let state = unsafe { WaitForSingleObject(handle.0, 0) };
                    match state {
                        WAIT_OBJECT_0 => {
                            tracked.swap_remove(index);
                            removed_any = true;
                        }
                        WAIT_TIMEOUT => {
                            index += 1;
                        }
                        WAIT_FAILED => {
                            return Err(io::Error::last_os_error());
                        }
                        other => {
                            return Err(io::Error::other(format!(
                                "unexpected WaitForSingleObject status {other} for Windows probe descendant {pid}"
                            )));
                        }
                    }
                }

                if removed_any && tracked.is_empty() {
                    let (recheck_added, recheck_uninspected) =
                        self.collect_unsignaled_members(tracked, last_inspect_error)?;
                    if recheck_added > 0 {
                        let terminated = unsafe { TerminateJobObject(self.handle, 1) };
                        if terminated == 0 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    uninspected = recheck_uninspected;
                }

                let active = self.query_active_processes()?;
                if active == 0 && tracked.is_empty() && uninspected == 0 {
                    return Ok(());
                }

                let now = Instant::now();
                if now >= deadline {
                    let detail = match last_inspect_error.as_ref() {
                        Some(error) => format!(" (last member inspect error: {error})"),
                        None => String::new(),
                    };
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "Windows probe job did not drain before deadline: active={active}, unsignaled_handles={}, uninspected_members={uninspected}{detail}",
                            tracked.len(),
                        ),
                    ));
                }

                let remaining = deadline.saturating_duration_since(now);
                let wait = POLL_INTERVAL.min(remaining);
                if let Some((_, handle)) = tracked.first() {
                    let wait_ms = u32::try_from(wait.as_millis().max(1)).unwrap_or(u32::MAX - 1);
                    let state = unsafe { WaitForSingleObject(handle.0, wait_ms) };
                    if state == WAIT_FAILED {
                        return Err(io::Error::last_os_error());
                    }
                } else {
                    thread::sleep(wait);
                }
            }
        }

        fn terminate_and_close(&mut self, wait_timeout: Duration) -> io::Result<()> {
            if self.handle.is_null() {
                return Ok(());
            }
            let deadline = Instant::now() + wait_timeout;
            let mut errors: Vec<io::Error> = Vec::new();
            let mut tracked: Vec<(u32, ProcessHandle)> = Vec::new();
            let mut last_inspect_error: Option<io::Error> = None;

            if let Err(error) =
                self.collect_unsignaled_members(&mut tracked, &mut last_inspect_error)
            {
                errors.push(error);
            }

            let terminated = unsafe { TerminateJobObject(self.handle, 1) };
            if terminated == 0 {
                errors.push(io::Error::last_os_error());
            }
            if let Err(error) =
                self.wait_until_drained(deadline, &mut tracked, &mut last_inspect_error)
            {
                errors.push(error);
            }
            drop(tracked);
            let closed = unsafe { CloseHandle(self.handle) };
            self.handle = null_mut();
            if closed == 0 {
                errors.push(io::Error::last_os_error());
            }
            match combine_io_errors(errors) {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }
    }

    impl Drop for WindowsJob {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    TerminateJobObject(self.handle, 1);
                    CloseHandle(self.handle);
                }
                self.handle = null_mut();
            }
        }
    }

    struct SnapshotGuard(HANDLE);

    impl Drop for SnapshotGuard {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    fn resume_suspended_process(pid: u32) -> io::Result<()> {
        let snapshot = {
            let mut attempts = 0u32;
            loop {
                let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
                if !raw.is_null() && raw != INVALID_HANDLE_VALUE {
                    break SnapshotGuard(raw);
                }
                let error = io::Error::last_os_error();
                attempts += 1;
                if error.raw_os_error() == Some(ERROR_BAD_LENGTH as i32) && attempts < 8 {
                    continue;
                }
                return Err(error);
            }
        };
        let entry_size = u32::try_from(size_of::<THREADENTRY32>())
            .map_err(|_| io::Error::other("THREADENTRY32 size does not fit in u32"))?;
        let owner_end = u32::try_from(
            std::mem::offset_of!(THREADENTRY32, th32OwnerProcessID) + std::mem::size_of::<u32>(),
        )
        .map_err(|_| io::Error::other("THREADENTRY32 owner field offset does not fit in u32"))?;
        let mut entry: THREADENTRY32 = unsafe { zeroed() };
        entry.dwSize = entry_size;
        let mut ok = unsafe { Thread32First(snapshot.0, &mut entry) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut resumed = 0usize;
        while ok != 0 {
            if entry.dwSize >= owner_end && entry.th32OwnerProcessID == pid {
                let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if thread.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let previous = unsafe { ResumeThread(thread) };
                let resume_error = if previous == u32::MAX {
                    Some(io::Error::last_os_error())
                } else {
                    None
                };
                unsafe {
                    CloseHandle(thread);
                }
                if let Some(error) = resume_error {
                    return Err(error);
                }
                if previous > 0 {
                    resumed += 1;
                }
            }
            entry.dwSize = entry_size;
            ok = unsafe { Thread32Next(snapshot.0, &mut entry) };
        }
        let end_error = io::Error::last_os_error();
        if end_error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
            return Err(end_error);
        }
        if resumed == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no suspended thread found for probe child {pid}"),
            ));
        }
        Ok(())
    }

    fn kill_child_if_still_running(child: &mut Child) -> io::Result<()> {
        match child.try_wait() {
            Ok(Some(_)) => Ok(()),
            Ok(None) => match child.kill() {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(()),
                Err(error) => {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        Ok(())
                    } else {
                        Err(error)
                    }
                }
            },
            Err(error) => Err(error),
        }
    }

    fn reap_failed_windows_spawn(
        child: &mut Child,
        job: &mut WindowsJob,
        stage: &'static str,
        cause: io::Error,
        wait_timeout: Duration,
    ) -> BoundedProbeError {
        let mut cleanup_errors: Vec<io::Error> = Vec::new();
        let mut operation = "terminate probe Windows job after spawn error";
        let deadline = Instant::now() + wait_timeout;
        if let Err(error) = job.terminate_and_close(wait_timeout) {
            cleanup_errors.push(error);
        }
        if let Err(error) = kill_child_if_still_running(child) {
            if cleanup_errors.is_empty() {
                operation = "kill probe child after spawn error";
            }
            cleanup_errors.push(error);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if let Err(error) = wait_for_child_exit_bounded(child, remaining) {
            if cleanup_errors.is_empty() {
                operation = "reap probe child after spawn error";
            }
            cleanup_errors.push(error);
        }
        let spawn_cause = io::Error::new(cause.kind(), format!("{stage}: {cause}"));
        match combine_io_errors(cleanup_errors) {
            Some(cleanup) => BoundedProbeError::Cleanup(TeardownFailure {
                operation,
                cleanup,
                original_cause: Some(spawn_cause.to_string()),
            }),
            None => BoundedProbeError::Spawn(spawn_cause),
        }
    }

    struct SupervisedWindowsChild {
        child: Child,
        job: WindowsJob,
        exit_status: Option<ExitStatus>,
    }

    impl SupervisedWindowsChild {
        fn spawn(
            program: &Path,
            args: &[&str],
            teardown_wait_timeout: Duration,
        ) -> Result<Self, BoundedProbeError> {
            let mut job = WindowsJob::create_kill_on_close().map_err(BoundedProbeError::Spawn)?;
            let mut command = Command::new(program);
            command
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
            let mut child = command.spawn().map_err(BoundedProbeError::Spawn)?;
            if let Err(error) = job.assign_process(child.as_raw_handle().cast()) {
                return Err(reap_failed_windows_spawn(
                    &mut child,
                    &mut job,
                    "assign probe child to Windows job object",
                    error,
                    teardown_wait_timeout,
                ));
            }
            if let Err(error) = resume_suspended_process(child.id()) {
                return Err(reap_failed_windows_spawn(
                    &mut child,
                    &mut job,
                    "resume suspended probe child",
                    error,
                    teardown_wait_timeout,
                ));
            }
            Ok(Self {
                child,
                job,
                exit_status: None,
            })
        }

        fn try_wait_exit(&mut self) -> io::Result<Option<ExitStatus>> {
            if let Some(status) = self.exit_status {
                return Ok(Some(status));
            }
            let status = self.child.try_wait()?;
            if let Some(exited) = status {
                self.exit_status = Some(exited);
            }
            Ok(status)
        }

        fn terminate(&mut self, wait_timeout: Duration) -> Result<(), (&'static str, io::Error)> {
            let mut cleanup_errors: Vec<io::Error> = Vec::new();
            let mut operation = "terminate probe Windows job object";
            let deadline = Instant::now() + wait_timeout;
            if let Err(error) = self.job.terminate_and_close(wait_timeout) {
                cleanup_errors.push(error);
                let kill_result = if self.exit_status.is_none() {
                    kill_child_if_still_running(&mut self.child)
                } else {
                    Ok(())
                };
                if let Err(kill_error) = kill_result {
                    cleanup_errors.push(kill_error);
                }
            }
            if self.exit_status.is_none() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                match wait_for_child_exit_bounded(&mut self.child, remaining) {
                    Ok(status) => self.exit_status = Some(status),
                    Err(error) => {
                        if cleanup_errors.is_empty() {
                            operation = "reap probe child";
                        }
                        cleanup_errors.push(error);
                    }
                }
            }
            match combine_io_errors(cleanup_errors) {
                Some(error) => Err((operation, error)),
                None => Ok(()),
            }
        }

        fn close_on_exit(&mut self, wait_timeout: Duration) -> io::Result<()> {
            self.job.terminate_and_close(wait_timeout)
        }
    }

    #[derive(Clone, Copy)]
    struct TeardownTimeouts {
        wait: Duration,
        reader: Duration,
    }

    fn abort_windows_probe(
        supervised: &mut SupervisedWindowsChild,
        stdout: &mut ChildStdout,
        stdout_eof: &mut bool,
        cause: BoundedProbeError,
        timeouts: TeardownTimeouts,
    ) -> Result<BoundedProbeOutput, BoundedProbeError> {
        let process_teardown = supervised.terminate(timeouts.wait);
        let pipe_teardown = wait_for_windows_pipe_closed(stdout, stdout_eof, timeouts.reader);
        finalize_teardown_outcome(cause, process_teardown, pipe_teardown)
    }

    pub(super) fn run_windows(
        program: &Path,
        args: &[&str],
        timeout: Duration,
        max_stdout_bytes: usize,
        teardown_wait_timeout: Duration,
        teardown_reader_timeout: Duration,
    ) -> Result<BoundedProbeOutput, BoundedProbeError> {
        let mut supervised = SupervisedWindowsChild::spawn(program, args, teardown_wait_timeout)?;
        let timeouts = TeardownTimeouts {
            wait: teardown_wait_timeout,
            reader: teardown_reader_timeout,
        };
        let mut stdout = match supervised.child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                let process_teardown = supervised.terminate(timeouts.wait);
                return finalize_teardown_outcome(
                    BoundedProbeError::Spawn(io::Error::other("probe child stdout pipe missing")),
                    process_teardown,
                    Ok(()),
                );
            }
        };

        let mut stdout_buf = Vec::new();
        let mut stdout_eof = false;
        let started = Instant::now();

        loop {
            let mut more_available = false;
            if !stdout_eof {
                match drain_pipe_nonblocking(&mut stdout, &mut stdout_buf, max_stdout_bytes) {
                    Ok(ReadProgress::Pending) => {}
                    Ok(ReadProgress::MoreAvailable) => more_available = true,
                    Ok(ReadProgress::Eof) => stdout_eof = true,
                    Ok(ReadProgress::Exceeded) => {
                        return abort_windows_probe(
                            &mut supervised,
                            &mut stdout,
                            &mut stdout_eof,
                            BoundedProbeError::OutputLimitExceeded {
                                stream: "stdout",
                                limit: max_stdout_bytes,
                            },
                            timeouts,
                        );
                    }
                    Err(error) => {
                        return abort_windows_probe(
                            &mut supervised,
                            &mut stdout,
                            &mut stdout_eof,
                            BoundedProbeError::ReadError {
                                stream: "stdout",
                                error,
                            },
                            timeouts,
                        );
                    }
                }
            }

            let child_status = match supervised.try_wait_exit() {
                Ok(status) => status,
                Err(error) => {
                    return abort_windows_probe(
                        &mut supervised,
                        &mut stdout,
                        &mut stdout_eof,
                        BoundedProbeError::Wait(error),
                        timeouts,
                    );
                }
            };

            if let (true, Some(status)) = (stdout_eof, child_status) {
                if let Err(error) = supervised.close_on_exit(timeouts.wait) {
                    return Err(BoundedProbeError::Cleanup(TeardownFailure {
                        operation: "close supervised job after exit",
                        cleanup: error,
                        original_cause: None,
                    }));
                }
                return Ok(BoundedProbeOutput {
                    status,
                    stdout: stdout_buf,
                });
            }

            if started.elapsed() >= timeout {
                return abort_windows_probe(
                    &mut supervised,
                    &mut stdout,
                    &mut stdout_eof,
                    BoundedProbeError::Timeout(timeout),
                    timeouts,
                );
            }

            if !more_available {
                let remaining = timeout.saturating_sub(started.elapsed());
                thread::sleep(POLL_INTERVAL.min(remaining));
            }
        }
    }

    #[cfg(all(test, windows))]
    mod windows_tests {
        use super::*;

        #[test]
        fn windows_job_terminate_signals_held_member_handle_and_ignores_unrelated_pids() {
            let executable = std::env::current_exe().unwrap();
            for attempt in 0..8 {
                let mut supervised = SupervisedWindowsChild::spawn(
                    &executable,
                    &[
                        "--ignored",
                        "--exact",
                        "bounded_probe::tests::windows_sleeping_descendant_fixture",
                    ],
                    Duration::from_secs(2),
                )
                .unwrap_or_else(|error| {
                    panic!("attempt {attempt} failed spawning job fixture: {error}")
                });
                assert!(
                    supervised
                        .job
                        .open_owned_job_member(std::process::id())
                        .unwrap()
                        .is_none(),
                    "job member inspection must reject unrelated PIDs outside the owned job"
                );
                let held = supervised
                    .job
                    .open_owned_job_member(supervised.child.id())
                    .unwrap()
                    .expect("assigned probe process must belong to its Windows job");
                assert_eq!(
                    unsafe { WaitForSingleObject(held.0, 0) },
                    WAIT_TIMEOUT,
                    "attempt {attempt}: sleeping job member must be live before termination"
                );
                supervised.terminate(Duration::from_secs(2)).unwrap_or_else(
                    |(operation, error)| {
                        panic!("attempt {attempt} failed during {operation}: {error}")
                    },
                );
                assert_eq!(
                    unsafe { WaitForSingleObject(held.0, 0) },
                    WAIT_OBJECT_0,
                    "attempt {attempt}: held job member handle must be signaled before terminate returns"
                );
            }
        }
    }
}

pub fn run_bounded_stdout_command(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    max_stdout_bytes: usize,
) -> Result<BoundedProbeOutput, BoundedProbeError> {
    run_bounded_stdout_command_with_teardown_timeouts(
        program,
        args,
        timeout,
        max_stdout_bytes,
        TEARDOWN_WAIT_TIMEOUT,
        TEARDOWN_READER_TIMEOUT,
    )
}

#[cfg(unix)]
pub(crate) fn run_bounded_stdout_command_with_teardown_timeouts(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    max_stdout_bytes: usize,
    teardown_wait_timeout: Duration,
    teardown_reader_timeout: Duration,
) -> Result<BoundedProbeOutput, BoundedProbeError> {
    unix_probe::run_unix(
        program,
        args,
        timeout,
        max_stdout_bytes,
        teardown_wait_timeout,
        teardown_reader_timeout,
    )
}

#[cfg(windows)]
pub(crate) fn run_bounded_stdout_command_with_teardown_timeouts(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    max_stdout_bytes: usize,
    teardown_wait_timeout: Duration,
    teardown_reader_timeout: Duration,
) -> Result<BoundedProbeOutput, BoundedProbeError> {
    windows_probe::run_windows(
        program,
        args,
        timeout,
        max_stdout_bytes,
        teardown_wait_timeout,
        teardown_reader_timeout,
    )
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn run_bounded_stdout_command_with_teardown_timeouts(
    _program: &Path,
    _args: &[&str],
    _timeout: Duration,
    _max_stdout_bytes: usize,
    _teardown_wait_timeout: Duration,
    _teardown_reader_timeout: Duration,
) -> Result<BoundedProbeOutput, BoundedProbeError> {
    Err(BoundedProbeError::UnsupportedPlatform)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    struct KillPidFileOnDrop {
        path: std::path::PathBuf,
        known_pid: Option<libc::pid_t>,
        disarmed: bool,
    }

    #[cfg(unix)]
    impl KillPidFileOnDrop {
        fn new(path: std::path::PathBuf) -> Self {
            Self {
                path,
                known_pid: None,
                disarmed: false,
            }
        }

        fn record_pid(&mut self, pid: libc::pid_t) {
            if pid > 0 {
                self.known_pid = Some(pid);
            }
        }

        fn disarm(&mut self) {
            self.disarmed = true;
            self.known_pid = None;
        }

        fn terminate_now(&mut self) -> Option<libc::pid_t> {
            self.disarmed = true;
            let pid = self
                .known_pid
                .take()
                .or_else(|| unix_probe::read_positive_pid_file(&self.path))
                .filter(|pid| *pid > 0);
            if let Some(pid) = pid {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            pid
        }
    }

    #[cfg(unix)]
    impl Drop for KillPidFileOnDrop {
        fn drop(&mut self) {
            if !self.disarmed {
                let _ = self.terminate_now();
            }
        }
    }

    #[cfg(unix)]
    fn write_unix_script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;

        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[cfg(unix)]
    fn wait_for_pid_file(path: &Path) -> libc::pid_t {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(pid) = std::fs::read_to_string(path)
                .ok()
                .and_then(|text| text.trim().parse::<libc::pid_t>().ok())
            {
                return pid;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for descendant PID file {}",
                path.display()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    fn unix_pid_is_esrch(pid: libc::pid_t) -> bool {
        let result = unsafe { libc::kill(pid, 0) };
        result != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }

    #[cfg(unix)]
    fn assert_unix_pid_exited(pid: libc::pid_t) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if unix_pid_is_esrch(pid) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "descendant PID {pid} remained alive after process-group termination"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn stdout_only_clean_probe_discards_stderr_and_closes_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_unix_script(
            dir.path(),
            "probe.sh",
            "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '--stderr-only-flag' >&2\nprintf '%s\\n' '--no-community --no-model-autodiscovery'\nexit 0\n",
        );

        let output = run_bounded_stdout_command(
            &script,
            &["--help"],
            Duration::from_secs(2),
            DEFAULT_PROBE_MAX_STDOUT_BYTES,
        )
        .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("--no-model-autodiscovery"), "{stdout}");
        assert!(!stdout.contains("--stderr-only-flag"), "{stdout}");
    }

    #[cfg(unix)]
    #[test]
    fn success_drains_background_descendant_with_closed_stdout_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("closed-stdout-descendant.pid");
        let script = write_unix_script(
            dir.path(),
            "closed-stdout-descendant.sh",
            &format!(
                "#!/bin/sh\nsleep 60 >/dev/null 2>&1 &\nprintf '%s\\n' \"$!\" > \"{}\"\nprintf '%s\\n' '--no-community --no-model-autodiscovery'\nexit 0\n",
                pid_file.display()
            ),
        );

        let started = Instant::now();
        let output = run_bounded_stdout_command(
            &script,
            &["--help"],
            Duration::from_secs(3),
            DEFAULT_PROBE_MAX_STDOUT_BYTES,
        )
        .expect("valid help with closed-stdout descendant must succeed after draining group");
        assert!(output.status.success());
        assert!(started.elapsed() < Duration::from_secs(3));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("--no-model-autodiscovery"), "{stdout}");

        let descendant_pid = wait_for_pid_file(&pid_file);
        assert_unix_pid_exited(descendant_pid);
    }

    #[cfg(unix)]
    #[test]
    fn timeout_kills_descendant_holding_stdout_open_after_parent_exits() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("descendant.pid");
        let script = write_unix_script(
            dir.path(),
            "descendant-hold.sh",
            &format!(
                "#!/bin/sh\nsleep 60 &\nprintf '%s\\n' \"$!\" > \"{}\"\nexit 0\n",
                pid_file.display()
            ),
        );

        let started = Instant::now();
        let error = run_bounded_stdout_command_with_teardown_timeouts(
            &script,
            &["--help"],
            Duration::from_millis(250),
            DEFAULT_PROBE_MAX_STDOUT_BYTES,
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .expect_err("descendant holding stdout open must time out cleanly");
        assert!(
            matches!(error, BoundedProbeError::Timeout(_)),
            "unexpected error: {error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "bounded timeout took too long: {:?}",
            started.elapsed()
        );

        let descendant_pid = wait_for_pid_file(&pid_file);
        assert_unix_pid_exited(descendant_pid);
    }

    #[cfg(unix)]
    #[test]
    fn timeout_with_exited_leader_and_live_descendant_returns_timeout_across_repeated_runs() {
        let dir = tempfile::tempdir().unwrap();
        for attempt in 0..8 {
            let pid_file = dir.path().join(format!("hanging-descendant-{attempt}.pid"));
            let script = write_unix_script(
                dir.path(),
                &format!("hanging-descendant-{attempt}.sh"),
                &format!(
                    "#!/bin/sh\nsleep 60 &\nprintf '%s\\n' \"$!\" > \"{}\"\nexit 0\n",
                    pid_file.display()
                ),
            );
            let started = Instant::now();
            let error = run_bounded_stdout_command_with_teardown_timeouts(
                &script,
                &["--help"],
                Duration::from_millis(250),
                DEFAULT_PROBE_MAX_STDOUT_BYTES,
                Duration::from_secs(2),
                Duration::from_secs(2),
            )
            .expect_err("hanging descendant must time out cleanly");
            assert!(
                matches!(error, BoundedProbeError::Timeout(_)),
                "attempt {attempt} returned unexpected error: {error:?} ({error})"
            );
            assert!(
                started.elapsed() < Duration::from_secs(4),
                "attempt {attempt} bounded timeout took too long: {:?}",
                started.elapsed()
            );
            let descendant_pid = wait_for_pid_file(&pid_file);
            assert_unix_pid_exited(descendant_pid);
        }
    }

    #[cfg(unix)]
    #[test]
    fn short_lived_pipe_holding_descendant_completes_before_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_unix_script(
            dir.path(),
            "short-descendant.sh",
            "#!/bin/sh\n(sleep 0.05; printf '%s\\n' '--no-community --no-model-autodiscovery') &\nexit 0\n",
        );

        for attempt in 0..16 {
            let output = run_bounded_stdout_command(
                &script,
                &["--help"],
                Duration::from_secs(3),
                DEFAULT_PROBE_MAX_STDOUT_BYTES,
            )
            .unwrap_or_else(|error| {
                panic!("short-lived descendant attempt {attempt} must drain cleanly: {error}")
            });
            assert!(output.status.success());
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("--no-model-autodiscovery"), "{stdout}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn oversized_stdout_kills_descendant_and_returns_output_limit_error() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("descendant-overflow.pid");
        let script = write_unix_script(
            dir.path(),
            "overflow.sh",
            &format!(
                "#!/bin/sh\nsleep 60 &\nprintf '%s\\n' \"$!\" > \"{}\"\ni=0\nwhile [ \"$i\" -lt 40 ]; do\n  printf '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\\n'\n  i=$((i + 1))\ndone\nsleep 60\n",
                pid_file.display()
            ),
        );

        let started = Instant::now();
        let error = run_bounded_stdout_command_with_teardown_timeouts(
            &script,
            &["--help"],
            Duration::from_secs(5),
            1024,
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .expect_err("oversized stdout must fail closed");
        assert!(
            matches!(
                error,
                BoundedProbeError::OutputLimitExceeded {
                    stream: "stdout",
                    limit: 1024
                }
            ),
            "unexpected error: {error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "overflow termination took too long: {:?}",
            started.elapsed()
        );

        let descendant_pid = wait_for_pid_file(&pid_file);
        assert_unix_pid_exited(descendant_pid);
    }

    #[cfg(unix)]
    #[test]
    fn wait_for_unix_pipes_closed_times_out_cleanly_without_spawning_threads() {
        let (read_fd, write_fd) = unix_probe::create_cloexec_nonblocking_pipe().unwrap();
        let mut stdout_eof = true;
        let mut sentinel_eof = false;

        let started = Instant::now();
        let failure = unix_probe::wait_for_unix_pipes_closed(
            None,
            &mut stdout_eof,
            Some(&read_fd),
            &mut sentinel_eof,
            Duration::from_millis(80),
            || Ok(()),
        )
        .expect_err("open write end must return bounded TeardownFailure");
        assert_eq!(failure.operation, "verify probe pipe holders exited");
        assert_eq!(failure.cleanup.kind(), io::ErrorKind::TimedOut);
        assert!(!sentinel_eof);
        assert!(started.elapsed() < Duration::from_secs(2));

        drop(write_fd);
        unix_probe::wait_for_unix_pipes_closed(
            None,
            &mut stdout_eof,
            Some(&read_fd),
            &mut sentinel_eof,
            Duration::from_secs(1),
            || Ok(()),
        )
        .expect("dropped write end must reach EOF immediately");
        assert!(sentinel_eof);
    }

    #[cfg(unix)]
    #[test]
    fn teardown_retries_termination_while_an_owned_pipe_holder_remains() {
        let (read_fd, write_fd) = unix_probe::create_cloexec_nonblocking_pipe().unwrap();
        let mut writer = Some(write_fd);
        let mut attempts = 0;
        let mut stdout_eof = true;
        let mut sentinel_eof = false;
        unix_probe::wait_for_unix_pipes_closed(
            None,
            &mut stdout_eof,
            Some(&read_fd),
            &mut sentinel_eof,
            Duration::from_secs(1),
            || {
                attempts += 1;
                if attempts == 2 {
                    drop(writer.take());
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(attempts, 2);
        assert!(sentinel_eof);
    }

    #[cfg(unix)]
    #[test]
    fn teardown_preserves_permission_failure_while_a_pipe_holder_remains() {
        let (read_fd, _write_fd) = unix_probe::create_cloexec_nonblocking_pipe().unwrap();
        let mut stdout_eof = true;
        let mut sentinel_eof = false;
        let failure = unix_probe::wait_for_unix_pipes_closed(
            None,
            &mut stdout_eof,
            Some(&read_fd),
            &mut sentinel_eof,
            Duration::from_secs(1),
            || Err(io::Error::from_raw_os_error(libc::EPERM)),
        )
        .unwrap_err();
        assert_eq!(failure.operation, "terminate remaining probe group members");
        assert_eq!(failure.cleanup.raw_os_error(), Some(libc::EPERM));
        assert!(!sentinel_eof);
    }

    #[cfg(unix)]
    fn write_escaped_holder_script(
        dir: &Path,
        name: &str,
        pid_file: &Path,
        close_stdout: bool,
        pre_setsid_delay_ms: u64,
    ) -> std::path::PathBuf {
        let tmp_pid_file = pid_file.with_extension("pid.tmp");
        let delay_line = if pre_setsid_delay_ms > 0 {
            format!(
                "time.sleep({}.{:03})\n",
                pre_setsid_delay_ms / 1000,
                pre_setsid_delay_ms % 1000
            )
        } else {
            String::new()
        };
        let close_stdout_line = if close_stdout {
            "    os.close(1)\n"
        } else {
            ""
        };
        let body = format!(
            "#!/usr/bin/env python3\nimport os, time\n{delay_line}r, w = os.pipe()\npid = os.fork()\nif pid == 0:\n    os.close(r)\n    os.setsid()\n{close_stdout_line}    with open({tmp:?}, 'w') as f:\n        f.write(f'{{os.getpid()}}\\n')\n    os.replace({tmp:?}, {pid:?})\n    os.write(w, b'1')\n    os.close(w)\n    time.sleep(10)\n    os._exit(0)\nos.close(w)\nos.read(r, 1)\nos.close(r)\nos.write(1, b'--no-community --no-model-autodiscovery\\n')\nos._exit(0)\n",
            tmp = tmp_pid_file.to_string_lossy(),
            pid = pid_file.to_string_lossy()
        );
        write_unix_script(dir, name, &body)
    }

    #[cfg(unix)]
    fn expect_published_pid(path: &Path, outcome: &unix_probe::ReadyProbeOutcome) -> libc::pid_t {
        unix_probe::read_positive_pid_file(path).unwrap_or_else(|| {
            panic!(
                "expected published descendant PID file {} (ready={}, probe_result={:?})",
                path.display(),
                outcome.ready_at.is_some(),
                outcome.result
            )
        })
    }

    #[cfg(unix)]
    #[test]
    fn escaped_pipe_holder_returns_cleanup_error_without_signaling_unowned_pgid() {
        let dir = tempfile::tempdir().unwrap();

        let hold_pid_file = dir.path().join("escaped-hold.pid");
        let mut cleanup_hold = KillPidFileOnDrop::new(hold_pid_file.clone());
        let hold_script =
            write_escaped_holder_script(dir.path(), "escaped-hold.py", &hold_pid_file, false, 0);

        let hold_outcome = unix_probe::run_unix_after_ready_file(
            &hold_script,
            &["--help"],
            &hold_pid_file,
            unix_probe::ReadyProbeLimits {
                ready_timeout: Duration::from_secs(5),
                timeout: Duration::from_millis(200),
                max_stdout_bytes: DEFAULT_PROBE_MAX_STDOUT_BYTES,
                teardown_wait_timeout: Duration::from_millis(200),
                teardown_reader_timeout: Duration::from_millis(200),
            },
        );
        let escaped_hold_pid = expect_published_pid(&hold_pid_file, &hold_outcome);
        cleanup_hold.record_pid(escaped_hold_pid);
        let hold_ready_at = hold_outcome
            .ready_at
            .expect("escaped stdout holder fixture must publish its ready PID file");
        let hold_err = hold_outcome
            .result
            .expect_err("escaped stdout holder must fail closed");
        assert!(
            matches!(hold_err, BoundedProbeError::Cleanup(_)),
            "unexpected error: {hold_err}"
        );
        let hold_text = hold_err.to_string();
        assert!(
            hold_text.contains("verify probe pipe holders exited"),
            "{hold_text}"
        );
        assert!(hold_text.contains("timed out"), "{hold_text}");
        assert!(
            hold_ready_at.elapsed() < Duration::from_secs(2),
            "post-ready teardown took too long: {:?}",
            hold_ready_at.elapsed()
        );
        assert!(
            !unix_pid_is_esrch(escaped_hold_pid),
            "probe must not signal an escaped unowned process group"
        );
        assert_eq!(cleanup_hold.terminate_now(), Some(escaped_hold_pid));
        assert_unix_pid_exited(escaped_hold_pid);

        let closed_pid_file = dir.path().join("escaped-closed.pid");
        let mut cleanup_closed = KillPidFileOnDrop::new(closed_pid_file.clone());
        let closed_script =
            write_escaped_holder_script(dir.path(), "escaped-closed.py", &closed_pid_file, true, 0);

        let closed_outcome = unix_probe::run_unix_after_ready_file(
            &closed_script,
            &["--help"],
            &closed_pid_file,
            unix_probe::ReadyProbeLimits {
                ready_timeout: Duration::from_secs(5),
                timeout: Duration::from_secs(3),
                max_stdout_bytes: DEFAULT_PROBE_MAX_STDOUT_BYTES,
                teardown_wait_timeout: Duration::from_millis(200),
                teardown_reader_timeout: Duration::from_millis(200),
            },
        );
        let escaped_closed_pid = expect_published_pid(&closed_pid_file, &closed_outcome);
        cleanup_closed.record_pid(escaped_closed_pid);
        let closed_ready_at = closed_outcome
            .ready_at
            .expect("escaped closed-stdout holder fixture must publish its ready PID file");
        let closed_err = closed_outcome
            .result
            .expect_err("escaped closed-stdout child must fail closed");
        assert!(
            matches!(closed_err, BoundedProbeError::Cleanup(_)),
            "unexpected error: {closed_err}"
        );
        let closed_text = closed_err.to_string();
        assert!(
            closed_text.contains("drain probe process group after exit"),
            "{closed_text}"
        );
        assert!(
            closed_ready_at.elapsed() < Duration::from_secs(2),
            "post-ready teardown took too long: {:?}",
            closed_ready_at.elapsed()
        );
        assert!(
            !unix_pid_is_esrch(escaped_closed_pid),
            "probe must not signal an escaped unowned process group"
        );
        assert_eq!(cleanup_closed.terminate_now(), Some(escaped_closed_pid));
        assert_unix_pid_exited(escaped_closed_pid);
    }

    #[cfg(unix)]
    #[test]
    fn escaped_pipe_holder_with_pre_readiness_delay_exceeding_timeout_still_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("delayed-escaped-hold.pid");
        let mut cleanup = KillPidFileOnDrop::new(pid_file.clone());
        let script = write_escaped_holder_script(
            dir.path(),
            "delayed-escaped-hold.py",
            &pid_file,
            false,
            350,
        );

        let started = Instant::now();
        let outcome = unix_probe::run_unix_after_ready_file(
            &script,
            &["--help"],
            &pid_file,
            unix_probe::ReadyProbeLimits {
                ready_timeout: Duration::from_secs(5),
                timeout: Duration::from_millis(200),
                max_stdout_bytes: DEFAULT_PROBE_MAX_STDOUT_BYTES,
                teardown_wait_timeout: Duration::from_millis(200),
                teardown_reader_timeout: Duration::from_millis(200),
            },
        );
        let escaped_pid = expect_published_pid(&pid_file, &outcome);
        cleanup.record_pid(escaped_pid);
        let ready_at = outcome
            .ready_at
            .expect("delayed escaped holder fixture must publish its ready PID file");
        assert!(
            ready_at.duration_since(started) >= Duration::from_millis(350),
            "fixture must delay readiness beyond the 200 ms probe timeout"
        );
        let err = outcome
            .result
            .expect_err("delayed escaped stdout holder must fail closed");
        assert!(
            matches!(err, BoundedProbeError::Cleanup(_)),
            "unexpected error: {err}"
        );
        let delayed_text = err.to_string();
        assert!(
            delayed_text.contains("verify probe pipe holders exited"),
            "{delayed_text}"
        );
        assert!(delayed_text.contains("timed out"), "{delayed_text}");
        assert!(
            ready_at.elapsed() < Duration::from_secs(2),
            "post-ready teardown took too long: {:?}",
            ready_at.elapsed()
        );
        assert!(
            !unix_pid_is_esrch(escaped_pid),
            "probe must not signal an escaped unowned process group"
        );
        assert_eq!(cleanup.terminate_now(), Some(escaped_pid));
        assert_unix_pid_exited(escaped_pid);
    }

    #[cfg(unix)]
    #[test]
    fn production_probe_times_out_slow_startup_before_escape() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("slow-startup-escape.pid");
        let _cleanup = KillPidFileOnDrop::new(pid_file.clone());
        let script = write_escaped_holder_script(
            dir.path(),
            "slow-startup-escape.py",
            &pid_file,
            false,
            5_000,
        );

        let started = Instant::now();
        let err = run_bounded_stdout_command_with_teardown_timeouts(
            &script,
            &["--help"],
            Duration::from_millis(150),
            DEFAULT_PROBE_MAX_STDOUT_BYTES,
            Duration::from_millis(200),
            Duration::from_millis(200),
        )
        .expect_err("slow startup past probe timeout must time out cleanly");
        assert!(
            matches!(err, BoundedProbeError::Timeout(_)),
            "unexpected error: {err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "startup timeout took too long: {:?}",
            started.elapsed()
        );
        assert!(
            !pid_file.exists(),
            "timed-out startup must be terminated before publishing an escaped PID"
        );
    }

    #[cfg(unix)]
    #[test]
    fn ready_barrier_drains_owned_subprocess_when_fixture_crashes_or_stalls_before_ready() {
        let dir = tempfile::tempdir().unwrap();

        let missing_ready_file = dir.path().join("crash-missing.pid");
        let owned_pid_file = dir.path().join("crash-owned.pid");
        let owned_tmp_file = dir.path().join("crash-owned.pid.tmp");
        let mut owned_cleanup = KillPidFileOnDrop::new(owned_pid_file.clone());
        let crash_script = write_unix_script(
            dir.path(),
            "crash-before-ready.sh",
            &format!(
                "#!/bin/sh\nsleep 60 &\nprintf '%s\\n' \"$!\" > \"{}\"\nmv \"{}\" \"{}\"\nexit 1\n",
                owned_tmp_file.display(),
                owned_tmp_file.display(),
                owned_pid_file.display()
            ),
        );

        let crash_started = Instant::now();
        let crash_outcome = unix_probe::run_unix_after_ready_file(
            &crash_script,
            &["--help"],
            &missing_ready_file,
            unix_probe::ReadyProbeLimits {
                ready_timeout: Duration::from_secs(5),
                timeout: Duration::from_millis(200),
                max_stdout_bytes: DEFAULT_PROBE_MAX_STDOUT_BYTES,
                teardown_wait_timeout: Duration::from_millis(200),
                teardown_reader_timeout: Duration::from_millis(200),
            },
        );
        assert!(crash_outcome.ready_at.is_none());
        let crash_err = crash_outcome
            .result
            .expect_err("fixture crashing before readiness must fail closed");
        assert!(
            matches!(crash_err, BoundedProbeError::Wait(_)),
            "unexpected error: {crash_err}"
        );
        assert!(
            crash_err
                .to_string()
                .contains("exited before publishing ready file"),
            "{crash_err}"
        );
        assert!(
            crash_started.elapsed() < Duration::from_secs(3),
            "crashed fixture must fail fast without waiting for ready timeout: {:?}",
            crash_started.elapsed()
        );
        let owned_pid = unix_probe::read_positive_pid_file(&owned_pid_file)
            .expect("crashing fixture must record its owned descendant PID before exiting");
        assert_unix_pid_exited(owned_pid);
        owned_cleanup.disarm();

        let stalled_ready_file = dir.path().join("stalled-missing.pid");
        let stalled_script =
            write_unix_script(dir.path(), "stall-before-ready.sh", "#!/bin/sh\nsleep 60\n");

        let stalled_started = Instant::now();
        let stalled_outcome = unix_probe::run_unix_after_ready_file(
            &stalled_script,
            &["--help"],
            &stalled_ready_file,
            unix_probe::ReadyProbeLimits {
                ready_timeout: Duration::from_millis(100),
                timeout: Duration::from_millis(200),
                max_stdout_bytes: DEFAULT_PROBE_MAX_STDOUT_BYTES,
                teardown_wait_timeout: Duration::from_millis(200),
                teardown_reader_timeout: Duration::from_millis(200),
            },
        );
        assert!(stalled_outcome.ready_at.is_none());
        let stalled_err = stalled_outcome
            .result
            .expect_err("fixture stalling past ready timeout must fail closed");
        assert!(
            matches!(stalled_err, BoundedProbeError::Wait(_)),
            "unexpected error: {stalled_err}"
        );
        assert!(
            stalled_err
                .to_string()
                .contains("did not publish ready file"),
            "{stalled_err}"
        );
        assert!(
            stalled_started.elapsed() < Duration::from_secs(2),
            "stalled fixture teardown took too long: {:?}",
            stalled_started.elapsed()
        );
    }

    #[cfg(windows)]
    fn write_windows_cmd(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        path
    }

    #[cfg(windows)]
    #[test]
    fn windows_stdout_only_clean_probe_discards_stderr_and_preserves_exit_status() {
        let cmd = Path::new("cmd.exe");
        let dir = tempfile::tempdir().unwrap();

        let clean_script = write_windows_cmd(
            dir.path(),
            "clean.cmd",
            "@echo off\r\nset /P _arc_eof=\r\necho --stderr-only-flag 1>&2\r\necho --no-community --no-model-autodiscovery\r\nexit /B 0\r\n",
        );
        let clean_arg = clean_script.to_string_lossy().into_owned();
        let output = run_bounded_stdout_command(
            cmd,
            &["/C", "call", &clean_arg],
            Duration::from_secs(5),
            DEFAULT_PROBE_MAX_STDOUT_BYTES,
        )
        .expect("clean Windows probe must succeed");
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("--no-model-autodiscovery"), "{stdout}");
        assert!(!stdout.contains("--stderr-only-flag"), "{stdout}");

        let nonzero_script = write_windows_cmd(
            dir.path(),
            "nonzero.cmd",
            "@echo off\r\necho --no-model-autodiscovery\r\nexit /B 2\r\n",
        );
        let nonzero_arg = nonzero_script.to_string_lossy().into_owned();
        let nonzero = run_bounded_stdout_command(
            cmd,
            &["/C", "call", &nonzero_arg],
            Duration::from_secs(5),
            DEFAULT_PROBE_MAX_STDOUT_BYTES,
        )
        .expect("non-zero Windows probe must still return exit status");
        assert!(!nonzero.status.success());
        assert_eq!(nonzero.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&nonzero.stdout).contains("--no-model-autodiscovery"));
    }

    #[cfg(windows)]
    static WINDOWS_HANDSHAKE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(windows)]
    struct WindowsHandshakeEnvGuard {
        previous: Option<std::ffi::OsString>,
    }

    #[cfg(windows)]
    impl WindowsHandshakeEnvGuard {
        fn set(dir: &Path) -> Self {
            let previous = std::env::var_os("ARC_TEST_PROBE_HANDSHAKE_DIR");
            std::env::set_var("ARC_TEST_PROBE_HANDSHAKE_DIR", dir);
            Self { previous }
        }
    }

    #[cfg(windows)]
    impl Drop for WindowsHandshakeEnvGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var("ARC_TEST_PROBE_HANDSHAKE_DIR", value),
                None => std::env::remove_var("ARC_TEST_PROBE_HANDSHAKE_DIR"),
            }
        }
    }

    #[cfg(windows)]
    struct WindowsTestProcessHandle(windows_sys::Win32::Foundation::HANDLE);

    #[cfg(windows)]
    unsafe impl Send for WindowsTestProcessHandle {}

    #[cfg(windows)]
    impl Drop for WindowsTestProcessHandle {
        fn drop(&mut self) {
            use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};

            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    #[cfg(windows)]
    type WindowsHandshakeOutcome = Result<(u32, WindowsTestProcessHandle, u32), String>;

    #[cfg(windows)]
    #[test]
    #[ignore]
    fn windows_closed_stdout_descendant_fixture() {
        use std::io::Write as _;
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};

        let stdout = std::io::stdout();
        assert_ne!(
            unsafe { SetHandleInformation(stdout.as_raw_handle().cast(), HANDLE_FLAG_INHERIT, 0) },
            0,
            "the fixture must prevent an unused inherited stdout handle: {}",
            io::Error::last_os_error(),
        );
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "bounded_probe::tests::windows_sleeping_descendant_fixture",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        if let Some(handshake_dir) = std::env::var_os("ARC_TEST_PROBE_HANDSHAKE_DIR") {
            let dir = std::path::PathBuf::from(handshake_dir);
            let ready_tmp = dir.join("descendant.ready.tmp");
            let ready = dir.join("descendant.ready");
            let release = dir.join("descendant.release");
            std::fs::write(&ready_tmp, format!("{}\n", child.id())).unwrap();
            std::fs::rename(&ready_tmp, &ready).unwrap();
            let release_deadline = Instant::now() + Duration::from_secs(3);
            while !release.exists() {
                assert!(
                    Instant::now() < release_deadline,
                    "timed out waiting for Windows descendant handshake release"
                );
                thread::sleep(Duration::from_millis(5));
            }
        }
        println!("\nowned-descendant-pid={}", child.id());
        println!("--no-model-autodiscovery");
        stdout.lock().flush().unwrap();
    }

    #[cfg(windows)]
    #[test]
    #[ignore]
    fn windows_sleeping_descendant_fixture() {
        std::thread::sleep(Duration::from_secs(30));
    }

    #[cfg(windows)]
    #[test]
    fn windows_drains_closed_stdout_descendant_and_handles_pipe_holding_descendants() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE,
        };

        let cmd = Path::new("cmd.exe");
        let dir = tempfile::tempdir().unwrap();
        let executable = std::env::current_exe().unwrap();

        let _env_lock = WINDOWS_HANDSHAKE_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for attempt in 0..4 {
            let handshake_dir = dir
                .path()
                .join(format!("closed-stdout-handshake-{attempt}"));
            std::fs::create_dir(&handshake_dir).unwrap();
            let _env_guard = WindowsHandshakeEnvGuard::set(&handshake_dir);
            let cancel = Arc::new(AtomicBool::new(false));
            let watcher_cancel = Arc::clone(&cancel);
            let watcher_dir = handshake_dir.clone();
            let watcher = thread::spawn(move || -> WindowsHandshakeOutcome {
                let ready = watcher_dir.join("descendant.ready");
                let release_tmp = watcher_dir.join("descendant.release.tmp");
                let release = watcher_dir.join("descendant.release");
                let deadline = Instant::now() + Duration::from_secs(3);
                let pid = loop {
                    if let Some(pid) = std::fs::read_to_string(&ready)
                        .ok()
                        .and_then(|text| text.trim().parse::<u32>().ok())
                    {
                        break pid;
                    }
                    if watcher_cancel.load(Ordering::Acquire) {
                        return Err("probe exited before descendant ready".to_string());
                    }
                    if Instant::now() >= deadline {
                        return Err("timed out waiting for descendant ready file".to_string());
                    }
                    thread::sleep(Duration::from_millis(5));
                };
                let raw = unsafe {
                    OpenProcess(
                        PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                        0,
                        pid,
                    )
                };
                let result = if raw.is_null() {
                    Err(format!(
                        "OpenProcess({pid}) failed while fixture held descendant: {}",
                        io::Error::last_os_error()
                    ))
                } else {
                    let handle = WindowsTestProcessHandle(raw);
                    let initial_state = unsafe { WaitForSingleObject(handle.0, 0) };
                    Ok((pid, handle, initial_state))
                };
                let _ = std::fs::write(&release_tmp, b"release\n")
                    .and_then(|_| std::fs::rename(&release_tmp, &release));
                result
            });

            let bg_started = Instant::now();
            let bg_result = run_bounded_stdout_command(
                &executable,
                &[
                    "--ignored",
                    "--exact",
                    "bounded_probe::tests::windows_closed_stdout_descendant_fixture",
                    "--nocapture",
                ],
                Duration::from_secs(5),
                DEFAULT_PROBE_MAX_STDOUT_BYTES,
            );
            cancel.store(true, Ordering::Release);
            let watched = watcher.join().unwrap();
            let bg_ok = bg_result.unwrap_or_else(|error| {
                panic!(
                    "attempt {attempt}: background descendant inside Windows job must drain on exit: {error}"
                )
            });
            let (watched_pid, held_handle, initial_state) = watched.unwrap_or_else(|error| {
                panic!("attempt {attempt}: descendant live-handle handshake failed: {error}")
            });
            assert!(bg_ok.status.success());
            assert!(bg_started.elapsed() < Duration::from_secs(5));
            assert_eq!(
                initial_state, WAIT_TIMEOUT,
                "attempt {attempt}: descendant PID {watched_pid} must be alive before fixture release"
            );
            let stdout = String::from_utf8_lossy(&bg_ok.stdout);
            assert!(stdout.contains("--no-model-autodiscovery"), "{stdout}");
            let pid: u32 = stdout
                .lines()
                .find_map(|line| line.strip_prefix("owned-descendant-pid="))
                .unwrap_or_else(|| {
                    panic!("the child fixture must actually spawn its descendant; stdout={stdout}")
                })
                .parse()
                .unwrap();
            assert_eq!(
                pid, watched_pid,
                "attempt {attempt}: fixture stdout PID must match live-pinned descendant"
            );
            let final_state = unsafe { WaitForSingleObject(held_handle.0, 0) };
            assert_eq!(
                final_state, WAIT_OBJECT_0,
                "attempt {attempt}: held handle for owned descendant PID {watched_pid} must be signaled before probe returns"
            );
        }

        let short_helper = write_windows_cmd(
            dir.path(),
            "short-helper.cmd",
            "@echo off\r\nping -n 2 127.0.0.1 >NUL\r\necho --no-community --no-model-autodiscovery\r\nexit /B 0\r\n",
        );
        let short_parent = write_windows_cmd(
            dir.path(),
            "short-parent.cmd",
            &format!(
                "@echo off\r\nstart \"\" /B \"%COMSPEC%\" /C call \"{}\"\r\nexit /B 0\r\n",
                short_helper.display()
            ),
        );
        let short_arg = short_parent.to_string_lossy().into_owned();
        let short_ok = run_bounded_stdout_command(
            cmd,
            &["/C", "call", &short_arg],
            Duration::from_secs(5),
            DEFAULT_PROBE_MAX_STDOUT_BYTES,
        )
        .expect("short-lived Windows pipe-holding descendant must complete before timeout");
        assert!(short_ok.status.success());
        let short_stdout = String::from_utf8_lossy(&short_ok.stdout);
        assert!(
            short_stdout.contains("--no-model-autodiscovery"),
            "{short_stdout}"
        );

        let pipe_hold_script = write_windows_cmd(
            dir.path(),
            "pipe-hold.cmd",
            "@echo off\r\nstart \"\" /B ping -n 30 127.0.0.1\r\nexit /B 0\r\n",
        );
        let pipe_hold_arg = pipe_hold_script.to_string_lossy().into_owned();
        let pipe_hold_started = Instant::now();
        let pipe_hold_err = run_bounded_stdout_command_with_teardown_timeouts(
            cmd,
            &["/C", "call", &pipe_hold_arg],
            Duration::from_millis(250),
            DEFAULT_PROBE_MAX_STDOUT_BYTES,
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .expect_err("Windows descendant holding stdout open must time out cleanly");
        assert!(
            matches!(pipe_hold_err, BoundedProbeError::Timeout(_)),
            "unexpected error: {pipe_hold_err}"
        );
        assert!(pipe_hold_started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(windows)]
    #[test]
    fn windows_timeout_and_output_cap_terminate_supervised_job_promptly() {
        let cmd = Path::new("cmd.exe");
        let started = Instant::now();
        let timeout_err = run_bounded_stdout_command_with_teardown_timeouts(
            cmd,
            &["/C", "ping -n 30 127.0.0.1 >NUL"],
            Duration::from_millis(250),
            DEFAULT_PROBE_MAX_STDOUT_BYTES,
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .expect_err("hanging Windows command must time out cleanly");
        assert!(
            matches!(timeout_err, BoundedProbeError::Timeout(_)),
            "unexpected error: {timeout_err}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));

        let overflow_started = Instant::now();
        let overflow_err = run_bounded_stdout_command_with_teardown_timeouts(
            cmd,
            &[
                "/C",
                "for /L %i in (1,1,200) do @echo 0123456789abcdef0123456789abcdef",
            ],
            Duration::from_secs(5),
            256,
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .expect_err("oversized Windows stdout must fail closed");
        assert!(
            matches!(
                overflow_err,
                BoundedProbeError::OutputLimitExceeded {
                    stream: "stdout",
                    limit: 256
                }
            ),
            "unexpected error: {overflow_err}"
        );
        assert!(overflow_started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(windows)]
    #[test]
    fn windows_peek_named_pipe_handles_empty_overflow_broken_pipe_and_bounded_teardown() {
        use std::io::Write as _;

        let (mut read_end, mut write_end) = windows_probe::create_test_pipe().unwrap();
        let mut output = Vec::new();
        assert_eq!(
            windows_probe::drain_pipe_nonblocking(&mut read_end, &mut output, 20).unwrap(),
            windows_probe::ReadProgress::Pending
        );
        assert!(output.is_empty());

        write_end.write_all(b"--no-community").unwrap();
        assert_eq!(
            windows_probe::drain_pipe_nonblocking(&mut read_end, &mut output, 20).unwrap(),
            windows_probe::ReadProgress::Pending
        );
        assert_eq!(output, b"--no-community");

        write_end.write_all(b" --no-model").unwrap();
        assert_eq!(
            windows_probe::drain_pipe_nonblocking(&mut read_end, &mut output, 20).unwrap(),
            windows_probe::ReadProgress::Exceeded
        );
        assert_eq!(output, b"--no-community");

        let mut stdout_eof = false;
        let started = Instant::now();
        let failure = windows_probe::wait_for_windows_pipe_closed(
            &mut read_end,
            &mut stdout_eof,
            Duration::from_millis(80),
        )
        .expect_err("open write end must return bounded TeardownFailure without threads");
        assert_eq!(failure.operation, "verify probe pipe holders exited");
        assert_eq!(failure.cleanup.kind(), io::ErrorKind::TimedOut);
        assert!(!stdout_eof);
        assert!(started.elapsed() < Duration::from_secs(2));

        write_end.write_all(b" trailing-bytes").unwrap();
        drop(write_end);
        windows_probe::wait_for_windows_pipe_closed(
            &mut read_end,
            &mut stdout_eof,
            Duration::from_secs(1),
        )
        .expect("closed write end with buffered bytes must drain to broken-pipe EOF");
        assert!(stdout_eof);

        let (mut buffered_read, mut buffered_write) = windows_probe::create_test_pipe().unwrap();
        buffered_write
            .write_all(b"--no-model-autodiscovery\n")
            .unwrap();
        drop(buffered_write);
        let mut buffered_out = Vec::new();
        assert_eq!(
            windows_probe::drain_pipe_nonblocking(&mut buffered_read, &mut buffered_out, 64)
                .unwrap(),
            windows_probe::ReadProgress::Eof
        );
        assert_eq!(buffered_out, b"--no-model-autodiscovery\n");

        let (mut empty_read, empty_write) = windows_probe::create_test_pipe().unwrap();
        drop(empty_write);
        let mut empty_out = Vec::new();
        assert_eq!(
            windows_probe::drain_pipe_nonblocking(&mut empty_read, &mut empty_out, 64).unwrap(),
            windows_probe::ReadProgress::Eof
        );
        assert!(empty_out.is_empty());
    }

    #[test]
    fn finalize_teardown_outcome_surfaces_cleanup_failure_with_original_cause() {
        let process_cleanup = finalize_teardown_outcome(
            BoundedProbeError::Timeout(Duration::from_secs(5)),
            Err((
                "reap probe child",
                io::Error::new(io::ErrorKind::TimedOut, "still live"),
            )),
            Ok(()),
        )
        .unwrap_err();
        let process_text = process_cleanup.to_string();
        assert!(matches!(process_cleanup, BoundedProbeError::Cleanup(_)));
        assert!(process_text.contains("reap probe child"), "{process_text}");
        assert!(process_text.contains("timed out"), "{process_text}");

        let pipe_cleanup = finalize_teardown_outcome(
            BoundedProbeError::OutputLimitExceeded {
                stream: "stdout",
                limit: 1024,
            },
            Ok(()),
            Err(TeardownFailure {
                operation: "verify probe pipe holders exited",
                cleanup: io::Error::new(io::ErrorKind::TimedOut, "pipe still open"),
                original_cause: None,
            }),
        )
        .unwrap_err();
        let pipe_text = pipe_cleanup.to_string();
        assert!(matches!(pipe_cleanup, BoundedProbeError::Cleanup(_)));
        assert!(
            pipe_text.contains("verify probe pipe holders exited"),
            "{pipe_text}"
        );
        assert!(pipe_text.contains("1024 byte limit"), "{pipe_text}");

        let both_cleanup = finalize_teardown_outcome(
            BoundedProbeError::Timeout(Duration::from_secs(5)),
            Err((
                "reap probe child",
                io::Error::new(io::ErrorKind::TimedOut, "child live"),
            )),
            Err(TeardownFailure {
                operation: "verify probe pipe holders exited",
                cleanup: io::Error::new(io::ErrorKind::TimedOut, "pipe open"),
                original_cause: None,
            }),
        )
        .unwrap_err();
        let both_text = both_cleanup.to_string();
        assert!(matches!(both_cleanup, BoundedProbeError::Cleanup(_)));
        assert!(both_text.contains("child live"), "{both_text}");
        assert!(both_text.contains("pipe open"), "{both_text}");
        assert!(both_text.contains("timed out"), "{both_text}");
    }
}
