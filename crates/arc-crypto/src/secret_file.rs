use sha2::{Digest as _, Sha256};
use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

pub const DESKTOP_SHUTDOWN_CONTROL_DIR_NAME: &str = ".arc-desktop-control";
pub const DESKTOP_SHUTDOWN_RECEIPT_FILE_NAME: &str = "shutdown-unproven";
pub const DESKTOP_SHUTDOWN_ACK_FILE_NAME: &str = "shutdown-clean-ack";
pub const DESKTOP_WORKER_QUIESCENCE_REQUEST_FILE_NAME: &str = "worker-quiescence-request";
pub const DESKTOP_WORKER_QUIESCENCE_RESPONSE_FILE_NAME: &str = "worker-quiescence-response";
pub const DESKTOP_LIFECYCLE_LOCK_FILE_NAME: &str = "lifecycle.lock";
pub const DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME: &str = "lifecycle.owner.lock";
pub const DESKTOP_LIFECYCLE_NAMESPACE_PROOF_FILE_PREFIX: &str = "lifecycle.namespace-proof.v3-";
const DESKTOP_LIFECYCLE_NAMESPACE_PROOF_SCHEMA: &str = "arc.desktop.lifecycle-namespace.v3";
const DESKTOP_LIFECYCLE_NAMESPACE_PROOF_MAX_BYTES: u64 = 512;
const DESKTOP_SHUTDOWN_RECEIPT_SCHEMA: &str = "arc.desktop.shutdown-unproven.v1";
const DESKTOP_SHUTDOWN_ACK_SCHEMA: &str = "arc.desktop.shutdown-clean-ack.v1";
const DESKTOP_SHUTDOWN_RECEIPT_MAX_BYTES: u64 = 768;
const DESKTOP_WORKER_QUIESCENCE_REQUEST_SCHEMA: &str = "arc.desktop.worker-quiescence-request.v1";
const DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA: &str = "arc.desktop.worker-quiescence-response.v1";
const DESKTOP_WORKER_QUIESCENCE_MAX_BYTES: u64 = 1024;
pub const DESKTOP_WORKER_QUIESCENCE_MAX_TIMEOUT_MS: u32 = 120_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopWorkerQuiescenceAction {
    Quiesce,
    Resume,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DesktopWorkerQuiescenceRequest {
    pub pid: u32,
    pub receipt_nonce: [u8; 32],
    pub request_id: [u8; 32],
    pub action: DesktopWorkerQuiescenceAction,
    pub timeout_ms: u32,
    pub lease_deadline_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopWorkerQuiescenceStatus {
    Quiesced,
    Busy,
    Resumed,
    Unsupported,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DesktopWorkerQuiescenceResponse {
    pub pid: u32,
    pub receipt_nonce: [u8; 32],
    pub request_id: [u8; 32],
    pub status: DesktopWorkerQuiescenceStatus,
    pub active_jobs: u64,
}

fn permission_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.into())
}

#[cfg(windows)]
pub fn windows_extended_path(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::{Component, Prefix};

    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows path must not be empty",
        ));
    }

    let first = path.components().next();
    if let Some(Component::Prefix(prefix)) = first {
        match prefix.kind() {
            Prefix::Disk(_)
            | Prefix::UNC(_, _)
            | Prefix::VerbatimUNC(_, _)
            | Prefix::VerbatimDisk(_) => {}
            Prefix::Verbatim(_) | Prefix::DeviceNS(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Windows device/verbatim namespace paths are not valid ARC data paths",
                ));
            }
        }
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        if matches!(first, Some(Component::Prefix(_) | Component::RootDir)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Windows data path must be fully qualified or ordinarily relative: {}",
                    path.display()
                ),
            ));
        }
        let current = std::env::current_dir()?;
        if !current.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Windows current directory is not fully qualified",
            ));
        }
        current.join(path)
    };

    let mut normalized = std::path::PathBuf::new();
    let mut normal_depth = 0usize;
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if normal_depth == 0 || !normalized.pop() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "Windows path escapes its filesystem root: {}",
                            path.display()
                        ),
                    ));
                }
                normal_depth -= 1;
            }
            Component::Prefix(prefix) => {
                match prefix.kind() {
                    Prefix::Disk(_)
                    | Prefix::UNC(_, _)
                    | Prefix::VerbatimUNC(_, _)
                    | Prefix::VerbatimDisk(_) => {}
                    Prefix::Verbatim(_) | Prefix::DeviceNS(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "Windows device/verbatim namespace paths are not valid ARC data paths",
                        ));
                    }
                }
                normalized.push(component.as_os_str());
            }
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::Normal(value) => {
                if value == std::ffi::OsStr::new(".") || value == std::ffi::OsStr::new("..") {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Windows verbatim data paths must not contain dot segments",
                    ));
                }
                normalized.push(component.as_os_str());
                normal_depth = normal_depth.checked_add(1).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "Windows path depth overflows")
                })?;
            }
        }
    }
    if !normalized.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Windows path is not fully qualified: {}", path.display()),
        ));
    }
    let encoded = normalized.as_os_str().encode_wide().collect::<Vec<_>>();
    if encoded.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows path contains an interior NUL",
        ));
    }

    const SLASH: u16 = b'\\' as u16;
    const QUESTION: u16 = b'?' as u16;
    let mut extended = if encoded.starts_with(&[SLASH, SLASH, QUESTION, SLASH]) {
        encoded
    } else if encoded.starts_with(&[SLASH, SLASH]) {
        let mut value = vec![
            SLASH,
            SLASH,
            QUESTION,
            SLASH,
            b'U' as u16,
            b'N' as u16,
            b'C' as u16,
            SLASH,
        ];
        value.extend_from_slice(&encoded[2..]);
        value
    } else {
        let mut value = vec![SLASH, SLASH, QUESTION, SLASH];
        value.extend_from_slice(&encoded);
        value
    };
    extended.push(0);
    Ok(extended)
}

#[cfg(windows)]
pub fn windows_move_path_write_through(
    source: &Path,
    destination: &Path,
    replace_existing: bool,
) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let source = windows_extended_path(source)?;
    let destination = windows_extended_path(destination)?;
    let flags = MOVEFILE_WRITE_THROUGH
        | if replace_existing {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), flags) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn create_new_private(path: &Path) -> io::Result<File> {
    platform::create_new_private(path)
}

pub fn open_private(path: &Path) -> io::Result<File> {
    platform::open_private(path)
}

pub fn open_private_read_write(path: &Path) -> io::Result<File> {
    platform::open_private_read_write(path)
}

pub fn open_private_append_owned_migration(path: &Path) -> io::Result<File> {
    platform::open_private_append_owned_migration(path)
}

pub fn open_owned_nofollow_read(path: &Path) -> io::Result<File> {
    platform::open_owned_nofollow_read(path)
}

pub fn open_owned_nofollow_directory(path: &Path) -> io::Result<File> {
    platform::open_owned_nofollow_directory(path)
}

#[cfg(windows)]
pub fn open_owned_nofollow_shared_read(path: &Path) -> io::Result<File> {
    platform::open_owned_nofollow_shared_read(path)
}

#[cfg(windows)]
pub fn open_owned_nofollow_identity_probe(path: &Path) -> io::Result<File> {
    platform::open_owned_nofollow_identity_probe(path)
}

pub fn tighten_open_owned_private(file: &File, path: &Path) -> io::Result<()> {
    platform::tighten_open_owned_private(file, path)
}

pub fn open_owned_private_read_write_repairing(path: &Path) -> io::Result<File> {
    platform::open_owned_private_read_write_repairing(path)
}

pub fn validate_private(file: &File, path: &Path) -> io::Result<()> {
    platform::validate_private(file, path)
}

pub fn remove_private_while_open(file: &File, path: &Path) -> io::Result<()> {
    platform::remove_private_while_open(file, path)
}

pub fn durably_remove_private_while_open(file: &File, path: &Path) -> io::Result<()> {
    platform::durably_remove_private_while_open(file, path)
}

pub fn create_new_private_directory(path: &Path) -> io::Result<()> {
    platform::create_new_private_directory(path)
}

#[cfg(windows)]
fn private_directory_namespace_rebarrier_path(path: &Path) -> io::Result<PathBuf> {
    if path.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("private directory has no leaf: {}", path.display()),
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("private directory has no parent: {}", path.display()),
        )
    })?;
    Ok(parent.join(format!(
        ".arc-private-directory-namespace-{}.rebarrier",
        namespace_path_digest(path)?
    )))
}

pub fn namespace_path_digest(path: &Path) -> io::Result<String> {
    let leaf = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("namespace target has no leaf: {}", path.display()),
        )
    })?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    #[cfg(windows)]
    platform::validate_case_insensitive_namespace_parent(&parent)?;
    #[cfg(not(windows))]
    let _ = &parent;
    #[cfg(windows)]
    let canonical_leaf = windows_canonical_namespace_leaf(&parent.join(leaf))?;
    let mut hasher = Sha256::new();
    hasher.update(b"arc.private-directory.namespace-leaf.v2\0");
    #[cfg(windows)]
    for code_unit in windows_casefold_namespace_leaf(&canonical_leaf)? {
        hasher.update(code_unit.to_le_bytes());
    }
    #[cfg(target_os = "macos")]
    hasher.update(macos_namespace_leaf_bytes(&parent, leaf)?);
    #[cfg(not(any(windows, target_os = "macos")))]
    update_path_hash(&mut hasher, Path::new(leaf));
    Ok(hex::encode(hasher.finalize()))
}

pub fn same_private_directory_namespace(left: &Path, right: &Path) -> io::Result<bool> {
    let split = |path: &Path| -> io::Result<(PathBuf, std::ffi::OsString)> {
        let leaf = path.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("namespace target has no leaf: {}", path.display()),
            )
        })?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()?;
        Ok((parent, leaf.to_os_string()))
    };
    let (left_parent, left_leaf) = split(left)?;
    let (right_parent, right_leaf) = split(right)?;

    #[cfg(windows)]
    {
        platform::validate_case_insensitive_namespace_parent(&left_parent)?;
        platform::validate_case_insensitive_namespace_parent(&right_parent)?;
        if platform::namespace_parent_identity(&left_parent)?
            != platform::namespace_parent_identity(&right_parent)?
        {
            return Ok(false);
        }
        let left_leaf = windows_canonical_namespace_leaf(&left_parent.join(left_leaf))?;
        let right_leaf = windows_canonical_namespace_leaf(&right_parent.join(right_leaf))?;
        windows_namespace_leaves_equal(&left_leaf, &right_leaf)
    }
    #[cfg(target_os = "macos")]
    {
        if left_parent != right_parent {
            return Ok(false);
        }
        Ok(macos_namespace_leaf_bytes(&left_parent, &left_leaf)?
            == macos_namespace_leaf_bytes(&right_parent, &right_leaf)?)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    Ok(left_parent == right_parent && left_leaf == right_leaf)
}

#[cfg(target_os = "macos")]
fn macos_namespace_parent_is_case_sensitive(parent: &Path) -> io::Result<bool> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;

    let path = CString::new(parent.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "macOS namespace parent contains an interior NUL: {}",
                parent.display()
            ),
        )
    })?;
    let result = unsafe {
        *libc::__error() = 0;
        libc::pathconf(path.as_ptr(), libc::_PC_CASE_SENSITIVE)
    };
    match result {
        0 => Ok(false),
        1 => Ok(true),
        -1 => {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(0) {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!(
                        "macOS filesystem does not report case-sensitivity for {}",
                        parent.display()
                    ),
                ))
            } else {
                Err(error)
            }
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "macOS filesystem returned invalid _PC_CASE_SENSITIVE value {other} for {}",
                parent.display()
            ),
        )),
    }
}

#[cfg(target_os = "macos")]
fn macos_namespace_leaf_bytes(parent: &Path, leaf: &std::ffi::OsStr) -> io::Result<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt as _;

    let bytes = leaf.as_bytes();
    if bytes.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "macOS namespace leaf must not be empty",
        ));
    }
    if macos_namespace_parent_is_case_sensitive(parent)? {
        return Ok(bytes.to_vec());
    }
    if !bytes.is_ascii() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "non-ASCII directory leaves are unsupported for ARC namespace locks on case-insensitive macOS volumes: {}",
                leaf.to_string_lossy()
            ),
        ));
    }
    Ok(bytes.to_ascii_lowercase())
}

#[cfg(windows)]
fn windows_casefold_namespace_leaf(leaf: &std::ffi::OsStr) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt as _;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Globalization::{
        LCMAP_UPPERCASE, LCMapStringEx, LOCALE_NAME_INVARIANT,
    };

    let source = leaf.encode_wide().collect::<Vec<_>>();
    let source_len = i32::try_from(source.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows namespace leaf exceeds the Win32 mapping limit",
        )
    })?;
    if source_len == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows namespace leaf must not be empty",
        ));
    }
    let required = unsafe {
        LCMapStringEx(
            LOCALE_NAME_INVARIANT,
            LCMAP_UPPERCASE,
            source.as_ptr(),
            source_len,
            null_mut(),
            0,
            null(),
            null(),
            0,
        )
    };
    if required == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut mapped = vec![0u16; required as usize];
    let written = unsafe {
        LCMapStringEx(
            LOCALE_NAME_INVARIANT,
            LCMAP_UPPERCASE,
            source.as_ptr(),
            source_len,
            mapped.as_mut_ptr(),
            required,
            null(),
            null(),
            0,
        )
    };
    if written == 0 {
        return Err(io::Error::last_os_error());
    }
    mapped.truncate(written as usize);
    Ok(mapped)
}

#[cfg(windows)]
fn windows_namespace_leaves_equal(
    left: &std::ffi::OsStr,
    right: &std::ffi::OsStr,
) -> io::Result<bool> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

    let left = left.encode_wide().collect::<Vec<_>>();
    let right = right.encode_wide().collect::<Vec<_>>();
    let left_len = i32::try_from(left.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows namespace leaf exceeds the Win32 comparison limit",
        )
    })?;
    let right_len = i32::try_from(right.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows namespace leaf exceeds the Win32 comparison limit",
        )
    })?;
    let comparison =
        unsafe { CompareStringOrdinal(left.as_ptr(), left_len, right.as_ptr(), right_len, 1) };
    if comparison == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(comparison == CSTR_EQUAL)
}

#[cfg(windows)]
fn windows_canonical_namespace_leaf(target: &Path) -> io::Result<std::ffi::OsString> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt as _;
    use std::os::windows::fs::MetadataExt as _;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetLongPathNameW};

    let requested_leaf = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Windows namespace target has no leaf: {}", target.display()),
        )
    })?;

    let metadata = match std::fs::symlink_metadata(target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(requested_leaf.to_os_string());
        }
        Err(error) => return Err(error),
    };
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(permission_error(format!(
            "Windows namespace target is a reparse point: {}",
            target.display()
        )));
    }
    let target_wide = windows_extended_path(target)?;
    let mut long_wide = vec![0u16; 32_768];
    let long_len = loop {
        let written = unsafe {
            GetLongPathNameW(
                target_wide.as_ptr(),
                long_wide.as_mut_ptr(),
                long_wide.len() as u32,
            )
        };
        if written == 0 {
            return Err(io::Error::last_os_error());
        }
        if written as usize >= long_wide.len() {
            long_wide.resize(written as usize + 1, 0);
            continue;
        }
        break written as usize;
    };
    let long_path = PathBuf::from(OsString::from_wide(&long_wide[..long_len]));
    let long_leaf = long_path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "canonical Windows namespace target has no leaf: {}",
                long_path.display()
            ),
        )
    })?;
    if !windows_namespace_leaves_equal(requested_leaf, long_leaf)? {
        return Err(permission_error(format!(
            "Windows namespace aliases are not accepted; use the canonical long path {} instead of {}",
            long_path.display(),
            target.display()
        )));
    }
    Ok(long_leaf.to_os_string())
}

pub struct PrivateDirectoryNamespaceLock {
    target: PathBuf,
    file: File,
}

impl Drop for PrivateDirectoryNamespaceLock {
    fn drop(&mut self) {
        if let Err(error) = self.file.unlock() {
            let _ = writeln!(
                io::stderr().lock(),
                "failed to release private directory namespace lock: {error}"
            );
        }
    }
}

pub struct PreparedPrivateDirectoryNamespaceLock {
    inner: PrivateDirectoryNamespaceLock,
}

impl PreparedPrivateDirectoryNamespaceLock {
    pub fn target(&self) -> &Path {
        self.inner.target()
    }
}

impl PrivateDirectoryNamespaceLock {
    pub fn restore_interrupted(&self) -> io::Result<()> {
        restore_private_directory_namespace_rebarrier(&self.target)
    }

    pub fn rebarrier_existing(&self) -> io::Result<()> {
        rebarrier_private_directory_namespace(&self.target)
    }

    pub fn rebarrier_into_prepared(self) -> io::Result<PreparedPrivateDirectoryNamespaceLock> {
        rebarrier_private_directory_namespace(&self.target)?;
        Ok(PreparedPrivateDirectoryNamespaceLock { inner: self })
    }

    pub fn into_desktop_lifecycle_proven(
        self,
        session_nonce: &[u8; 32],
    ) -> io::Result<PreparedPrivateDirectoryNamespaceLock> {
        self.restore_interrupted()?;
        validate_private_directory(&self.target)?;
        let proof_path = desktop_lifecycle_namespace_proof_path(&self.target)?;
        if !has_active_exact_desktop_lifecycle_namespace_proof(&self.target, session_nonce)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "desktop lifecycle namespace proof is absent or not owned by a live desktop: {}",
                    proof_path.display()
                ),
            ));
        }
        Ok(PreparedPrivateDirectoryNamespaceLock { inner: self })
    }

    pub fn target(&self) -> &Path {
        &self.target
    }
}

pub fn acquire_private_directory_namespace_lock(
    target: &Path,
) -> io::Result<PrivateDirectoryNamespaceLock> {
    acquire_private_directory_namespace_lock_with_mode(target, false)
}

pub fn try_acquire_private_directory_namespace_lock(
    target: &Path,
) -> io::Result<PrivateDirectoryNamespaceLock> {
    acquire_private_directory_namespace_lock_with_mode(target, true)
}

fn acquire_private_directory_namespace_lock_with_mode(
    target: &Path,
    nonblocking: bool,
) -> io::Result<PrivateDirectoryNamespaceLock> {
    let leaf = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("private directory must name a leaf: {}", target.display()),
        )
    })?;
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    validate_private_directory_parent(&parent)?;
    let target = parent.join(leaf);
    let lock_path = parent.join(format!(
        ".arc-private-directory-namespace-{}.lock",
        namespace_path_digest(&target)?
    ));
    let file = match create_new_private(&lock_path) {
        Ok(mut created) => {
            created.write_all(b"arc.private-directory.namespace-lock.v1\n")?;
            created.sync_all()?;
            drop(created);
            open_private_namespace_lock_after_create(&lock_path, nonblocking)?
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            open_private_namespace_lock_after_create(&lock_path, nonblocking)?
        }
        Err(error) => return Err(error),
    };
    if nonblocking {
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!(
                        "private directory namespace is already locked: {}",
                        target.display()
                    ),
                ));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    } else {
        file.lock()?;
    }
    let lock = PrivateDirectoryNamespaceLock { target, file };
    #[cfg(windows)]
    windows_canonical_namespace_leaf(&lock.target)?;
    Ok(lock)
}

fn open_private_namespace_lock_after_create(path: &Path, nonblocking: bool) -> io::Result<File> {
    #[cfg(not(windows))]
    {
        let _ = nonblocking;
        open_private_read_write(path)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

        const ATTEMPTS: usize = 400;
        const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(5);
        let mut last_sharing_violation = None;
        for attempt in 0..ATTEMPTS {
            match open_private_read_write(path) {
                Ok(file) => return Ok(file),
                Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                    last_sharing_violation = Some(error);
                    if attempt + 1 < ATTEMPTS {
                        std::thread::sleep(RETRY_DELAY);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        if nonblocking {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "private directory namespace lock is still being created: {}",
                    path.display()
                ),
            ));
        }
        Err(last_sharing_violation.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("cannot open private namespace lock: {}", path.display()),
            )
        }))
    }
}

fn desktop_lifecycle_namespace_identity(data_dir: &Path) -> io::Result<(String, String, String)> {
    let canonical = data_dir.canonicalize()?;
    validate_private_directory(&canonical)?;
    let control_dir = canonical.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    validate_private_directory(&control_dir)?;
    let mut hasher = Sha256::new();
    hasher.update(b"arc.desktop.lifecycle-canonical-path.v3\0");
    update_path_hash(&mut hasher, &canonical);
    let canonical_path_sha256 = hex::encode(hasher.finalize());
    let data_directory_identity = platform::private_directory_identity(&canonical)?;
    let control_directory_identity = platform::private_directory_identity(&control_dir)?;
    Ok((
        canonical_path_sha256,
        data_directory_identity,
        control_directory_identity,
    ))
}

pub fn desktop_lifecycle_namespace_proof_path(data_dir: &Path) -> io::Result<PathBuf> {
    let (canonical_path_sha256, data_directory_identity, control_directory_identity) =
        desktop_lifecycle_namespace_identity(data_dir)?;
    let mut hasher = Sha256::new();
    hasher.update(b"arc.desktop.lifecycle-proof-name.v3\0");
    hasher.update(canonical_path_sha256.as_bytes());
    hasher.update([0]);
    hasher.update(data_directory_identity.as_bytes());
    hasher.update([0]);
    hasher.update(control_directory_identity.as_bytes());
    let proof_name_sha256 = hex::encode(hasher.finalize());
    Ok(data_dir
        .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
        .join(format!(
            "{DESKTOP_LIFECYCLE_NAMESPACE_PROOF_FILE_PREFIX}{proof_name_sha256}"
        )))
}

pub fn desktop_lifecycle_namespace_proof(
    data_dir: &Path,
    session_nonce: &[u8; 32],
) -> io::Result<Vec<u8>> {
    let (canonical_path_sha256, data_directory_identity, control_directory_identity) =
        desktop_lifecycle_namespace_identity(data_dir)?;
    Ok(format!(
        "{DESKTOP_LIFECYCLE_NAMESPACE_PROOF_SCHEMA}\ntarget_canonical_path_sha256={canonical_path_sha256}\ntarget_data_directory_identity={data_directory_identity}\ntarget_control_directory_identity={control_directory_identity}\nsession_nonce={}\n",
        hex::encode(session_nonce)
    )
    .into_bytes())
}

pub fn desktop_lifecycle_lock_payload(session_nonce: &[u8; 32]) -> Vec<u8> {
    format!(
        "arc.desktop.lifecycle-lock.v2\nsession_nonce={}\n",
        hex::encode(session_nonce)
    )
    .into_bytes()
}

pub fn desktop_lifecycle_owner_lock_payload() -> &'static [u8] {
    b"arc.desktop.lifecycle-owner-lock.v1\n"
}

fn valid_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .as_bytes()
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
}

fn valid_desktop_lifecycle_directory_identity(value: &str) -> bool {
    if let Some(value) = value.strip_prefix("unix:") {
        let Some((device, inode)) = value.split_once(':') else {
            return false;
        };
        return valid_lower_hex(device, 16) && valid_lower_hex(inode, 16);
    }
    if let Some(value) = value.strip_prefix("windows:") {
        let Some((volume, file_index)) = value.split_once(':') else {
            return false;
        };
        return valid_lower_hex(volume, 8) && valid_lower_hex(file_index, 16);
    }
    false
}

pub fn has_exact_desktop_lifecycle_namespace_proof(
    data_dir: &Path,
    session_nonce: &[u8; 32],
) -> io::Result<bool> {
    match std::fs::symlink_metadata(data_dir) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(permission_error(format!(
                    "desktop managed data path is linked or not a directory: {}",
                    data_dir.display()
                )));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    validate_private_directory(data_dir)?;
    let control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    match std::fs::symlink_metadata(&control_dir) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(permission_error(format!(
                    "desktop shutdown-control path is linked or not a directory: {}",
                    control_dir.display()
                )));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    validate_private_directory(&control_dir)?;
    let (
        expected_path_sha256,
        expected_data_directory_identity,
        expected_control_directory_identity,
    ) = desktop_lifecycle_namespace_identity(data_dir)?;
    let proof_path = desktop_lifecycle_namespace_proof_path(data_dir)?;
    let mut proof = match open_private(&proof_path) {
        Ok(proof) => proof,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let length = proof.metadata()?.len();
    if length == 0 || length > DESKTOP_LIFECYCLE_NAMESPACE_PROOF_MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "desktop lifecycle namespace proof has an invalid length: {}",
                proof_path.display()
            ),
        ));
    }
    let mut actual = String::with_capacity(length as usize);
    proof.read_to_string(&mut actual).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "desktop lifecycle namespace proof is not UTF-8 ({}): {error}",
                proof_path.display()
            ),
        )
    })?;
    let Some(body) = actual.strip_suffix('\n') else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "desktop lifecycle namespace proof has invalid contents: {}",
                proof_path.display()
            ),
        ));
    };
    let mut lines = body.split('\n');
    let schema = lines.next();
    let path_sha256 = lines
        .next()
        .and_then(|line| line.strip_prefix("target_canonical_path_sha256="));
    let data_directory_identity = lines
        .next()
        .and_then(|line| line.strip_prefix("target_data_directory_identity="));
    let control_directory_identity = lines
        .next()
        .and_then(|line| line.strip_prefix("target_control_directory_identity="));
    let actual_session_nonce = lines
        .next()
        .and_then(|line| line.strip_prefix("session_nonce="));
    if schema != Some(DESKTOP_LIFECYCLE_NAMESPACE_PROOF_SCHEMA)
        || lines.next().is_some()
        || !path_sha256.is_some_and(|value| valid_lower_hex(value, 64))
        || !data_directory_identity.is_some_and(valid_desktop_lifecycle_directory_identity)
        || !control_directory_identity.is_some_and(valid_desktop_lifecycle_directory_identity)
        || !actual_session_nonce.is_some_and(|value| valid_lower_hex(value, 64))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "desktop lifecycle namespace proof has invalid contents: {}",
                proof_path.display()
            ),
        ));
    }
    let path_sha256 = path_sha256.expect("validated above");
    if path_sha256 != expected_path_sha256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "desktop lifecycle namespace proof names the wrong canonical path: {}",
                proof_path.display()
            ),
        ));
    }
    let expected_session_nonce = hex::encode(session_nonce);
    Ok(
        data_directory_identity == Some(expected_data_directory_identity.as_str())
            && control_directory_identity == Some(expected_control_directory_identity.as_str())
            && actual_session_nonce == Some(expected_session_nonce.as_str()),
    )
}

pub fn has_active_exact_desktop_lifecycle_namespace_proof(
    data_dir: &Path,
    session_nonce: &[u8; 32],
) -> io::Result<bool> {
    let control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    let lifecycle_path = control_dir.join(DESKTOP_LIFECYCLE_LOCK_FILE_NAME);
    let owner_path = control_dir.join(DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME);
    let owner = match open_private_read_write(&owner_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match owner.try_lock() {
        Ok(()) => {
            owner.unlock()?;
            Ok(false)
        }
        Err(std::fs::TryLockError::WouldBlock) => {
            let expected = desktop_lifecycle_lock_payload(session_nonce);
            let mut lifecycle = open_private(&lifecycle_path)?;
            if lifecycle.metadata()?.len() != expected.len() as u64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "active desktop lifecycle lock has an invalid length: {}",
                        lifecycle_path.display()
                    ),
                ));
            }
            let mut actual = vec![0u8; expected.len()];
            lifecycle.read_exact(&mut actual)?;
            if actual != expected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "active desktop lifecycle lock does not match this node handoff: {}",
                        lifecycle_path.display()
                    ),
                ));
            }
            has_exact_desktop_lifecycle_namespace_proof(data_dir, session_nonce)
        }
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

fn validate_private_directory_parent(path: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(permission_error(format!(
            "private directory parent is not a real directory: {}",
            path.display()
        )));
    }
    Ok(())
}

fn restore_private_directory_namespace_rebarrier(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        let staging = private_directory_namespace_rebarrier_path(path)?;
        let live = std::fs::symlink_metadata(path);
        let staged = std::fs::symlink_metadata(&staging);
        match (live, staged) {
            (Ok(live), Ok(staged)) => {
                if live.file_type().is_symlink()
                    || !live.is_dir()
                    || staged.file_type().is_symlink()
                    || !staged.is_dir()
                {
                    return Err(permission_error(
                        "private directory namespace contains a linked/non-directory object",
                    ));
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "private directory exists in both live and rebarrier namespaces: {}",
                        path.display()
                    ),
                ));
            }
            (Ok(live), Err(error)) if error.kind() == io::ErrorKind::NotFound => {
                if live.file_type().is_symlink() || !live.is_dir() {
                    return Err(permission_error(format!(
                        "private directory is linked or not a directory: {}",
                        path.display()
                    )));
                }
            }
            (Err(error), Ok(staged)) if error.kind() == io::ErrorKind::NotFound => {
                if staged.file_type().is_symlink() || !staged.is_dir() {
                    return Err(permission_error(format!(
                        "private directory rebarrier is linked or not a directory: {}",
                        staging.display()
                    )));
                }
                windows_move_path_write_through(&staging, path, false)?;
                validate_private_directory(path)?;
            }
            (Err(live), Err(staged))
                if live.kind() == io::ErrorKind::NotFound
                    && staged.kind() == io::ErrorKind::NotFound => {}
            (Err(error), _) | (_, Err(error)) => return Err(error),
        }
    }
    #[cfg(not(windows))]
    let _ = path;
    Ok(())
}

fn rebarrier_private_directory_namespace(path: &Path) -> io::Result<()> {
    restore_private_directory_namespace_rebarrier(path)?;
    validate_private_directory(path)?;
    #[cfg(windows)]
    {
        let staging = private_directory_namespace_rebarrier_path(path)?;
        windows_move_path_write_through(path, &staging, false)?;
        windows_move_path_write_through(&staging, path, false)?;
        validate_private_directory(path)
    }
    #[cfg(not(windows))]
    sync_parent_directory(path)
}

pub fn create_private_directory_tree(path: &Path) -> io::Result<()> {
    let mut normalized = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "private directory path must not contain '..': {}",
                        path.display()
                    ),
                ));
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    if normalized.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "private directory must name a leaf component: {}",
                path.display()
            ),
        ));
    }
    let requested = if normalized.is_absolute() {
        normalized
    } else {
        std::env::current_dir()?.join(normalized)
    };
    let mut missing_names = Vec::new();
    let mut cursor = requested.as_path();
    loop {
        match std::fs::symlink_metadata(cursor) {
            Ok(metadata) => {
                if !metadata.is_dir() && !metadata.file_type().is_symlink() {
                    return Err(permission_error(format!(
                        "private directory tree contains a non-directory component: {}",
                        cursor.display()
                    )));
                }
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let name = cursor.file_name().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!(
                            "private directory has no existing ancestor: {}",
                            path.display()
                        ),
                    )
                })?;
                missing_names.push(name.to_os_string());
                cursor = cursor.parent().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!(
                            "private directory has no existing ancestor: {}",
                            path.display()
                        ),
                    )
                })?;
            }
            Err(error) => return Err(error),
        }
    }

    let mut resolved = cursor.canonicalize()?;
    if !resolved.is_dir() {
        return Err(permission_error(format!(
            "private directory ancestor is not a directory: {}",
            resolved.display()
        )));
    }
    for name in missing_names.iter().rev() {
        resolved.push(name);
        match create_new_private_directory(&resolved) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                secure_private_directory(&resolved)?;
                sync_parent_directory(&resolved)?;
            }
            Err(error) => return Err(error),
        }
    }
    secure_private_directory(&resolved)?;
    sync_parent_directory(&resolved)
}

pub fn validate_private_directory(path: &Path) -> io::Result<()> {
    platform::validate_private_directory(path)
}

pub fn secure_private_directory(path: &Path) -> io::Result<()> {
    platform::secure_private_directory(path)
}

pub fn secure_private_directory_tree(path: &Path) -> io::Result<()> {
    let mut ancestors = path.ancestors().collect::<Vec<_>>();
    ancestors.reverse();
    for ancestor in ancestors {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match platform::validate_directory_component_no_link(ancestor) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }

    let mut missing_names = Vec::new();
    let mut cursor = path;
    loop {
        match std::fs::symlink_metadata(cursor) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(permission_error(format!(
                        "private directory tree contains a linked/non-directory component: {}",
                        cursor.display()
                    )));
                }
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let name = cursor.file_name().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "private directory has an unnamed component: {}",
                            path.display()
                        ),
                    )
                })?;
                missing_names.push(name.to_os_string());
                cursor = cursor.parent().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!(
                            "private directory has no existing ancestor: {}",
                            path.display()
                        ),
                    )
                })?;
            }
            Err(error) => return Err(error),
        }
    }
    let mut resolved = cursor.canonicalize()?;
    for name in missing_names.iter().rev() {
        resolved.push(name);
        match create_new_private_directory(&resolved) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                secure_private_directory(&resolved)?;
                sync_parent_directory(&resolved)?;
            }
            Err(error) => return Err(error),
        }
    }
    secure_private_directory(&resolved)?;
    sync_parent_directory(&resolved)
}

pub fn open_private_owned_migration(path: &Path) -> io::Result<File> {
    platform::open_private_owned_migration(path)
}

pub fn sync_parent_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(path.parent().unwrap_or_else(|| Path::new(".")))?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

pub fn durably_publish_existing_private_no_replace(
    staging: &Path,
    final_path: &Path,
) -> io::Result<()> {
    fn parent(path: &Path) -> &Path {
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    }
    if parent(staging) != parent(final_path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "durable private publication requires same-directory paths",
        ));
    }
    let file = open_private_read_write(staging)?;
    file.sync_all()?;
    drop(file);
    publish_private_no_replace(staging, final_path)
}

#[cfg(unix)]
fn publish_private_no_replace(staging: &Path, final_path: &Path) -> io::Result<()> {
    std::fs::hard_link(staging, final_path)?;
    sync_parent_directory(final_path)?;
    std::fs::remove_file(staging)
}

#[cfg(windows)]
fn publish_private_no_replace(staging: &Path, final_path: &Path) -> io::Result<()> {
    windows_move_path_write_through(staging, final_path, false)?;
    let final_handle = open_private(final_path)?;
    validate_private(&final_handle, final_path)
}

#[cfg(not(any(unix, windows)))]
fn publish_private_no_replace(staging: &Path, final_path: &Path) -> io::Result<()> {
    std::fs::rename(staging, final_path)
}

#[cfg(unix)]
fn replace_private_write_through(staging: &Path, final_path: &Path) -> io::Result<()> {
    std::fs::rename(staging, final_path)?;
    sync_parent_directory(final_path)
}

#[cfg(windows)]
fn replace_private_write_through(staging: &Path, final_path: &Path) -> io::Result<()> {
    platform::replace_private_with_open_readers(staging, final_path)?;
    let final_handle = open_private(final_path)?;
    validate_private(&final_handle, final_path)
}

#[cfg(not(any(unix, windows)))]
fn replace_private_write_through(staging: &Path, final_path: &Path) -> io::Result<()> {
    std::fs::rename(staging, final_path)
}

fn invalid_receipt(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn update_path_hash(hasher: &mut Sha256, path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        hasher.update(path.as_os_str().as_bytes());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        for code_unit in path.as_os_str().encode_wide() {
            hasher.update(code_unit.to_le_bytes());
        }
    }
    #[cfg(not(any(unix, windows)))]
    hasher.update(path.to_string_lossy().as_bytes());
}

fn path_digest(path: &Path) -> String {
    let mut hasher = Sha256::new();
    update_path_hash(&mut hasher, path);
    hex::encode(hasher.finalize())
}

fn file_digest(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid_receipt(format!(
            "shutdown receipt identity is not a regular file: {}",
            path.display()
        )));
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn desktop_shutdown_bound_payload(
    data_dir: &Path,
    token: &[u8; 32],
    nonce: &[u8; 32],
    executable: &Path,
    genesis: &Path,
    schema: &str,
    file_name: &str,
) -> io::Result<(std::path::PathBuf, String)> {
    let data_dir = data_dir.canonicalize()?;
    let executable = executable.canonicalize()?;
    let genesis = genesis.canonicalize()?;
    let control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    validate_private_directory(&control_dir)?;
    let receipt = control_dir.join(file_name);
    let payload = format!(
        "{schema}\nnonce={}\ndata_dir_sha256={}\ntoken_sha256={}\nexecutable_path_sha256={}\nexecutable_sha256={}\ngenesis_path_sha256={}\ngenesis_sha256={}\n",
        hex::encode(nonce),
        path_digest(&data_dir),
        hex::encode(Sha256::digest(token)),
        path_digest(&executable),
        file_digest(&executable)?,
        path_digest(&genesis),
        file_digest(&genesis)?,
    );
    if payload.len() as u64 > DESKTOP_SHUTDOWN_RECEIPT_MAX_BYTES {
        return Err(invalid_receipt(
            "desktop shutdown receipt payload is too large",
        ));
    }
    Ok((receipt, payload))
}

fn desktop_shutdown_receipt_payload(
    data_dir: &Path,
    token: &[u8; 32],
    nonce: &[u8; 32],
    executable: &Path,
    genesis: &Path,
) -> io::Result<(std::path::PathBuf, String)> {
    desktop_shutdown_bound_payload(
        data_dir,
        token,
        nonce,
        executable,
        genesis,
        DESKTOP_SHUTDOWN_RECEIPT_SCHEMA,
        DESKTOP_SHUTDOWN_RECEIPT_FILE_NAME,
    )
}

fn desktop_shutdown_ack_payload(
    data_dir: &Path,
    token: &[u8; 32],
    nonce: &[u8; 32],
    executable: &Path,
    genesis: &Path,
) -> io::Result<(std::path::PathBuf, String)> {
    desktop_shutdown_bound_payload(
        data_dir,
        token,
        nonce,
        executable,
        genesis,
        DESKTOP_SHUTDOWN_ACK_SCHEMA,
        DESKTOP_SHUTDOWN_ACK_FILE_NAME,
    )
}

fn bound_file_nonce(text: &str, schema: &str) -> io::Result<[u8; 32]> {
    let mut lines = text.lines();
    if lines.next() != Some(schema) {
        return Err(invalid_receipt(
            "desktop shutdown receipt has an invalid schema",
        ));
    }
    let encoded = lines
        .next()
        .and_then(|line| line.strip_prefix("nonce="))
        .ok_or_else(|| invalid_receipt("desktop shutdown receipt omits its nonce"))?;
    let decoded = hex::decode(encoded)
        .map_err(|_| invalid_receipt("desktop shutdown receipt nonce is not hexadecimal"))?;
    if decoded.len() != 32 {
        return Err(invalid_receipt(
            "desktop shutdown receipt nonce must contain exactly 32 bytes",
        ));
    }
    let mut nonce = [0u8; 32];
    nonce.copy_from_slice(&decoded);
    Ok(nonce)
}

fn receipt_nonce(text: &str) -> io::Result<[u8; 32]> {
    bound_file_nonce(text, DESKTOP_SHUTDOWN_RECEIPT_SCHEMA)
}

fn read_private_receipt(file: &mut File) -> io::Result<String> {
    if file.metadata()?.len() > DESKTOP_SHUTDOWN_RECEIPT_MAX_BYTES {
        return Err(invalid_receipt("desktop shutdown receipt is too large"));
    }
    let mut text = String::new();
    file.take(DESKTOP_SHUTDOWN_RECEIPT_MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > DESKTOP_SHUTDOWN_RECEIPT_MAX_BYTES {
        return Err(invalid_receipt("desktop shutdown receipt is too large"));
    }
    Ok(text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopShutdownReceiptArm {
    pub nonce: [u8; 32],
    pub created_this_attempt: bool,
}

fn publish_bound_private_file(
    path: &Path,
    contents: &str,
    _lifecycle_nonce: &[u8; 32],
) -> io::Result<bool> {
    use rand::RngCore as _;

    let mut publication_nonce = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut publication_nonce);
    let staging = path.with_file_name(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("shutdown-boundary"),
        std::process::id(),
        hex::encode(publication_nonce)
    ));
    let mut staging_file = create_new_private(&staging)?;
    if let Err(error) = staging_file
        .write_all(contents.as_bytes())
        .and_then(|_| staging_file.sync_all())
    {
        drop(staging_file);
        let _ = std::fs::remove_file(&staging);
        return Err(error);
    }
    drop(staging_file);
    match publish_private_no_replace(&staging, path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let _ = std::fs::remove_file(&staging);
            Ok(false)
        }
        Err(error) => {
            let _ = std::fs::remove_file(&staging);
            Err(error)
        }
    }
}

pub fn durably_publish_new_private(path: &Path, contents: &[u8]) -> io::Result<bool> {
    use rand::RngCore as _;

    let mut staging_nonce = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut staging_nonce);
    let staging = path.with_file_name(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("private"),
        std::process::id(),
        hex::encode(staging_nonce)
    ));
    let mut staging_file = create_new_private(&staging)?;
    if let Err(error) = staging_file
        .write_all(contents)
        .and_then(|_| staging_file.sync_all())
    {
        drop(staging_file);
        let _ = std::fs::remove_file(&staging);
        return Err(error);
    }
    drop(staging_file);
    match publish_private_no_replace(&staging, path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let _ = std::fs::remove_file(&staging);
            Ok(false)
        }
        Err(error) => {
            let _ = std::fs::remove_file(&staging);
            Err(error)
        }
    }
}

pub fn durably_replace_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    use rand::RngCore as _;

    let mut staging_nonce = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut staging_nonce);
    let staging = path.with_file_name(format!(
        ".{}.{}.{}.replace",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("private"),
        std::process::id(),
        hex::encode(staging_nonce)
    ));
    let mut staging_file = create_new_private(&staging)?;
    if let Err(error) = staging_file
        .write_all(contents)
        .and_then(|_| staging_file.sync_all())
    {
        drop(staging_file);
        let _ = std::fs::remove_file(&staging);
        return Err(error);
    }
    drop(staging_file);
    if let Err(error) = replace_private_write_through(&staging, path) {
        let _ = std::fs::remove_file(&staging);
        return Err(error);
    }
    let final_file = open_private(path)?;
    validate_private(&final_file, path)
}

fn worker_quiescence_hex32(value: &str, field: &str) -> io::Result<[u8; 32]> {
    let bytes = hex::decode(value)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("invalid {field} hex")))?;
    bytes.try_into().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{field} must contain exactly 32 bytes"),
        )
    })
}

fn worker_quiescence_eq(left: &[u8; 32], right: &[u8; 32]) -> bool {
    left.iter()
        .zip(right.iter())
        .fold(0u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

fn worker_quiescence_deadline_valid(deadline_ms: u64) -> bool {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(u64::MAX);
    deadline_ms >= now_ms
        && deadline_ms.saturating_sub(now_ms) <= u64::from(DESKTOP_WORKER_QUIESCENCE_MAX_TIMEOUT_MS)
}

fn worker_quiescence_field<'a>(lines: &mut std::str::Lines<'a>, name: &str) -> io::Result<&'a str> {
    lines
        .next()
        .and_then(|line| line.strip_prefix(name))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("worker quiescence field missing {name}"),
            )
        })
}

fn worker_quiescence_io_context(error: io::Error, operation: &str) -> io::Error {
    let kind = error.kind();
    let detail = match error.raw_os_error() {
        Some(code) => format!("{error} (OS error {code})"),
        None => error.to_string(),
    };
    io::Error::new(kind, format!("{operation}: {detail}"))
}

fn worker_quiescence_paths(data_dir: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let canonical = data_dir.canonicalize()?;
    let control_dir = canonical.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    validate_private_directory(&control_dir)?;
    Ok((
        control_dir.join(DESKTOP_WORKER_QUIESCENCE_REQUEST_FILE_NAME),
        control_dir.join(DESKTOP_WORKER_QUIESCENCE_RESPONSE_FILE_NAME),
    ))
}

pub fn publish_desktop_worker_quiescence_request(
    data_dir: &Path,
    token: &[u8; 32],
    request: DesktopWorkerQuiescenceRequest,
) -> io::Result<bool> {
    if request.pid == 0
        || request.timeout_ms == 0
        || request.timeout_ms > DESKTOP_WORKER_QUIESCENCE_MAX_TIMEOUT_MS
        || !worker_quiescence_deadline_valid(request.lease_deadline_unix_ms)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "worker quiescence request has invalid pid or timeout",
        ));
    }
    let (path, _) = worker_quiescence_paths(data_dir)?;
    let action = match request.action {
        DesktopWorkerQuiescenceAction::Quiesce => "quiesce",
        DesktopWorkerQuiescenceAction::Resume => "resume",
    };
    let contents = format!(
        "{DESKTOP_WORKER_QUIESCENCE_REQUEST_SCHEMA}\npid={}\ntoken={}\nnonce={}\nrequest_id={}\naction={action}\ntimeout_ms={}\nlease_deadline_unix_ms={}\n",
        request.pid,
        hex::encode(token),
        hex::encode(request.receipt_nonce),
        hex::encode(request.request_id),
        request.timeout_ms,
        request.lease_deadline_unix_ms,
    );
    durably_publish_new_private(&path, contents.as_bytes())
}

pub fn take_desktop_worker_quiescence_request(
    data_dir: &Path,
    expected_pid: u32,
    expected_token: &[u8; 32],
    expected_nonce: &[u8; 32],
) -> io::Result<Option<DesktopWorkerQuiescenceRequest>> {
    use rand::RngCore as _;

    let (path, _) = worker_quiescence_paths(data_dir).map_err(|error| {
        worker_quiescence_io_context(error, "prepare worker quiescence request path")
    })?;
    let control_dir = path
        .parent()
        .expect("worker quiescence request path always has its control directory");
    let _namespace = acquire_private_directory_namespace_lock(control_dir).map_err(|error| {
        worker_quiescence_io_context(error, "lock worker quiescence request namespace")
    })?;
    let mut claim_nonce = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut claim_nonce);
    let claim = path.with_file_name(format!(
        ".worker-quiescence-{}-{}.claim",
        std::process::id(),
        hex::encode(claim_nonce)
    ));
    match std::fs::rename(&path, &claim) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(worker_quiescence_io_context(
                error,
                "claim worker quiescence request",
            ));
        }
    }
    let mut file = match open_private(&claim) {
        Ok(file) => file,
        Err(error) => {
            let mut contextual =
                worker_quiescence_io_context(error, "open claimed worker quiescence request");
            if let Err(cleanup_error) = std::fs::remove_file(&claim) {
                contextual = io::Error::new(
                    contextual.kind(),
                    format!(
                        "{contextual}; remove unopenable claimed worker quiescence request failed ({:?}): {cleanup_error}",
                        cleanup_error.kind()
                    ),
                );
            }
            return Err(contextual);
        }
    };
    let parsed = (|| {
        if file.metadata()?.len() > DESKTOP_WORKER_QUIESCENCE_MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "worker quiescence request exceeds size limit",
            ));
        }
        let mut text = String::new();
        std::io::Read::by_ref(&mut file)
            .take(DESKTOP_WORKER_QUIESCENCE_MAX_BYTES + 1)
            .read_to_string(&mut text)?;
        if text.len() as u64 > DESKTOP_WORKER_QUIESCENCE_MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "worker quiescence request exceeds size limit",
            ));
        }
        let mut lines = text.lines();
        if lines.next() != Some(DESKTOP_WORKER_QUIESCENCE_REQUEST_SCHEMA) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid worker quiescence request schema",
            ));
        }
        let pid = worker_quiescence_field(&mut lines, "pid=")?
            .parse::<u32>()
            .map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid worker quiescence pid")
            })?;
        let token =
            worker_quiescence_hex32(worker_quiescence_field(&mut lines, "token=")?, "token")?;
        let nonce =
            worker_quiescence_hex32(worker_quiescence_field(&mut lines, "nonce=")?, "nonce")?;
        let request_id = worker_quiescence_hex32(
            worker_quiescence_field(&mut lines, "request_id=")?,
            "request_id",
        )?;
        let action = match worker_quiescence_field(&mut lines, "action=")? {
            "quiesce" => DesktopWorkerQuiescenceAction::Quiesce,
            "resume" => DesktopWorkerQuiescenceAction::Resume,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid worker quiescence action",
                ));
            }
        };
        let timeout_ms = worker_quiescence_field(&mut lines, "timeout_ms=")?
            .parse::<u32>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid timeout_ms"))?;
        let lease_deadline_unix_ms =
            worker_quiescence_field(&mut lines, "lease_deadline_unix_ms=")?
                .parse::<u64>()
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid lease deadline")
                })?;
        if lines.next().is_some()
            || pid != expected_pid
            || !worker_quiescence_eq(&token, expected_token)
            || !worker_quiescence_eq(&nonce, expected_nonce)
            || timeout_ms == 0
            || timeout_ms > DESKTOP_WORKER_QUIESCENCE_MAX_TIMEOUT_MS
            || !worker_quiescence_deadline_valid(lease_deadline_unix_ms)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "worker quiescence request failed exact identity or bounds checks",
            ));
        }
        Ok(DesktopWorkerQuiescenceRequest {
            pid,
            receipt_nonce: nonce,
            request_id,
            action,
            timeout_ms,
            lease_deadline_unix_ms,
        })
    })();
    let removal = durably_remove_private_while_open(&file, &claim);
    drop(file);
    removal.map_err(|error| {
        worker_quiescence_io_context(error, "durably remove claimed worker quiescence request")
    })?;
    parsed.map(Some).map_err(|error| {
        worker_quiescence_io_context(
            error,
            "read or authenticate claimed worker quiescence request",
        )
    })
}

pub fn publish_desktop_worker_quiescence_response(
    data_dir: &Path,
    response: DesktopWorkerQuiescenceResponse,
) -> io::Result<()> {
    if response.pid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "worker quiescence response has invalid pid",
        ));
    }
    let (_, path) = worker_quiescence_paths(data_dir)?;
    let status = match response.status {
        DesktopWorkerQuiescenceStatus::Quiesced => "quiesced",
        DesktopWorkerQuiescenceStatus::Busy => "busy",
        DesktopWorkerQuiescenceStatus::Resumed => "resumed",
        DesktopWorkerQuiescenceStatus::Unsupported => "unsupported",
        DesktopWorkerQuiescenceStatus::Error => "error",
    };
    let contents = format!(
        "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid={}\nnonce={}\nrequest_id={}\nstatus={status}\nactive_jobs={}\n",
        response.pid,
        hex::encode(response.receipt_nonce),
        hex::encode(response.request_id),
        response.active_jobs,
    );
    durably_replace_private(&path, contents.as_bytes())
}

pub fn read_desktop_worker_quiescence_response(
    data_dir: &Path,
    expected_pid: u32,
    expected_nonce: &[u8; 32],
    expected_request_id: &[u8; 32],
) -> io::Result<Option<DesktopWorkerQuiescenceResponse>> {
    let (_, path) = worker_quiescence_paths(data_dir)?;
    let mut file = match open_private(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if file.metadata()?.len() > DESKTOP_WORKER_QUIESCENCE_MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "worker quiescence response exceeds size limit",
        ));
    }
    let mut text = String::new();
    std::io::Read::by_ref(&mut file)
        .take(DESKTOP_WORKER_QUIESCENCE_MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > DESKTOP_WORKER_QUIESCENCE_MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "worker quiescence response exceeds size limit",
        ));
    }
    let mut lines = text.lines();
    if lines.next() != Some(DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid worker quiescence response schema",
        ));
    }
    let pid = worker_quiescence_field(&mut lines, "pid=")?
        .parse::<u32>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid worker quiescence pid"))?;
    if pid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "worker quiescence response has invalid pid",
        ));
    }
    let receipt_nonce =
        worker_quiescence_hex32(worker_quiescence_field(&mut lines, "nonce=")?, "nonce")?;
    let request_id = worker_quiescence_hex32(
        worker_quiescence_field(&mut lines, "request_id=")?,
        "request_id",
    )?;
    let status = match worker_quiescence_field(&mut lines, "status=")? {
        "quiesced" => DesktopWorkerQuiescenceStatus::Quiesced,
        "busy" => DesktopWorkerQuiescenceStatus::Busy,
        "resumed" => DesktopWorkerQuiescenceStatus::Resumed,
        "unsupported" => DesktopWorkerQuiescenceStatus::Unsupported,
        "error" => DesktopWorkerQuiescenceStatus::Error,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid worker quiescence response status",
            ));
        }
    };
    let active_jobs = worker_quiescence_field(&mut lines, "active_jobs=")?
        .parse::<u64>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid active_jobs"))?;
    if lines.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "worker quiescence response contains trailing fields",
        ));
    }
    let pid_matches = pid == expected_pid;
    let nonce_matches = worker_quiescence_eq(&receipt_nonce, expected_nonce);
    let request_id_matches = worker_quiescence_eq(&request_id, expected_request_id);
    if !(pid_matches && nonce_matches && request_id_matches) {
        return Ok(None);
    }
    Ok(Some(DesktopWorkerQuiescenceResponse {
        pid,
        receipt_nonce,
        request_id,
        status,
        active_jobs,
    }))
}

pub fn arm_desktop_shutdown_receipt(
    data_dir: &Path,
    token: &[u8; 32],
    executable: &Path,
    genesis: &Path,
) -> io::Result<DesktopShutdownReceiptArm> {
    use rand::RngCore as _;

    let canonical_data_dir = data_dir.canonicalize()?;
    let control_dir = canonical_data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    validate_private_directory(&control_dir)?;
    let receipt = control_dir.join(DESKTOP_SHUTDOWN_RECEIPT_FILE_NAME);
    match open_private(&receipt) {
        Ok(mut file) => {
            let actual = read_private_receipt(&mut file)?;
            let nonce = receipt_nonce(&actual)?;
            let (_, expected) = desktop_shutdown_receipt_payload(
                &canonical_data_dir,
                token,
                &nonce,
                executable,
                genesis,
            )?;
            if actual != expected {
                return Err(invalid_receipt(
                    "existing desktop shutdown receipt does not match this node identity",
                ));
            }
            drop(file);
            durably_replace_private(&receipt, expected.as_bytes())?;
            return Ok(DesktopShutdownReceiptArm {
                nonce,
                created_this_attempt: false,
            });
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let ack = control_dir.join(DESKTOP_SHUTDOWN_ACK_FILE_NAME);
    match open_private(&ack) {
        Ok(mut file) => {
            let text = read_private_receipt(&mut file)?;
            let old_nonce = bound_file_nonce(&text, DESKTOP_SHUTDOWN_ACK_SCHEMA)?;
            let (_, expected_ack) = desktop_shutdown_ack_payload(
                &canonical_data_dir,
                token,
                &old_nonce,
                executable,
                genesis,
            )?;
            if text != expected_ack {
                return Err(invalid_receipt(
                    "ACK-only shutdown residue does not match this exact node identity",
                ));
            }
            durably_remove_private_while_open(&file, &ack)?;
            drop(file);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let mut nonce = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let (receipt, expected) =
        desktop_shutdown_receipt_payload(&canonical_data_dir, token, &nonce, executable, genesis)?;
    match publish_bound_private_file(&receipt, &expected, &nonce) {
        Ok(true) => Ok(DesktopShutdownReceiptArm {
            nonce,
            created_this_attempt: true,
        }),
        Ok(false) => {
            let mut file = open_private(&receipt)?;
            let actual = read_private_receipt(&mut file)?;
            let nonce = receipt_nonce(&actual)?;
            let (_, expected) =
                desktop_shutdown_receipt_payload(data_dir, token, &nonce, executable, genesis)?;
            if actual != expected {
                return Err(invalid_receipt(
                    "existing desktop shutdown receipt does not match this node identity",
                ));
            }
            drop(file);
            durably_replace_private(&receipt, expected.as_bytes())?;
            Ok(DesktopShutdownReceiptArm {
                nonce,
                created_this_attempt: false,
            })
        }
        Err(error) => Err(error),
    }
}

pub fn validate_desktop_shutdown_receipt(
    data_dir: &Path,
    token: &[u8; 32],
    nonce: &[u8; 32],
    executable: &Path,
    genesis: &Path,
) -> io::Result<bool> {
    let (receipt, expected) =
        desktop_shutdown_receipt_payload(data_dir, token, nonce, executable, genesis)?;
    let mut file = match open_private(&receipt) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let actual = read_private_receipt(&mut file)?;
    if actual != expected {
        return Err(invalid_receipt(
            "desktop shutdown receipt does not match this node identity",
        ));
    }
    Ok(true)
}

pub fn load_desktop_shutdown_receipt_nonce(
    data_dir: &Path,
    token: &[u8; 32],
    executable: &Path,
    genesis: &Path,
) -> io::Result<Option<[u8; 32]>> {
    let data_dir = data_dir.canonicalize()?;
    let receipt = data_dir
        .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
        .join(DESKTOP_SHUTDOWN_RECEIPT_FILE_NAME);
    let mut file = match open_private(&receipt) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let actual = read_private_receipt(&mut file)?;
    let nonce = receipt_nonce(&actual)?;
    let (_, expected) =
        desktop_shutdown_receipt_payload(&data_dir, token, &nonce, executable, genesis)?;
    if actual != expected {
        return Err(invalid_receipt(
            "desktop shutdown receipt does not match this recovery node identity",
        ));
    }
    Ok(Some(nonce))
}

pub fn acknowledge_desktop_shutdown_receipt(
    data_dir: &Path,
    token: &[u8; 32],
    nonce: &[u8; 32],
    executable: &Path,
    genesis: &Path,
) -> io::Result<()> {
    let (receipt, expected_receipt) =
        desktop_shutdown_receipt_payload(data_dir, token, nonce, executable, genesis)?;
    let mut receipt_file = open_private(&receipt)?;
    let actual = read_private_receipt(&mut receipt_file)?;
    if actual != expected_receipt {
        return Err(invalid_receipt(
            "desktop shutdown receipt does not match this node identity",
        ));
    }
    let (ack, expected_ack) =
        desktop_shutdown_ack_payload(data_dir, token, nonce, executable, genesis)?;
    let created = publish_bound_private_file(&ack, &expected_ack, nonce)?;
    if !created {
        let mut ack_file = open_private(&ack)?;
        if read_private_receipt(&mut ack_file)? != expected_ack {
            return Err(invalid_receipt(
                "existing desktop shutdown ACK does not match this node identity",
            ));
        }
    }
    Ok(())
}

pub fn validate_desktop_shutdown_ack(
    data_dir: &Path,
    token: &[u8; 32],
    nonce: &[u8; 32],
    executable: &Path,
    genesis: &Path,
) -> io::Result<bool> {
    let (ack, expected) =
        desktop_shutdown_ack_payload(data_dir, token, nonce, executable, genesis)?;
    let mut file = match open_private(&ack) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if read_private_receipt(&mut file)? != expected {
        return Err(invalid_receipt(
            "desktop shutdown ACK does not match this node identity",
        ));
    }
    Ok(true)
}

pub fn consume_desktop_shutdown_ack(
    data_dir: &Path,
    token: &[u8; 32],
    nonce: &[u8; 32],
    executable: &Path,
    genesis: &Path,
) -> io::Result<()> {
    let (receipt, expected_receipt) =
        desktop_shutdown_receipt_payload(data_dir, token, nonce, executable, genesis)?;
    let (ack, expected_ack) =
        desktop_shutdown_ack_payload(data_dir, token, nonce, executable, genesis)?;
    let mut receipt_file = open_private(&receipt)?;
    let mut ack_file = open_private(&ack)?;
    if read_private_receipt(&mut receipt_file)? != expected_receipt
        || read_private_receipt(&mut ack_file)? != expected_ack
    {
        return Err(invalid_receipt(
            "desktop shutdown marker/ACK pair does not match this node identity",
        ));
    }
    durably_remove_private_while_open(&ack_file, &ack)?;
    drop(ack_file);
    durably_remove_private_while_open(&receipt_file, &receipt)?;
    drop(receipt_file);
    Ok(())
}

pub fn cancel_desktop_shutdown_receipt_before_spawn(
    data_dir: &Path,
    token: &[u8; 32],
    nonce: &[u8; 32],
    executable: &Path,
    genesis: &Path,
) -> io::Result<()> {
    let (receipt, expected) =
        desktop_shutdown_receipt_payload(data_dir, token, nonce, executable, genesis)?;
    let mut file = open_private(&receipt)?;
    if read_private_receipt(&mut file)? != expected {
        return Err(invalid_receipt(
            "desktop shutdown receipt does not match the failed spawn attempt",
        ));
    }
    durably_remove_private_while_open(&file, &receipt)?;
    drop(file);
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopShutdownLifecycleState {
    Clear,
    Armed,
    AckOnly,
    ArmedAndAcked,
}

impl DesktopShutdownLifecycleState {
    pub fn is_clear(self) -> bool {
        self == Self::Clear
    }
}

pub fn desktop_shutdown_lifecycle_state(
    data_dir: &Path,
) -> io::Result<DesktopShutdownLifecycleState> {
    let data_dir = data_dir.canonicalize()?;
    let control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    let receipt = control_dir.join(DESKTOP_SHUTDOWN_RECEIPT_FILE_NAME);
    let ack = control_dir.join(DESKTOP_SHUTDOWN_ACK_FILE_NAME);
    let exists = |path: &Path| -> io::Result<bool> {
        match std::fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    };
    let receipt_exists = exists(&receipt)?;
    let ack_exists = exists(&ack)?;
    if !receipt_exists && !ack_exists {
        return Ok(DesktopShutdownLifecycleState::Clear);
    }
    validate_private_directory(&control_dir)?;
    if receipt_exists {
        let _ = open_private(&receipt)?;
    }
    if ack_exists {
        let _ = open_private(&ack)?;
    }
    Ok(match (receipt_exists, ack_exists) {
        (true, true) => DesktopShutdownLifecycleState::ArmedAndAcked,
        (true, false) => DesktopShutdownLifecycleState::Armed,
        (false, true) => DesktopShutdownLifecycleState::AckOnly,
        (false, false) => DesktopShutdownLifecycleState::Clear,
    })
}

pub fn desktop_shutdown_receipt_exists(data_dir: &Path) -> io::Result<bool> {
    Ok(matches!(
        desktop_shutdown_lifecycle_state(data_dir)?,
        DesktopShutdownLifecycleState::Armed | DesktopShutdownLifecycleState::ArmedAndAcked
    ))
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

    #[cfg(target_os = "macos")]
    mod macos_acl {
        use super::*;
        use std::ffi::c_void;
        use std::os::fd::AsRawFd as _;

        const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
        const ACL_FIRST_ENTRY: libc::c_int = 0;

        unsafe extern "C" {
            fn acl_free(object: *mut c_void) -> libc::c_int;
            fn acl_get_entry(
                acl: *mut c_void,
                entry_id: libc::c_int,
                entry: *mut *mut c_void,
            ) -> libc::c_int;
            fn acl_get_fd(fd: libc::c_int) -> *mut c_void;
            fn acl_get_fd_np(fd: libc::c_int, acl_type: libc::c_int) -> *mut c_void;
            fn acl_init(count: libc::c_int) -> *mut c_void;
            fn acl_set_fd(fd: libc::c_int, acl: *mut c_void) -> libc::c_int;
            fn acl_set_fd_np(
                fd: libc::c_int,
                acl: *mut c_void,
                acl_type: libc::c_int,
            ) -> libc::c_int;
        }

        struct Acl(*mut c_void);

        impl Drop for Acl {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        acl_free(self.0);
                    }
                }
            }
        }

        pub(super) fn strip(file: &File) -> io::Result<()> {
            let empty = Acl(unsafe { acl_init(0) });
            if empty.0.is_null() {
                return Err(io::Error::last_os_error());
            }
            if unsafe { acl_set_fd(file.as_raw_fd(), empty.0) } != 0
                && unsafe { acl_set_fd_np(file.as_raw_fd(), empty.0, ACL_TYPE_EXTENDED) } != 0
            {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::NotFound {
                    return Err(error);
                }
            }
            Ok(())
        }

        pub(super) fn validate_absent(file: &File, path: &Path, object: &str) -> io::Result<()> {
            let mut acl = Acl(unsafe { acl_get_fd(file.as_raw_fd()) });
            if acl.0.is_null() {
                acl = Acl(unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) });
            }
            if acl.0.is_null() {
                let error = io::Error::last_os_error();
                return if error.kind() == io::ErrorKind::NotFound {
                    Ok(())
                } else {
                    Err(error)
                };
            }
            let mut entry = std::ptr::null_mut();
            match unsafe { acl_get_entry(acl.0, ACL_FIRST_ENTRY, &mut entry) } {
                0 => Err(permission_error(format!(
                    "private {object} {} must not contain an extended ACL",
                    path.display()
                ))),
                _ => {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() == Some(libc::EINVAL) {
                        Ok(())
                    } else {
                        Err(error)
                    }
                }
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    mod macos_acl {
        use super::*;

        pub(super) fn strip(_file: &File) -> io::Result<()> {
            Ok(())
        }

        pub(super) fn validate_absent(_file: &File, _path: &Path, _object: &str) -> io::Result<()> {
            Ok(())
        }
    }

    fn validate_owner_as(
        metadata: &fs::Metadata,
        path: &Path,
        object: &str,
        effective_uid: libc::uid_t,
    ) -> io::Result<()> {
        if metadata.uid() != effective_uid {
            return Err(permission_error(format!(
                "private {object} {} must be owned by effective uid {effective_uid} (found uid {})",
                path.display(),
                metadata.uid()
            )));
        }
        Ok(())
    }

    fn validate_owner(metadata: &fs::Metadata, path: &Path, object: &str) -> io::Result<()> {
        let effective_uid = unsafe { libc::geteuid() };
        validate_owner_as(metadata, path, object, effective_uid)
    }

    pub(super) fn validate_directory_component_no_link(path: &Path) -> io::Result<()> {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(permission_error(format!(
                "private directory tree contains a linked/non-directory component: {}",
                path.display()
            )));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn validate_owner_for_test(
        path: &Path,
        effective_uid: libc::uid_t,
    ) -> io::Result<()> {
        validate_owner_as(&fs::metadata(path)?, path, "file", effective_uid)
    }

    pub(super) fn create_new_private(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        let file = options.open(path)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        macos_acl::strip(&file)?;
        validate_private(&file, path)?;
        Ok(file)
    }

    pub(super) fn open_private(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
        let file = options.open(path)?;
        validate_private(&file, path)?;
        Ok(file)
    }

    pub(super) fn open_private_read_write(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
        let file = options.open(path)?;
        validate_private(&file, path)?;
        Ok(file)
    }

    pub(super) fn open_owned_private_read_write_repairing(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
        let file = options.open(path)?;
        if validate_private(&file, path).is_err() {
            tighten_open_owned_private(&file, path)?;
        }
        Ok(file)
    }

    pub(super) fn open_private_append_owned_migration(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .append(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
        let file = options.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(permission_error(format!(
                "private file is not a regular file: {}",
                path.display()
            )));
        }
        validate_owner(&metadata, path, "file")?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        macos_acl::strip(&file)?;
        validate_private(&file, path)?;
        Ok(file)
    }

    pub(super) fn open_owned_nofollow_read(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
        let file = options.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(permission_error(format!(
                "owner-controlled file is not a regular file: {}",
                path.display()
            )));
        }
        validate_owner(&metadata, path, "file")?;
        Ok(file)
    }

    pub(super) fn open_owned_nofollow_directory(path: &Path) -> io::Result<File> {
        let directory = open_private_directory(path)?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() {
            return Err(permission_error(format!(
                "owner-controlled path is not a directory: {}",
                path.display()
            )));
        }
        validate_owner(&metadata, path, "directory")?;
        Ok(directory)
    }

    pub(super) fn tighten_open_owned_private(file: &File, path: &Path) -> io::Result<()> {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(permission_error(format!(
                "owner-controlled file is not a regular file: {}",
                path.display()
            )));
        }
        validate_owner(&metadata, path, "file")?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        macos_acl::strip(file)?;
        validate_private(file, path)
    }

    pub(super) fn validate_private(file: &File, path: &Path) -> io::Result<()> {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(permission_error(format!(
                "private file is not a regular file: {}",
                path.display()
            )));
        }
        validate_owner(&metadata, path, "file")?;
        let mode = metadata.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(permission_error(format!(
                "private file {} must have mode 0600 (found {mode:04o})",
                path.display()
            )));
        }
        macos_acl::validate_absent(file, path, "file")?;
        Ok(())
    }

    pub(super) fn remove_private_while_open(file: &File, path: &Path) -> io::Result<()> {
        validate_private(file, path)?;
        fs::remove_file(path)
    }

    pub(super) fn durably_remove_private_while_open(file: &File, path: &Path) -> io::Result<()> {
        remove_private_while_open(file, path)?;
        super::sync_parent_directory(path)
    }

    fn open_private_directory(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.read(true).custom_flags(
            libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        );
        options.open(path)
    }

    fn validate_private_directory_handle(directory: &File, path: &Path) -> io::Result<()> {
        let metadata = directory.metadata()?;
        if !metadata.is_dir() {
            return Err(permission_error(format!(
                "private directory is not a directory: {}",
                path.display()
            )));
        }
        validate_owner(&metadata, path, "directory")?;
        let mode = metadata.permissions().mode() & 0o777;
        if mode != 0o700 {
            return Err(permission_error(format!(
                "private directory {} must have mode 0700 (found {mode:04o})",
                path.display()
            )));
        }
        macos_acl::validate_absent(directory, path, "directory")?;
        Ok(())
    }

    pub(super) fn create_new_private_directory(path: &Path) -> io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(path)?;
        let directory = open_private_directory(path)?;
        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
        macos_acl::strip(&directory)?;
        validate_private_directory_handle(&directory, path)?;
        super::sync_parent_directory(path)
    }

    pub(super) fn validate_private_directory(path: &Path) -> io::Result<()> {
        let directory = open_private_directory(path)?;
        validate_private_directory_handle(&directory, path)
    }

    pub(super) fn private_directory_identity(path: &Path) -> io::Result<String> {
        let directory = open_private_directory(path)?;
        validate_private_directory_handle(&directory, path)?;
        let metadata = directory.metadata()?;
        Ok(format!(
            "unix:{:016x}:{:016x}",
            metadata.dev(),
            metadata.ino()
        ))
    }

    pub(super) fn secure_private_directory(path: &Path) -> io::Result<()> {
        let directory = match open_private_directory(path) {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return create_new_private_directory(path);
            }
            Err(error) => return Err(error),
        };
        let metadata = directory.metadata()?;
        if !metadata.is_dir() {
            return Err(permission_error(format!(
                "private directory is not a directory: {}",
                path.display()
            )));
        }
        validate_owner(&metadata, path, "directory")?;
        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
        macos_acl::strip(&directory)?;
        validate_private_directory_handle(&directory, path)
    }

    pub(super) fn open_private_owned_migration(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
        let file = options.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(permission_error(format!(
                "private file is not a regular file: {}",
                path.display()
            )));
        }
        validate_owner(&metadata, path, "file")?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        macos_acl::strip(&file)?;
        validate_private(&file, path)?;
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(std::path::PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "arc-private-file-{label}-{}-{:016x}",
                std::process::id(),
                rand::random::<u64>()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn quiescence_test_dir(label: &str) -> (TestDir, PathBuf, PathBuf) {
        let dir = TestDir::new(label);
        let data_dir = dir.0.join("data");
        secure_private_directory_tree(&data_dir).unwrap();
        let control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        secure_private_directory_tree(&control_dir).unwrap();
        (dir, data_dir, control_dir)
    }

    fn quiescence_request_fixture(
        pid: u32,
        receipt_nonce: [u8; 32],
        request_id: [u8; 32],
        action: DesktopWorkerQuiescenceAction,
    ) -> DesktopWorkerQuiescenceRequest {
        DesktopWorkerQuiescenceRequest {
            pid,
            receipt_nonce,
            request_id,
            action,
            timeout_ms: 5_000,
            lease_deadline_unix_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64
                + 10_000,
        }
    }

    fn distinct_nonzero_pid(pid: u32) -> u32 {
        pid.checked_add(1).unwrap_or(1)
    }

    #[test]
    fn desktop_worker_quiescence_control_is_separate_authenticated_and_request_bound() {
        let (_dir, data_dir, _) = quiescence_test_dir("worker-quiescence-control");
        let token = [0x31; 32];
        let nonce = [0x42; 32];
        let request_id = [0x53; 32];
        let request = quiescence_request_fixture(
            std::process::id(),
            nonce,
            request_id,
            DesktopWorkerQuiescenceAction::Quiesce,
        );

        assert!(publish_desktop_worker_quiescence_request(&data_dir, &token, request).unwrap());
        assert!(!publish_desktop_worker_quiescence_request(&data_dir, &token, request).unwrap());
        assert!(
            take_desktop_worker_quiescence_request(
                &data_dir,
                std::process::id(),
                &[0x99; 32],
                &nonce,
            )
            .is_err()
        );

        assert!(publish_desktop_worker_quiescence_request(&data_dir, &token, request).unwrap());
        assert_eq!(
            take_desktop_worker_quiescence_request(&data_dir, std::process::id(), &token, &nonce,)
                .unwrap(),
            Some(request)
        );
        let response = DesktopWorkerQuiescenceResponse {
            pid: std::process::id(),
            receipt_nonce: nonce,
            request_id,
            status: DesktopWorkerQuiescenceStatus::Quiesced,
            active_jobs: 0,
        };
        publish_desktop_worker_quiescence_response(&data_dir, response).unwrap();
        assert_eq!(
            read_desktop_worker_quiescence_response(
                &data_dir,
                std::process::id(),
                &nonce,
                &request_id,
            )
            .unwrap(),
            Some(response)
        );
        assert_eq!(
            read_desktop_worker_quiescence_response(
                &data_dir,
                std::process::id(),
                &nonce,
                &[0x99; 32],
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn desktop_worker_quiescence_sequential_requests_wait_for_exact_reply() {
        let (_dir, data_dir, _) = quiescence_test_dir("worker-quiescence-sequential");
        let pid = std::process::id();
        let token = [0x31; 32];
        let nonce = [0x42; 32];
        let first_request_id = [0x51; 32];
        let second_request_id = [0x52; 32];

        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &first_request_id)
                .unwrap(),
            None
        );

        let first_quiesce = quiescence_request_fixture(
            pid,
            nonce,
            first_request_id,
            DesktopWorkerQuiescenceAction::Quiesce,
        );
        assert!(
            publish_desktop_worker_quiescence_request(&data_dir, &token, first_quiesce).unwrap()
        );
        assert_eq!(
            take_desktop_worker_quiescence_request(&data_dir, pid, &token, &nonce).unwrap(),
            Some(first_quiesce)
        );
        let first_quiesced = DesktopWorkerQuiescenceResponse {
            pid,
            receipt_nonce: nonce,
            request_id: first_request_id,
            status: DesktopWorkerQuiescenceStatus::Quiesced,
            active_jobs: 0,
        };
        publish_desktop_worker_quiescence_response(&data_dir, first_quiesced).unwrap();
        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &first_request_id)
                .unwrap(),
            Some(first_quiesced)
        );

        let first_resume = quiescence_request_fixture(
            pid,
            nonce,
            first_request_id,
            DesktopWorkerQuiescenceAction::Resume,
        );
        assert!(
            publish_desktop_worker_quiescence_request(&data_dir, &token, first_resume).unwrap()
        );
        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &first_request_id)
                .unwrap(),
            Some(first_quiesced)
        );
        assert_eq!(
            take_desktop_worker_quiescence_request(&data_dir, pid, &token, &nonce).unwrap(),
            Some(first_resume)
        );
        let first_resumed = DesktopWorkerQuiescenceResponse {
            pid,
            receipt_nonce: nonce,
            request_id: first_request_id,
            status: DesktopWorkerQuiescenceStatus::Resumed,
            active_jobs: 0,
        };
        publish_desktop_worker_quiescence_response(&data_dir, first_resumed).unwrap();
        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &first_request_id)
                .unwrap(),
            Some(first_resumed)
        );

        let second_quiesce = quiescence_request_fixture(
            pid,
            nonce,
            second_request_id,
            DesktopWorkerQuiescenceAction::Quiesce,
        );
        assert!(
            publish_desktop_worker_quiescence_request(&data_dir, &token, second_quiesce).unwrap()
        );
        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &second_request_id)
                .unwrap(),
            None
        );
        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &first_request_id)
                .unwrap(),
            Some(first_resumed)
        );
        assert_eq!(
            take_desktop_worker_quiescence_request(&data_dir, pid, &token, &nonce).unwrap(),
            Some(second_quiesce)
        );
        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &second_request_id)
                .unwrap(),
            None
        );

        let second_resume = quiescence_request_fixture(
            pid,
            nonce,
            second_request_id,
            DesktopWorkerQuiescenceAction::Resume,
        );
        assert!(
            publish_desktop_worker_quiescence_request(&data_dir, &token, second_resume).unwrap()
        );
        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &second_request_id)
                .unwrap(),
            None
        );

        let second_quiesced = DesktopWorkerQuiescenceResponse {
            pid,
            receipt_nonce: nonce,
            request_id: second_request_id,
            status: DesktopWorkerQuiescenceStatus::Quiesced,
            active_jobs: 0,
        };
        publish_desktop_worker_quiescence_response(&data_dir, second_quiesced).unwrap();
        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &second_request_id)
                .unwrap(),
            Some(second_quiesced)
        );
        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &first_request_id)
                .unwrap(),
            None
        );

        assert_eq!(
            take_desktop_worker_quiescence_request(&data_dir, pid, &token, &nonce).unwrap(),
            Some(second_resume)
        );
        let second_resumed = DesktopWorkerQuiescenceResponse {
            pid,
            receipt_nonce: nonce,
            request_id: second_request_id,
            status: DesktopWorkerQuiescenceStatus::Resumed,
            active_jobs: 2,
        };
        publish_desktop_worker_quiescence_response(&data_dir, second_resumed).unwrap();
        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &second_request_id)
                .unwrap(),
            Some(second_resumed)
        );
    }

    #[test]
    fn desktop_worker_quiescence_stale_lifecycle_identity_is_pending_and_preserves_receipt() {
        let (dir, token, executable, genesis) =
            shutdown_fixture("worker-quiescence-stale-lifecycle");
        let arm = arm_desktop_shutdown_receipt(&dir.0, &token, &executable, &genesis).unwrap();
        let current_pid = std::process::id();
        let old_pid = distinct_nonzero_pid(current_pid);
        let current_nonce = arm.nonce;
        let mut old_nonce = current_nonce;
        old_nonce[0] ^= 0xff;
        let current_request_id = [0x61; 32];
        let old_request_id = [0x62; 32];
        let response_path = dir
            .0
            .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
            .join(DESKTOP_WORKER_QUIESCENCE_RESPONSE_FILE_NAME);

        let stale_identities = [
            (old_pid, current_nonce, current_request_id),
            (current_pid, old_nonce, current_request_id),
            (current_pid, current_nonce, old_request_id),
            (old_pid, old_nonce, old_request_id),
        ];
        for (stale_pid, stale_nonce, stale_request_id) in stale_identities {
            for status in [
                DesktopWorkerQuiescenceStatus::Quiesced,
                DesktopWorkerQuiescenceStatus::Resumed,
            ] {
                let stale = DesktopWorkerQuiescenceResponse {
                    pid: stale_pid,
                    receipt_nonce: stale_nonce,
                    request_id: stale_request_id,
                    status,
                    active_jobs: 0,
                };
                publish_desktop_worker_quiescence_response(&dir.0, stale).unwrap();
                assert_eq!(
                    read_desktop_worker_quiescence_response(
                        &dir.0,
                        current_pid,
                        &current_nonce,
                        &current_request_id,
                    )
                    .unwrap(),
                    None
                );
                assert!(response_path.is_file());
                assert_eq!(
                    read_desktop_worker_quiescence_response(
                        &dir.0,
                        stale_pid,
                        &stale_nonce,
                        &stale_request_id,
                    )
                    .unwrap(),
                    Some(stale)
                );
            }
        }

        assert!(
            validate_desktop_shutdown_receipt(&dir.0, &token, &arm.nonce, &executable, &genesis)
                .unwrap()
        );
        assert_eq!(
            desktop_shutdown_lifecycle_state(&dir.0).unwrap(),
            DesktopShutdownLifecycleState::Armed
        );

        for (status, active_jobs) in [
            (DesktopWorkerQuiescenceStatus::Busy, 3),
            (DesktopWorkerQuiescenceStatus::Unsupported, 0),
            (DesktopWorkerQuiescenceStatus::Error, 1),
            (DesktopWorkerQuiescenceStatus::Quiesced, 0),
            (DesktopWorkerQuiescenceStatus::Resumed, 0),
        ] {
            let exact = DesktopWorkerQuiescenceResponse {
                pid: current_pid,
                receipt_nonce: current_nonce,
                request_id: current_request_id,
                status,
                active_jobs,
            };
            publish_desktop_worker_quiescence_response(&dir.0, exact).unwrap();
            assert_eq!(
                read_desktop_worker_quiescence_response(
                    &dir.0,
                    current_pid,
                    &current_nonce,
                    &current_request_id,
                )
                .unwrap(),
                Some(exact)
            );
            for (wrong_pid, wrong_nonce, wrong_request_id) in stale_identities {
                assert_eq!(
                    read_desktop_worker_quiescence_response(
                        &dir.0,
                        wrong_pid,
                        &wrong_nonce,
                        &wrong_request_id,
                    )
                    .unwrap(),
                    None
                );
            }
        }

        assert!(
            validate_desktop_shutdown_receipt(&dir.0, &token, &arm.nonce, &executable, &genesis)
                .unwrap()
        );
        assert_eq!(
            desktop_shutdown_lifecycle_state(&dir.0).unwrap(),
            DesktopShutdownLifecycleState::Armed
        );
    }

    #[test]
    fn desktop_worker_quiescence_malformed_trailing_and_oversized_responses_fail_closed() {
        let (_dir, data_dir, control_dir) = quiescence_test_dir("worker-quiescence-malformed");
        let response_path = control_dir.join(DESKTOP_WORKER_QUIESCENCE_RESPONSE_FILE_NAME);
        let expected_pid = std::process::id();
        let other_pid = distinct_nonzero_pid(expected_pid);
        let expected_nonce = [0x71; 32];
        let other_nonce = [0x72; 32];
        let expected_request_id = [0x73; 32];
        let other_request_id = [0x74; 32];
        let expected_nonce_hex = hex::encode(expected_nonce);
        let other_nonce_hex = hex::encode(other_nonce);
        let expected_request_hex = hex::encode(expected_request_id);
        let other_request_hex = hex::encode(other_request_id);

        let zero_pid_error = publish_desktop_worker_quiescence_response(
            &data_dir,
            DesktopWorkerQuiescenceResponse {
                pid: 0,
                receipt_nonce: expected_nonce,
                request_id: expected_request_id,
                status: DesktopWorkerQuiescenceStatus::Quiesced,
                active_jobs: 0,
            },
        )
        .unwrap_err();
        assert_eq!(zero_pid_error.kind(), io::ErrorKind::InvalidInput);
        assert!(!response_path.exists());

        let exact_valid = format!(
            "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid={expected_pid}\nnonce={expected_nonce_hex}\nrequest_id={expected_request_hex}\nstatus=quiesced\nactive_jobs=0\n"
        );
        let stale_valid = format!(
            "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid={other_pid}\nnonce={other_nonce_hex}\nrequest_id={other_request_hex}\nstatus=resumed\nactive_jobs=0\n"
        );
        let oversized_len = DESKTOP_WORKER_QUIESCENCE_MAX_BYTES as usize + 1;
        let mut oversized = stale_valid.as_bytes().to_vec();
        oversized.resize(oversized_len, b'a');

        let invalid_payloads: Vec<Vec<u8>> = vec![
            Vec::new(),
            format!(
                "arc.desktop.worker-quiescence-response.v2\npid={other_pid}\nnonce={other_nonce_hex}\nrequest_id={other_request_hex}\nstatus=resumed\nactive_jobs=0\n"
            )
            .into_bytes(),
            format!(
                "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid={other_pid}\nnonce={other_nonce_hex}\nrequest_id={other_request_hex}\nstatus=resumed\n"
            )
            .into_bytes(),
            format!(
                "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid=not-a-pid\nnonce={other_nonce_hex}\nrequest_id={other_request_hex}\nstatus=resumed\nactive_jobs=0\n"
            )
            .into_bytes(),
            format!(
                "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid=0\nnonce={other_nonce_hex}\nrequest_id={other_request_hex}\nstatus=resumed\nactive_jobs=0\n"
            )
            .into_bytes(),
            format!(
                "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid={other_pid}\nnonce=abcd\nrequest_id={other_request_hex}\nstatus=resumed\nactive_jobs=0\n"
            )
            .into_bytes(),
            format!(
                "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid={other_pid}\nnonce={other_nonce_hex}\nrequest_id=zzzz\nstatus=resumed\nactive_jobs=0\n"
            )
            .into_bytes(),
            format!(
                "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid={other_pid}\nnonce={other_nonce_hex}\nrequest_id={other_request_hex}\nstatus=draining\nactive_jobs=0\n"
            )
            .into_bytes(),
            format!(
                "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid={other_pid}\nnonce={other_nonce_hex}\nrequest_id={other_request_hex}\nstatus=resumed\nactive_jobs=many\n"
            )
            .into_bytes(),
            format!("{exact_valid}extra=1\n").into_bytes(),
            format!("{stale_valid}extra=1\n").into_bytes(),
            format!("{stale_valid}\n").into_bytes(),
            vec![0xff, 0xfe, 0xfd],
            oversized,
        ];

        for payload in invalid_payloads {
            durably_replace_private(&response_path, &payload).unwrap();
            let error = read_desktop_worker_quiescence_response(
                &data_dir,
                expected_pid,
                &expected_nonce,
                &expected_request_id,
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }

        let exact = DesktopWorkerQuiescenceResponse {
            pid: expected_pid,
            receipt_nonce: expected_nonce,
            request_id: expected_request_id,
            status: DesktopWorkerQuiescenceStatus::Quiesced,
            active_jobs: 0,
        };
        publish_desktop_worker_quiescence_response(&data_dir, exact).unwrap();
        assert_eq!(
            read_desktop_worker_quiescence_response(
                &data_dir,
                expected_pid,
                &expected_nonce,
                &expected_request_id,
            )
            .unwrap(),
            Some(exact)
        );
    }

    #[test]
    fn desktop_worker_quiescence_non_regular_response_path_fails_closed() {
        let (_dir, data_dir, control_dir) = quiescence_test_dir("worker-quiescence-non-regular");
        let response_path = control_dir.join(DESKTOP_WORKER_QUIESCENCE_RESPONSE_FILE_NAME);
        let pid = std::process::id();
        let nonce = [0x81; 32];
        let request_id = [0x82; 32];

        std::fs::create_dir(&response_path).unwrap();
        assert!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &request_id).is_err()
        );
        std::fs::remove_dir(&response_path).unwrap();

        #[cfg(windows)]
        {
            let stale_pid = distinct_nonzero_pid(pid);
            let stale_nonce = hex::encode([0x83; 32]);
            let stale_request_id = hex::encode([0x84; 32]);
            let stale_payload = format!(
                "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid={stale_pid}\nnonce={stale_nonce}\nrequest_id={stale_request_id}\nstatus=resumed\nactive_jobs=0\n"
            );
            std::fs::write(&response_path, stale_payload.as_bytes()).unwrap();
            let error =
                read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &request_id)
                    .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[cfg(unix)]
    #[test]
    fn desktop_worker_quiescence_unix_unsafe_response_file_and_directory_fail_closed() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let (dir, data_dir, control_dir) = quiescence_test_dir("worker-quiescence-unix-unsafe");
        let response_path = control_dir.join(DESKTOP_WORKER_QUIESCENCE_RESPONSE_FILE_NAME);
        let pid = std::process::id();
        let nonce = [0x91; 32];
        let request_id = [0x92; 32];
        let stale = DesktopWorkerQuiescenceResponse {
            pid: distinct_nonzero_pid(pid),
            receipt_nonce: [0x93; 32],
            request_id: [0x94; 32],
            status: DesktopWorkerQuiescenceStatus::Resumed,
            active_jobs: 0,
        };

        publish_desktop_worker_quiescence_response(&data_dir, stale).unwrap();
        std::fs::set_permissions(&response_path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let mode_error =
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &request_id)
                .unwrap_err();
        assert_eq!(mode_error.kind(), io::ErrorKind::PermissionDenied);

        std::fs::set_permissions(&response_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &request_id).unwrap(),
            None
        );

        std::fs::set_permissions(&control_dir, std::fs::Permissions::from_mode(0o750)).unwrap();
        let dir_error =
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &request_id)
                .unwrap_err();
        assert_eq!(dir_error.kind(), io::ErrorKind::PermissionDenied);
        std::fs::set_permissions(&control_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        std::fs::remove_file(&response_path).unwrap();
        let external_target = dir.0.join("external-response");
        let external_payload = format!(
            "{DESKTOP_WORKER_QUIESCENCE_RESPONSE_SCHEMA}\npid={pid}\nnonce={}\nrequest_id={}\nstatus=quiesced\nactive_jobs=0\n",
            hex::encode(nonce),
            hex::encode(request_id),
        );
        durably_replace_private(&external_target, external_payload.as_bytes()).unwrap();
        symlink(&external_target, &response_path).unwrap();

        assert!(
            read_desktop_worker_quiescence_response(&data_dir, pid, &nonce, &request_id).is_err()
        );
        assert!(
            read_desktop_worker_quiescence_response(
                &data_dir,
                stale.pid,
                &stale.receipt_nonce,
                &stale.request_id,
            )
            .is_err()
        );
        assert!(
            std::fs::symlink_metadata(&response_path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read(&external_target).unwrap(),
            external_payload.as_bytes()
        );
    }

    #[test]
    fn desktop_worker_quiescence_request_has_one_atomic_consumer() {
        use std::sync::Barrier;

        let dir = TestDir::new("worker-quiescence-single-consumer");
        let data_dir = dir.0.join("data");
        secure_private_directory_tree(&data_dir).unwrap();
        let control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        secure_private_directory_tree(&control_dir).unwrap();
        let token = [0x21; 32];
        let nonce = [0x32; 32];
        for round in 0..64 {
            let request = DesktopWorkerQuiescenceRequest {
                pid: std::process::id(),
                receipt_nonce: nonce,
                request_id: [round as u8; 32],
                action: DesktopWorkerQuiescenceAction::Quiesce,
                timeout_ms: 5_000,
                lease_deadline_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64
                    + 10_000,
            };
            assert!(
                publish_desktop_worker_quiescence_request(&data_dir, &token, request).unwrap(),
                "round {round}: request should publish"
            );
            let barrier = Barrier::new(3);
            let (first, second) = std::thread::scope(|scope| {
                let first = scope.spawn(|| {
                    barrier.wait();
                    take_desktop_worker_quiescence_request(
                        &data_dir,
                        std::process::id(),
                        &token,
                        &nonce,
                    )
                });
                let second = scope.spawn(|| {
                    barrier.wait();
                    take_desktop_worker_quiescence_request(
                        &data_dir,
                        std::process::id(),
                        &token,
                        &nonce,
                    )
                });
                barrier.wait();
                (first.join(), second.join())
            });

            enum ConsumerOutcome {
                Request,
                Empty,
                Error(io::Error),
                Panicked,
            }
            let outcome = |joined: std::thread::Result<
                io::Result<Option<DesktopWorkerQuiescenceRequest>>,
            >| {
                match joined {
                    Ok(Ok(Some(_))) => ConsumerOutcome::Request,
                    Ok(Ok(None)) => ConsumerOutcome::Empty,
                    Ok(Err(error)) => ConsumerOutcome::Error(error),
                    Err(_) => ConsumerOutcome::Panicked,
                }
            };
            let first = outcome(first);
            let second = outcome(second);
            let describe = |outcome: &ConsumerOutcome| match outcome {
                ConsumerOutcome::Request => "consumed request".to_owned(),
                ConsumerOutcome::Empty => "saw no request".to_owned(),
                ConsumerOutcome::Error(error) => {
                    format!("error ({:?}): {error}", error.kind())
                }
                ConsumerOutcome::Panicked => "worker panicked".to_owned(),
            };
            assert!(
                matches!(
                    (&first, &second),
                    (ConsumerOutcome::Request, ConsumerOutcome::Empty)
                        | (ConsumerOutcome::Empty, ConsumerOutcome::Request)
                ),
                "round {round}: expected exactly one consumer; first={}, second={}",
                describe(&first),
                describe(&second),
            );
        }
    }

    #[test]
    fn private_file_round_trip_and_no_replace() {
        let dir = TestDir::new("roundtrip");
        let path = dir.0.join("secret.json");
        let mut file = create_new_private(&path).unwrap();
        file.write_all(b"secret").unwrap();
        file.sync_all().unwrap();
        drop(file);
        open_private(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"secret");
        assert!(create_new_private(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"secret");
    }

    #[test]
    fn opened_consume_cannot_unlink_a_concurrently_published_replacement() {
        use std::io::Write as _;

        let dir = TestDir::new("consume-publish-race");
        let request = dir.0.join("request");
        let mut old = create_new_private(&request).unwrap();
        old.write_all(b"old").unwrap();
        old.sync_all().unwrap();
        drop(old);
        let opened_old = open_private(&request).unwrap();

        let staging = dir.0.join("request.new");
        let mut new = create_new_private(&staging).unwrap();
        new.write_all(b"new").unwrap();
        new.sync_all().unwrap();
        drop(new);
        let request_for_publisher = request.clone();
        let staging_for_publisher = staging.clone();
        let publisher = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match std::fs::hard_link(&staging_for_publisher, &request_for_publisher) {
                    Ok(()) => return,
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::AlreadyExists
                                | io::ErrorKind::PermissionDenied
                                | io::ErrorKind::WouldBlock
                        ) && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Err(error) => panic!("replacement publication failed: {error}"),
                }
            }
        });

        remove_private_while_open(&opened_old, &request).unwrap();
        drop(opened_old);
        publisher.join().unwrap();
        assert_eq!(std::fs::read(&request).unwrap(), b"new");
    }

    fn shutdown_fixture(
        label: &str,
    ) -> (TestDir, [u8; 32], std::path::PathBuf, std::path::PathBuf) {
        let dir = TestDir::new(label);
        secure_private_directory(&dir.0).unwrap();
        secure_private_directory_tree(&dir.0.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)).unwrap();
        let genesis = dir.0.join("stable-genesis.toml");
        durably_publish_new_private(&genesis, b"[chain]\nname='receipt-test'\n").unwrap();
        let executable = std::env::current_exe().unwrap();
        (dir, [0x5a; 32], executable, genesis)
    }

    #[test]
    fn operator_private_directory_tree_creates_nested_components_durably() {
        let root = TestDir::new("operator-private-tree");
        let nested = root.0.join("one").join("two").join("three");
        create_private_directory_tree(&nested).unwrap();
        for directory in [root.0.join("one"), root.0.join("one/two"), nested] {
            validate_private_directory(&directory).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn namespace_lock_drop_releases_inherited_duplicates_and_preserves_successors() {
        for prepare in [false, true] {
            let root = TestDir::new("namespace-inherited-descriptor");
            secure_private_directory_tree(&root.0).unwrap();
            let target = root.0.join("data-v3");
            secure_private_directory_tree(&target).unwrap();
            let owner = acquire_private_directory_namespace_lock(&target).unwrap();
            let inherited = owner.file.try_clone().unwrap();
            assert!(try_acquire_private_directory_namespace_lock(&target).is_err());
            if prepare {
                let prepared = owner.rebarrier_into_prepared().unwrap();
                assert!(try_acquire_private_directory_namespace_lock(&target).is_err());
                drop(prepared);
            } else {
                drop(owner);
            }
            let successor = try_acquire_private_directory_namespace_lock(&target)
                .expect("namespace ownership must unlock before inherited descriptors close");
            drop(inherited);
            assert!(try_acquire_private_directory_namespace_lock(&target).is_err());
            drop(successor);
            drop(try_acquire_private_directory_namespace_lock(&target).unwrap());
        }
    }

    #[test]
    fn private_directory_namespace_guard_preserves_children_across_rebarrier() {
        let root = TestDir::new("directory-namespace-guard");
        let requested = root.0.join("semantic-child");
        let guard = acquire_private_directory_namespace_lock(&requested).unwrap();
        guard.restore_interrupted().unwrap();
        create_private_directory_tree(guard.target()).unwrap();
        let payload = guard.target().join("history");
        let mut file = create_new_private(&payload).unwrap();
        file.write_all(b"canonical history").unwrap();
        file.sync_all().unwrap();
        drop(file);
        guard.rebarrier_existing().unwrap();
        assert_eq!(std::fs::read(&payload).unwrap(), b"canonical history");
    }

    #[test]
    fn namespace_sidecar_digest_is_parent_scoped_not_a_global_path_identity() {
        let root = TestDir::new("directory-namespace-parent-scope");
        let first_parent = root.0.join("first");
        let second_parent = root.0.join("second");
        create_private_directory_tree(&first_parent).unwrap();
        create_private_directory_tree(&second_parent).unwrap();
        let first = first_parent.join("same-leaf");
        let second = second_parent.join("same-leaf");

        assert_eq!(
            namespace_path_digest(&first).unwrap(),
            namespace_path_digest(&second).unwrap(),
            "the containing directory already scopes each deterministic sidecar"
        );
        assert!(
            !same_private_directory_namespace(&first, &second).unwrap(),
            "parent-scoped digests must never be reused as global namespace identities"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_case_aliases_share_one_absent_namespace_lock() {
        let root = TestDir::new("directory-namespace-macos-case-alias");
        secure_private_directory(&root.0).unwrap();
        let canonical = root.0.join("data-v0.8");
        let variant = root.0.join("DATA-V0.8");
        if macos_namespace_parent_is_case_sensitive(&root.0).unwrap() {
            assert_ne!(
                namespace_path_digest(&canonical).unwrap(),
                namespace_path_digest(&variant).unwrap()
            );
            assert!(!same_private_directory_namespace(&canonical, &variant).unwrap());
            return;
        }

        assert_eq!(
            namespace_path_digest(&canonical).unwrap(),
            namespace_path_digest(&variant).unwrap()
        );
        assert!(same_private_directory_namespace(&canonical, &variant).unwrap());
        let owner = try_acquire_private_directory_namespace_lock(&canonical).unwrap();
        let error = match try_acquire_private_directory_namespace_lock(&variant) {
            Ok(_) => panic!("a differently-cased spelling acquired a second APFS lock"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        drop(owner);
        try_acquire_private_directory_namespace_lock(&variant)
            .expect("the alias lock must become acquirable after the owner exits");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_case_insensitive_lock_rejects_unmodeled_unicode_leaf() {
        let root = TestDir::new("directory-namespace-macos-unicode");
        secure_private_directory(&root.0).unwrap();
        if macos_namespace_parent_is_case_sensitive(&root.0).unwrap() {
            return;
        }
        let error = namespace_path_digest(&root.0.join("dátá-v0.8"))
            .expect_err("Unicode APFS case equivalence must not be guessed");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("non-ASCII"));
    }

    #[test]
    fn desktop_lifecycle_namespace_proof_is_path_bound_and_v1_is_inert() {
        let root = TestDir::new("desktop-proof-path-binding");
        secure_private_directory(&root.0).unwrap();
        let first_parent = root.0.join("first");
        let second_parent = root.0.join("second");
        create_private_directory_tree(&first_parent).unwrap();
        create_private_directory_tree(&second_parent).unwrap();
        let first_data = first_parent.join("data-v3");
        let control = first_data.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        create_private_directory_tree(&control).unwrap();

        durably_publish_new_private(
            &control.join("lifecycle.namespace-proof"),
            b"arc.desktop.lifecycle-namespace.v1\n",
        )
        .unwrap();
        assert!(!has_exact_desktop_lifecycle_namespace_proof(&first_data, &[0u8; 32]).unwrap());

        let session_nonce = [0x11u8; 32];
        let proof = desktop_lifecycle_namespace_proof(&first_data, &session_nonce).unwrap();
        let proof_path = desktop_lifecycle_namespace_proof_path(&first_data).unwrap();
        durably_publish_new_private(&proof_path, &proof).unwrap();
        assert!(has_exact_desktop_lifecycle_namespace_proof(&first_data, &session_nonce).unwrap());

        let moved_data = second_parent.join("data-v3");
        std::fs::rename(&first_data, &moved_data).unwrap();
        assert!(
            !has_exact_desktop_lifecycle_namespace_proof(&moved_data, &session_nonce).unwrap(),
            "a carried proof filename must be inert at a different path"
        );

        let moved_control = moved_data.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        let moved_proof_path = desktop_lifecycle_namespace_proof_path(&moved_data).unwrap();
        let moved_proof = desktop_lifecycle_namespace_proof(&moved_data, &session_nonce).unwrap();
        durably_replace_private(&moved_proof_path, &moved_proof).unwrap();
        assert!(has_exact_desktop_lifecycle_namespace_proof(&moved_data, &session_nonce).unwrap());

        let archived_data = second_parent.join("archived-data-v3");
        std::fs::rename(&moved_data, &archived_data).unwrap();
        create_private_directory_tree(&moved_control).unwrap();
        let restored_proof_path = desktop_lifecycle_namespace_proof_path(&moved_data).unwrap();
        durably_replace_private(&restored_proof_path, &moved_proof).unwrap();
        assert!(
            !has_exact_desktop_lifecycle_namespace_proof(&moved_data, &session_nonce).unwrap(),
            "same-path restore must not inherit the old data-directory identity"
        );

        let refreshed_proof =
            desktop_lifecycle_namespace_proof(&moved_data, &session_nonce).unwrap();
        durably_replace_private(&restored_proof_path, &refreshed_proof).unwrap();
        let archived_control = moved_data.join("archived-control");
        std::fs::rename(&moved_control, &archived_control).unwrap();
        create_private_directory_tree(&moved_control).unwrap();
        let replacement_control_proof_path =
            desktop_lifecycle_namespace_proof_path(&moved_data).unwrap();
        durably_replace_private(&replacement_control_proof_path, &refreshed_proof).unwrap();
        assert!(
            !has_exact_desktop_lifecycle_namespace_proof(&moved_data, &session_nonce).unwrap(),
            "control-subtree replacement must invalidate the old proof"
        );
    }

    #[test]
    fn desktop_lifecycle_handoff_requires_active_matching_session() {
        let root = TestDir::new("desktop-proof-live-session");
        secure_private_directory(&root.0).unwrap();
        let data_dir = root.0.join("data-v3");
        let control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        create_private_directory_tree(&control_dir).unwrap();
        let session_nonce = [0x22u8; 32];
        let proof_path = desktop_lifecycle_namespace_proof_path(&data_dir).unwrap();
        durably_replace_private(
            &proof_path,
            &desktop_lifecycle_namespace_proof(&data_dir, &session_nonce).unwrap(),
        )
        .unwrap();
        let lifecycle_path = control_dir.join(DESKTOP_LIFECYCLE_LOCK_FILE_NAME);
        durably_replace_private(
            &lifecycle_path,
            &desktop_lifecycle_lock_payload(&session_nonce),
        )
        .unwrap();
        let owner_path = control_dir.join(DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME);
        durably_replace_private(&owner_path, desktop_lifecycle_owner_lock_payload()).unwrap();
        let lifecycle = open_private_read_write(&owner_path).unwrap();
        lifecycle.try_lock().unwrap();

        assert!(
            has_active_exact_desktop_lifecycle_namespace_proof(&data_dir, &session_nonce).unwrap()
        );
        let wrong_nonce = [0x33u8; 32];
        let error = has_active_exact_desktop_lifecycle_namespace_proof(&data_dir, &wrong_nonce)
            .expect_err("a delayed child from another desktop session must fail closed");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            error
                .to_string()
                .contains("does not match this node handoff")
        );

        lifecycle.unlock().unwrap();
        drop(lifecycle);
        assert!(
            !has_active_exact_desktop_lifecycle_namespace_proof(&data_dir, &session_nonce).unwrap(),
            "exact static bytes without a live desktop owner are not a handoff"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_directory_rebarrier_requires_closed_descendant_handles() {
        let root = TestDir::new("directory-rebarrier-open-child");
        let requested = root.0.join("semantic-child");
        let guard = acquire_private_directory_namespace_lock(&requested).unwrap();
        guard.restore_interrupted().unwrap();
        create_private_directory_tree(guard.target()).unwrap();
        let payload = guard.target().join("history");
        let mut created = create_new_private(&payload).unwrap();
        created.write_all(b"canonical history").unwrap();
        created.sync_all().unwrap();
        drop(created);

        let opened = open_private_read_write(&payload).unwrap();
        opened.try_lock().unwrap();
        let error = guard
            .rebarrier_existing()
            .expect_err("an open descendant must pin the Windows directory name");
        assert_eq!(error.raw_os_error(), Some(5));
        assert!(guard.target().is_dir());
        assert!(
            !private_directory_namespace_rebarrier_path(guard.target())
                .unwrap()
                .exists()
        );

        opened.unlock().unwrap();
        drop(opened);
        guard.rebarrier_existing().unwrap();
        assert_eq!(std::fs::read(payload).unwrap(), b"canonical history");
    }

    #[cfg(windows)]
    #[test]
    fn windows_existing_8dot3_alias_is_rejected_before_namespace_derivation() {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt as _;
        use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, OPEN_EXISTING, SetFileShortNameW,
        };

        let root = TestDir::new("directory-namespace-8dot3-alias");
        secure_private_directory(&root.0).unwrap();
        let long_path = root.0.join("CanonicalNamespaceHistoryDirectory");
        create_private_directory_tree(&long_path).unwrap();
        let wide = windows_extended_path(&long_path).unwrap();
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                DELETE | FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        assert_ne!(handle, INVALID_HANDLE_VALUE, "cannot open alias fixture");
        let directory = unsafe { File::from_raw_handle(handle.cast::<c_void>()) };
        let mut alias_wide = std::ffi::OsStr::new("ARCALT01")
            .encode_wide()
            .collect::<Vec<_>>();
        alias_wide.push(0);
        assert_ne!(
            unsafe { SetFileShortNameW(directory.as_raw_handle().cast(), alias_wide.as_ptr()) },
            0,
            "cannot assign deterministic 8.3 alias: {}",
            io::Error::last_os_error()
        );
        drop(directory);
        let alias = long_path.parent().unwrap().join("ARCALT01");
        assert!(alias.exists(), "the reported short path must resolve");
        let error = namespace_path_digest(&alias)
            .expect_err("an existing 8.3 alias must not derive a second namespace");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("aliases are not accepted"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_existing_case_variants_share_one_namespace_and_sidecar() {
        let root = TestDir::new("directory-namespace-case-variant");
        secure_private_directory(&root.0).unwrap();
        let canonical = root.0.join("CanonicalHistoryDirectory");
        create_private_directory_tree(&canonical).unwrap();
        let variant = root.0.join("cANONICALhISTORYdIRECTORY");

        assert_eq!(
            namespace_path_digest(&canonical).unwrap(),
            namespace_path_digest(&variant).unwrap()
        );
        assert!(same_private_directory_namespace(&canonical, &variant).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn windows_simultaneous_first_namespace_lock_waits_out_exclusive_create_handle() {
        use std::sync::{Arc, Barrier};

        let root = TestDir::new("directory-namespace-first-create-race");
        secure_private_directory(&root.0).unwrap();
        let target = root.0.join("semantic-child");
        let digest = namespace_path_digest(&target).unwrap();
        let lock_path = root
            .0
            .join(format!(".arc-private-directory-namespace-{digest}.lock"));
        let mut exclusive_creator = create_new_private(&lock_path).unwrap();
        exclusive_creator
            .write_all(b"arc.private-directory.namespace-lock.v1\n")
            .unwrap();
        exclusive_creator.sync_all().unwrap();

        let start = Arc::new(Barrier::new(2));
        let contender_start = Arc::clone(&start);
        let contender_target = target.clone();
        let contender = std::thread::spawn(move || {
            contender_start.wait();
            try_acquire_private_directory_namespace_lock(&contender_target)
        });
        start.wait();
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(exclusive_creator);

        let guard = contender
            .join()
            .unwrap()
            .expect("a first-create sharing window must converge on the advisory lock");
        assert_eq!(guard.target(), target);
    }

    #[cfg(windows)]
    #[test]
    fn windows_directory_namespace_guard_restores_staged_only_directory() {
        let root = TestDir::new("directory-namespace-staged-only");
        let requested = root.0.join("semantic-child");
        let guard = acquire_private_directory_namespace_lock(&requested).unwrap();
        create_private_directory_tree(guard.target()).unwrap();
        let staging = private_directory_namespace_rebarrier_path(guard.target()).unwrap();
        windows_move_path_write_through(guard.target(), &staging, false).unwrap();
        assert!(!guard.target().exists());
        guard.restore_interrupted().unwrap();
        assert!(guard.target().is_dir());
        assert!(!staging.exists());
    }

    #[test]
    fn operator_private_directory_tree_rejects_parent_traversal_before_mutation() {
        let root = TestDir::new("operator-private-tree-parent");
        let mut requested = root.0.as_os_str().to_os_string();
        requested.push(std::path::MAIN_SEPARATOR_STR);
        requested.push("missing");
        requested.push(std::path::MAIN_SEPARATOR_STR);
        requested.push("..");
        requested.push(std::path::MAIN_SEPARATOR_STR);
        requested.push("target");
        let requested = std::path::PathBuf::from(requested);
        assert!(
            requested
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir)),
            "fixture must retain a lexical '..' component before the security boundary"
        );
        #[cfg(unix)]
        let before = std::fs::metadata(&root.0).unwrap().permissions();
        let error = create_private_directory_tree(&requested)
            .expect_err("parent traversal must fail before filesystem mutation");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!root.0.join("missing").exists());
        assert!(!root.0.join("target").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&root.0).unwrap().permissions().mode() & 0o777,
                before.mode() & 0o777
            );
        }
    }

    #[test]
    fn shutdown_marker_ack_lifecycle_is_exact_and_fail_closed() {
        let (dir, token, executable, genesis) = shutdown_fixture("receipt-lifecycle");
        let first = arm_desktop_shutdown_receipt(&dir.0, &token, &executable, &genesis).unwrap();
        assert!(first.created_this_attempt);
        assert_eq!(
            desktop_shutdown_lifecycle_state(&dir.0).unwrap(),
            DesktopShutdownLifecycleState::Armed
        );
        let inherited =
            arm_desktop_shutdown_receipt(&dir.0, &token, &executable, &genesis).unwrap();
        assert!(!inherited.created_this_attempt);
        assert_eq!(inherited.nonce, first.nonce);

        acknowledge_desktop_shutdown_receipt(&dir.0, &token, &first.nonce, &executable, &genesis)
            .unwrap();
        assert_eq!(
            desktop_shutdown_lifecycle_state(&dir.0).unwrap(),
            DesktopShutdownLifecycleState::ArmedAndAcked
        );
        assert!(
            validate_desktop_shutdown_ack(&dir.0, &token, &first.nonce, &executable, &genesis)
                .unwrap()
        );
        consume_desktop_shutdown_ack(&dir.0, &token, &first.nonce, &executable, &genesis).unwrap();
        assert!(desktop_shutdown_lifecycle_state(&dir.0).unwrap().is_clear());
    }

    #[cfg(unix)]
    #[test]
    fn existing_visible_shutdown_receipt_is_rebarriered_before_retry_success() {
        use std::os::unix::fs::MetadataExt as _;

        let (dir, token, executable, genesis) = shutdown_fixture("receipt-visible-retry");
        let first = arm_desktop_shutdown_receipt(&dir.0, &token, &executable, &genesis).unwrap();
        let receipt = dir
            .0
            .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
            .join(DESKTOP_SHUTDOWN_RECEIPT_FILE_NAME);
        let original_inode = std::fs::metadata(&receipt).unwrap().ino();

        let retried = arm_desktop_shutdown_receipt(&dir.0, &token, &executable, &genesis).unwrap();
        assert!(!retried.created_this_attempt);
        assert_eq!(retried.nonce, first.nonce);
        assert_ne!(
            std::fs::metadata(&receipt).unwrap().ino(),
            original_inode,
            "an existing visible receipt must cross a fresh replacement barrier"
        );
        assert!(
            validate_desktop_shutdown_receipt(&dir.0, &token, &first.nonce, &executable, &genesis)
                .unwrap()
        );
    }

    #[test]
    fn shutdown_ack_ignores_orphan_staging_from_reused_pid_and_nonce() {
        let (dir, token, executable, genesis) = shutdown_fixture("receipt-orphan-staging");
        let arm = arm_desktop_shutdown_receipt(&dir.0, &token, &executable, &genesis).unwrap();
        let old_staging = dir.0.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME).join(format!(
            ".{DESKTOP_SHUTDOWN_ACK_FILE_NAME}.{}.{}.tmp",
            std::process::id(),
            hex::encode(arm.nonce)
        ));
        durably_publish_new_private(&old_staging, b"torn-old-publication").unwrap();
        acknowledge_desktop_shutdown_receipt(&dir.0, &token, &arm.nonce, &executable, &genesis)
            .unwrap();
        assert!(
            validate_desktop_shutdown_ack(&dir.0, &token, &arm.nonce, &executable, &genesis)
                .unwrap()
        );
    }

    #[test]
    fn concurrent_receipt_arms_converge_without_overwrite() {
        let (dir, token, executable, genesis) = shutdown_fixture("receipt-concurrent");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let mut workers = Vec::new();
        for _ in 0..2 {
            let data = dir.0.clone();
            let executable = executable.clone();
            let genesis = genesis.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                arm_desktop_shutdown_receipt(&data, &token, &executable, &genesis).unwrap()
            }));
        }
        barrier.wait();
        let left = workers.remove(0).join().unwrap();
        let right = workers.remove(0).join().unwrap();
        assert_eq!(left.nonce, right.nonce);
        assert_ne!(left.created_this_attempt, right.created_this_attempt);
    }

    #[test]
    fn malformed_final_receipt_is_never_overwritten() {
        let (dir, token, executable, genesis) = shutdown_fixture("receipt-torn-final");
        let receipt = dir
            .0
            .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
            .join(DESKTOP_SHUTDOWN_RECEIPT_FILE_NAME);
        durably_publish_new_private(&receipt, b"torn").unwrap();
        assert!(arm_desktop_shutdown_receipt(&dir.0, &token, &executable, &genesis).is_err());
        assert_eq!(std::fs::read(receipt).unwrap(), b"torn");
    }

    #[cfg(unix)]
    #[test]
    fn linked_shutdown_receipt_is_rejected_without_mutating_its_target() {
        use std::os::unix::fs::symlink;

        let (dir, token, executable, genesis) = shutdown_fixture("receipt-linked-final");
        let outside = dir.0.join("operator-owned-target");
        std::fs::write(&outside, b"must remain untouched").unwrap();
        let receipt = dir
            .0
            .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
            .join(DESKTOP_SHUTDOWN_RECEIPT_FILE_NAME);
        symlink(&outside, &receipt).unwrap();

        assert!(arm_desktop_shutdown_receipt(&dir.0, &token, &executable, &genesis).is_err());
        assert!(
            std::fs::symlink_metadata(&receipt)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(outside).unwrap(), b"must remain untouched");
    }

    #[test]
    fn owned_private_read_write_repairing_tightens_a_plainly_created_node_lock() {
        let dir = TestDir::new("repair-plain-node-lock");
        let data_dir = dir.0.join("data");
        secure_private_directory_tree(&data_dir).unwrap();
        let path = data_dir.join(".arc-node.lock");
        let contents = b"schema=arc.node.data-lock.v1\npid=1\n";
        std::fs::write(&path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }

        let error = open_private_read_write(&path)
            .expect_err("the strict opener refuses the inherited boundary");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        #[cfg(windows)]
        assert!(
            error.to_string().contains("DACL inherits from its parent"),
            "{error}"
        );

        let repaired = open_owned_private_read_write_repairing(&path).unwrap();
        validate_private(&repaired, &path).unwrap();
        drop(repaired);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(open_private_read_write(&path).unwrap());
        drop(open_owned_private_read_write_repairing(&path).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), contents);
    }

    #[test]
    fn owned_private_read_write_repairing_reports_a_missing_file_as_not_found() {
        let dir = TestDir::new("repair-missing");
        let error = open_owned_private_read_write_repairing(&dir.0.join(".arc-node.lock"))
            .expect_err("a missing file is not created");
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        assert!(!dir.0.join(".arc-node.lock").exists());
    }

    #[cfg(unix)]
    #[test]
    fn owned_private_read_write_repairing_refuses_a_symlink_without_touching_its_target() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let dir = TestDir::new("repair-symlink");
        let target = dir.0.join("operator-owned-target");
        std::fs::write(&target, b"must remain untouched").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        let link = dir.0.join(".arc-node.lock");
        symlink(&target, &link).unwrap();

        assert!(open_owned_private_read_write_repairing(&link).is_err());
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"must remain untouched");
    }

    #[cfg(unix)]
    #[test]
    fn unix_private_file_rejects_permissive_mode_and_symlink() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let dir = TestDir::new("unix-policy");
        let path = dir.0.join("secret.json");
        let file = create_new_private(&path).unwrap();
        drop(file);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(open_private(&path).is_err());

        let victim = dir.0.join("victim");
        let victim_file = create_new_private(&victim).unwrap();
        drop(victim_file);
        let link = dir.0.join("link");
        symlink(&victim, &link).unwrap();
        assert!(open_private(&link).is_err());
        assert!(create_new_private(&link).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_private_file_requires_the_effective_uid_owner() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = TestDir::new("unix-owner");
        let path = dir.0.join("secret.json");
        drop(create_new_private(&path).unwrap());
        let actual_uid = std::fs::metadata(&path).unwrap().uid();
        let foreign_uid = if actual_uid == libc::uid_t::MAX {
            actual_uid - 1
        } else {
            actual_uid + 1
        };
        let error = platform::validate_owner_for_test(&path, foreign_uid).unwrap_err();
        assert!(error.to_string().contains("must be owned by effective uid"));

        if unsafe { libc::geteuid() } == 0 {
            use std::os::unix::ffi::OsStrExt as _;
            let encoded = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::chown(encoded.as_ptr(), 1, !0) }, 0);
            assert!(open_private(&path).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_private_directory_is_owned_mode_0700_and_no_follow() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let dir = TestDir::new("unix-directory");
        let identity = dir.0.join("identity");
        create_new_private_directory(&identity).unwrap();
        validate_private_directory(&identity).unwrap();
        assert_eq!(
            std::fs::metadata(&identity).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(create_new_private_directory(&identity).is_err());

        std::fs::set_permissions(&identity, std::fs::Permissions::from_mode(0o750)).unwrap();
        assert!(validate_private_directory(&identity).is_err());
        std::fs::set_permissions(&identity, std::fs::Permissions::from_mode(0o700)).unwrap();

        let link = dir.0.join("identity-link");
        symlink(&identity, &link).unwrap();
        assert!(validate_private_directory(&link).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_v07_store_modes_migrate_through_verified_handles() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let root = TestDir::new("unix-v07-store-migration");
        let legacy_dir = root.0.join("legacy-app-data");
        std::fs::create_dir(&legacy_dir).unwrap();
        std::fs::set_permissions(&legacy_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let store = legacy_dir.join("store.json");
        std::fs::write(&store, b"legacy identity store").unwrap();
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o644)).unwrap();

        secure_private_directory(&legacy_dir).unwrap();
        assert_eq!(
            std::fs::metadata(&legacy_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        drop(open_private_owned_migration(&store).unwrap());
        assert_eq!(
            std::fs::metadata(&store).unwrap().permissions().mode() & 0o777,
            0o600
        );
        open_private(&store).unwrap();

        let link = legacy_dir.join("store-link.json");
        symlink(&store, &link).unwrap();
        assert!(open_private_owned_migration(&link).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_extended_acl_is_rejected_and_secure_migration_strips_it() {
        use std::process::Command;

        let root = TestDir::new("macos-acl");
        secure_private_directory(&root.0).unwrap();
        let file = root.0.join("secret");
        drop(create_new_private(&file).unwrap());
        assert!(
            Command::new("chmod")
                .args(["+a", "everyone allow read"])
                .arg(&file)
                .status()
                .unwrap()
                .success()
        );
        assert!(open_private(&file).is_err());
        drop(open_private_owned_migration(&file).unwrap());
        open_private(&file).unwrap();

        let directory = root.0.join("private-child");
        create_new_private_directory(&directory).unwrap();
        assert!(
            Command::new("chmod")
                .args(["+a", "everyone allow list,search"])
                .arg(&directory)
                .status()
                .unwrap()
                .success()
        );
        assert!(validate_private_directory(&directory).is_err());
        secure_private_directory(&directory).unwrap();
        validate_private_directory(&directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn private_directory_tree_rejects_existing_symlink_component() {
        use std::os::unix::fs::symlink;

        let root = TestDir::new("private-tree-symlink");
        let outside = root.0.join("outside");
        std::fs::create_dir(&outside).unwrap();
        let linked = root.0.join("linked");
        symlink(&outside, &linked).unwrap();
        assert!(secure_private_directory_tree(&linked.join("control")).is_err());
        assert!(!outside.join("control").exists());
    }

    #[cfg(unix)]
    #[test]
    fn private_directory_tree_rejects_fully_existing_tree_beneath_intermediate_symlink() {
        use std::os::unix::fs::symlink;

        let root = TestDir::new("private-tree-existing-intermediate-symlink");
        let outside = root.0.join("outside");
        let child = outside.join("already-exists");
        std::fs::create_dir_all(&child).unwrap();
        let linked = root.0.join("linked");
        symlink(&outside, &linked).unwrap();
        assert!(secure_private_directory_tree(&linked.join("already-exists")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn private_directory_tree_rejects_fully_existing_tree_beneath_junction() {
        let root = TestDir::new("private-tree-existing-intermediate-junction");
        let outside = root.0.join("outside");
        let child = outside.join("already-exists");
        std::fs::create_dir_all(&child).unwrap();
        let linked = root.0.join("linked");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&linked)
            .arg(&outside)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "failed to create Windows junction fixture"
        );
        assert!(secure_private_directory_tree(&linked.join("already-exists")).is_err());
        std::fs::remove_dir(&linked).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_nofollow_directory_opener_accepts_directory_and_rejects_junction() {
        let root = TestDir::new("nofollow-directory-open");
        let directory = root.0.join("directory");
        std::fs::create_dir(&directory).unwrap();
        let handle = open_owned_nofollow_directory(&directory).unwrap();
        assert!(handle.metadata().unwrap().is_dir());
        drop(handle);

        let linked = root.0.join("linked");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&linked)
            .arg(&directory)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "failed to create Windows junction fixture"
        );
        assert!(open_owned_nofollow_directory(&linked).is_err());
        std::fs::remove_dir(&linked).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_owned_inherited_directory_migrates_to_private_dacl() {
        let root = TestDir::new("windows-directory-migration");
        let inherited = root.0.join("legacy-app-data");
        std::fs::create_dir(&inherited).unwrap();
        assert!(
            validate_private_directory(&inherited).is_err(),
            "std-created fixture unexpectedly began with a protected private DACL"
        );
        secure_private_directory(&inherited).unwrap();
        validate_private_directory(&inherited).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_owned_inherited_file_migrates_to_private_dacl() {
        let root = TestDir::new("windows-file-migration");
        let inherited = root.0.join("legacy-store.json");
        std::fs::write(&inherited, b"legacy identity store").unwrap();
        assert!(
            open_private(&inherited).is_err(),
            "std-created fixture unexpectedly began with a protected private DACL"
        );
        drop(open_private_owned_migration(&inherited).unwrap());
        open_private(&inherited).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_append_only_private_handle_can_cross_a_flush_barrier() {
        let root = TestDir::new("windows-append-flush");
        let directory = root.0.join("private");
        create_private_directory_tree(&directory).unwrap();
        let path = directory.join("state.wal");
        assert!(durably_publish_new_private(&path, b"first").unwrap());

        let mut file = open_private_append_owned_migration(&path).unwrap();
        file.write_all(b"-second").unwrap();
        file.sync_all().unwrap();
        drop(file);

        let mut contents = Vec::new();
        open_private(&path)
            .unwrap()
            .read_to_end(&mut contents)
            .unwrap();
        assert_eq!(contents, b"first-second");
    }

    #[cfg(windows)]
    #[test]
    fn windows_extended_path_is_lexical_and_rejects_partial_or_device_paths() {
        let decoded = |path: &str| {
            let mut wide = super::windows_extended_path(Path::new(path)).unwrap();
            assert_eq!(wide.pop(), Some(0));
            String::from_utf16(&wide).unwrap()
        };

        assert_eq!(decoded(r"C:\arc\.\state\..\wal"), r"\\?\C:\arc\wal");
        assert_eq!(
            decoded(r"\\server\share\arc\..\state"),
            r"\\?\UNC\server\share\state"
        );
        assert!(super::windows_extended_path(Path::new(r"C:relative")).is_err());
        assert!(super::windows_extended_path(Path::new(r"\root-relative")).is_err());
        assert!(super::windows_extended_path(Path::new(r"\\.\PhysicalDrive0")).is_err());
        assert_eq!(decoded(r"\\?\C:\arc"), r"\\?\C:\arc");
        assert!(
            super::windows_extended_path(Path::new(r"\\?\GLOBALROOT\Device\Harddisk0")).is_err()
        );

        let relative = decoded(r"arc-relative\state.wal");
        assert!(relative.starts_with(r"\\?\"));
        assert!(relative.ends_with(r"\arc-relative\state.wal"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_private_replacement_keeps_old_readers_and_publishes_complete_new_bytes() {
        let root = TestDir::new("windows-open-private-replacement");
        let path = root.0.join("response");
        let mut readers = Vec::new();
        for generation in 0..24u8 {
            let payload = vec![generation; 8192];
            durably_replace_private(&path, &payload).unwrap();
            let current = open_private(&path).unwrap();
            readers.push((generation, current));
        }
        for (generation, mut reader) in readers {
            validate_private(&reader, &path).unwrap();
            let mut payload = Vec::new();
            reader.read_to_end(&mut payload).unwrap();
            assert_eq!(payload, vec![generation; 8192]);
        }
        assert_eq!(std::fs::read(&path).unwrap(), vec![23; 8192]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_rename_info_buffer_enforces_abi_alignment_bounds_and_tiny_paths() {
        use std::mem::{offset_of, size_of};
        use windows_sys::Win32::Storage::FileSystem::FILE_RENAME_INFO;

        let tiny = [b'a' as u16, 0];
        let tiny_info = platform::inspect_rename_info_buffer_for_test(&tiny).unwrap();
        assert!(tiny_info.aligned);
        assert!(tiny_info.byte_len as usize >= size_of::<FILE_RENAME_INFO>());
        assert!(tiny_info.allocated_bytes >= tiny_info.byte_len as usize);
        assert!(tiny_info.root_directory_is_null);
        assert_eq!(tiny_info.flags, 0x0000_0003);
        assert_eq!(tiny_info.file_name_length, 2);
        assert_eq!(tiny_info.copied_wide, tiny);

        let extended = super::windows_extended_path(Path::new(r"C:\arc\response")).unwrap();
        let normal_info = platform::inspect_rename_info_buffer_for_test(&extended).unwrap();
        let expected_bytes = (offset_of!(FILE_RENAME_INFO, FileName)
            + extended.len() * size_of::<u16>())
        .max(size_of::<FILE_RENAME_INFO>());
        assert!(normal_info.aligned);
        assert_eq!(normal_info.byte_len as usize, expected_bytes);
        assert!(normal_info.allocated_bytes >= normal_info.byte_len as usize);
        assert!(normal_info.root_directory_is_null);
        assert_eq!(normal_info.flags, 0x0000_0003);
        assert_eq!(
            normal_info.file_name_length as usize,
            (extended.len() - 1) * size_of::<u16>()
        );
        assert_eq!(normal_info.copied_wide, extended);

        let mut max_valid = vec![b'a' as u16; 32_766];
        max_valid.push(0);
        let max_info = platform::inspect_rename_info_buffer_for_test(&max_valid).unwrap();
        assert_eq!(max_info.file_name_length, 32_766 * 2);
        assert_eq!(max_info.copied_wide.len(), 32_767);

        let mut oversized = vec![b'a' as u16; 32_767];
        oversized.push(0);
        for invalid in [
            &[][..],
            &[0u16][..],
            &[b'a' as u16][..],
            &[b'a' as u16, 0, b'b' as u16, 0][..],
            &oversized[..],
        ] {
            let error = platform::inspect_rename_info_buffer_for_test(invalid)
                .expect_err("invalid rename destination buffer must fail closed");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_private_replacement_enforces_staging_and_destination_path_and_dacl_policies() {
        let root = TestDir::new("windows-replace-policy");
        let private_dir = root.0.join("private");
        create_private_directory_tree(&private_dir).unwrap();
        let target = private_dir.join("response");
        durably_replace_private(&target, b"original-target").unwrap();
        let staging = private_dir.join("valid.staging");
        {
            let mut file = create_new_private(&staging).unwrap();
            file.write_all(b"staged-replacement").unwrap();
            file.sync_all().unwrap();
        }

        for rejected in [
            Path::new(r"C:relative"),
            Path::new(r"\root-relative"),
            Path::new(r"\\.\PhysicalDrive0"),
            Path::new(r"\\?\GLOBALROOT\Device\Harddisk0"),
        ] {
            let staging_err = platform::replace_private_with_open_readers(rejected, &target)
                .expect_err("non-policy staging path must be rejected before rename");
            assert_eq!(staging_err.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(std::fs::read(&target).unwrap(), b"original-target");

            let final_err = platform::replace_private_with_open_readers(&staging, rejected)
                .expect_err("non-policy destination path must be rejected before rename");
            assert_eq!(final_err.kind(), io::ErrorKind::InvalidInput);
            assert!(staging.exists());
        }

        let inherited_staging = root.0.join("inherited.staging");
        std::fs::write(&inherited_staging, b"inherited-dacl-payload").unwrap();
        let dacl_err = platform::replace_private_with_open_readers(&inherited_staging, &target)
            .expect_err("staging file with inherited DACL must be rejected before rename");
        assert_eq!(dacl_err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read(&target).unwrap(), b"original-target");
        assert!(inherited_staging.exists());

        let junction_target = root.0.join("junction-target");
        std::fs::create_dir(&junction_target).unwrap();
        let junction_staging = root.0.join("junction-staging");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction_staging)
            .arg(&junction_target)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "failed to create Windows junction fixture"
        );
        assert!(
            platform::replace_private_with_open_readers(&junction_staging, &target).is_err(),
            "reparse staging path must be rejected before rename"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"original-target");
        std::fs::remove_dir(&junction_staging).unwrap();

        let target_dir = private_dir.join("target-directory");
        create_new_private_directory(&target_dir).unwrap();
        assert!(
            platform::replace_private_with_open_readers(&staging, &target_dir).is_err(),
            "private file replacement must not overwrite a directory"
        );
        assert!(target_dir.is_dir());
        assert!(staging.exists());
        assert_eq!(std::fs::read(&target).unwrap(), b"original-target");
    }

    #[cfg(windows)]
    #[test]
    fn windows_private_replacement_keeps_reader_snapshots_and_writer_exclusion() {
        use std::sync::Barrier;
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

        let root = TestDir::new("windows-replace-sharing-contract");
        let private_dir = root.0.join("private");
        create_private_directory_tree(&private_dir).unwrap();
        let path = private_dir.join("response");
        let gen0 = [0u8; 4096];
        let gen1 = [1u8; 4096];
        durably_replace_private(&path, &gen0).unwrap();

        let mut reader0 = open_private(&path).unwrap();
        let writer_err = open_private_read_write(&path)
            .expect_err("open_private must continue excluding concurrent read-write openers");
        assert_eq!(
            writer_err.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION as i32),
            "{writer_err}"
        );

        durably_replace_private(&path, &gen1).unwrap();

        let mut reader1 = open_private(&path).unwrap();
        let writer_err_after = open_private_read_write(&path)
            .expect_err("new generation reader must still exclude concurrent read-write openers");
        assert_eq!(
            writer_err_after.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION as i32),
            "{writer_err_after}"
        );

        let mut old_bytes = Vec::new();
        reader0.read_to_end(&mut old_bytes).unwrap();
        assert_eq!(old_bytes.as_slice(), &gen0);
        validate_private(&reader0, &path).unwrap();
        drop(reader0);

        let mut new_bytes = Vec::new();
        reader1.read_to_end(&mut new_bytes).unwrap();
        assert_eq!(new_bytes.as_slice(), &gen1);
        validate_private(&reader1, &path).unwrap();
        drop(reader1);

        drop(open_private_read_write(&path).unwrap());

        let start = Barrier::new(3);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                let start = &start;
                let path = &path;
                scope.spawn(move || {
                    start.wait();
                    for _ in 0..128 {
                        let mut handle = open_private(path).unwrap_or_else(|error| {
                            panic!(
                                "concurrent open_private failed during atomic replacement: {error}"
                            )
                        });
                        let mut bytes = Vec::new();
                        handle.read_to_end(&mut bytes).unwrap();
                        assert_eq!(bytes.len(), 4096);
                        let marker = bytes[0];
                        assert!(
                            bytes.iter().all(|&byte| byte == marker),
                            "reader observed torn bytes across replacement"
                        );
                    }
                });
            }
            start.wait();
            for generation in 2..=40u8 {
                let payload = [generation; 4096];
                durably_replace_private(&path, &payload).unwrap();
            }
        });
        assert_eq!(std::fs::read(&path).unwrap().as_slice(), &[40u8; 4096]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_private_replacement_changes_file_identity_and_rejects_exclusive_target() {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};

        let root = TestDir::new("windows-replace-identity-and-exclusive");
        let private_dir = root.0.join("private");
        create_private_directory_tree(&private_dir).unwrap();
        let path = private_dir.join("receipt");
        durably_replace_private(&path, b"generation-one").unwrap();

        let mut first = open_private(&path).unwrap();
        let first_id = platform::file_identity_for_test(&first).unwrap();

        durably_replace_private(&path, b"generation-two").unwrap();
        let mut second = open_private(&path).unwrap();
        let second_id = platform::file_identity_for_test(&second).unwrap();
        assert_ne!(
            first_id, second_id,
            "atomic replacement must publish a distinct file object rather than mutating in place"
        );

        let mut first_bytes = Vec::new();
        first.read_to_end(&mut first_bytes).unwrap();
        assert_eq!(first_bytes, b"generation-one");
        drop(first);

        let mut second_bytes = Vec::new();
        second.read_to_end(&mut second_bytes).unwrap();
        assert_eq!(second_bytes, b"generation-two");
        drop(second);

        let exclusive_target = private_dir.join("exclusive-target");
        let mut exclusive = create_new_private(&exclusive_target).unwrap();
        exclusive.write_all(b"exclusive-creator").unwrap();
        exclusive.sync_all().unwrap();

        let error = durably_replace_private(&exclusive_target, b"must-not-replace")
            .expect_err("exclusive creator without FILE_SHARE_DELETE must block replacement");
        let raw_error = error.raw_os_error();
        assert!(
            raw_error == Some(ERROR_SHARING_VIOLATION as i32)
                || raw_error == Some(ERROR_ACCESS_DENIED as i32),
            "unexpected error replacing exclusive target: {error}"
        );
        drop(exclusive);
        assert_eq!(
            std::fs::read(&exclusive_target).unwrap(),
            b"exclusive-creator"
        );
        let leftover_staging = std::fs::read_dir(&private_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".replace"))
            .count();
        assert_eq!(
            leftover_staging, 0,
            "failed replacement must remove its staging file"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_private_publication_supports_extended_length_paths() {
        use std::os::windows::ffi::OsStrExt as _;

        let root = TestDir::new("windows-extended-private-path");
        let component = |tag: char| std::iter::repeat_n(tag, 90).collect::<String>();
        let deep = root
            .0
            .join(component('a'))
            .join(component('b'))
            .join(component('c'));
        assert!(
            deep.as_os_str().encode_wide().count() > 260,
            "fixture must exceed legacy MAX_PATH"
        );

        create_private_directory_tree(&deep).unwrap();
        validate_private_directory(&deep).unwrap();
        let path = deep.join("state.wal");
        assert!(durably_publish_new_private(&path, b"first").unwrap());
        durably_replace_private(&path, b"second").unwrap();
        let mut file = open_private(&path).unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"second");
    }

    #[cfg(windows)]
    #[test]
    fn windows_new_private_objects_are_owned_by_the_exact_user_sid() {
        let root = TestDir::new("windows-explicit-user-owner");
        let private_directory = root.0.join("private");
        create_new_private_directory(&private_directory).unwrap();
        assert!(
            platform::directory_owner_is_current_user_for_test(&private_directory).unwrap(),
            "private-directory creation must override an administrator token's group default owner"
        );
        validate_private_directory(&private_directory).unwrap();

        let private_file = private_directory.join("secret");
        drop(create_new_private(&private_file).unwrap());
        assert!(
            platform::file_owner_is_current_user_for_test(&private_file).unwrap(),
            "private-file creation must override an administrator token's group default owner"
        );
        open_private(&private_file).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_private_directory_keeps_owned_chain_descendants_accessible() {
        let root = TestDir::new("windows-private-descendant-inheritance");
        let private_directory = root.0.join("private-app-data");
        create_new_private_directory(&private_directory).unwrap();

        let chain_directory = private_directory.join("data-v3");
        std::fs::create_dir(&chain_directory).unwrap();
        let wal = chain_directory.join("state.wal");
        std::fs::write(&wal, b"preserved ARC chain history").unwrap();
        assert_eq!(std::fs::read(&wal).unwrap(), b"preserved ARC chain history");
        assert!(
            std::fs::symlink_metadata(&chain_directory)
                .unwrap()
                .is_dir()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_owner_policy_rejects_every_sid_outside_the_explicit_trust_set() {
        let user = "S-1-5-21-111-222-333-1001";
        assert!(platform::owner_policy_accepts_for_test(user, user).unwrap());
        assert!(
            platform::owner_policy_accepts_for_test("S-1-5-32-544", user).unwrap(),
            "Administrators is already an explicit full-control DACL trustee"
        );
        assert!(!platform::owner_policy_accepts_for_test("S-1-5-32-545", user).unwrap());
        assert!(!platform::owner_policy_accepts_for_test("S-1-5-18", user).unwrap());
        assert!(
            !platform::owner_policy_accepts_for_test("S-1-5-21-111-222-333-1002", user).unwrap()
        );
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
        LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        ConvertStringSidToSidW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SetSecurityInfo,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
        GetLengthSid, GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetTokenInformation,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateDirectoryW, CreateFileW, DELETE, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH, FILE_GENERIC_WRITE,
        FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
        FileCaseSensitiveInfo, FileRenameInfoEx, GetFileInformationByHandleEx, OPEN_EXISTING,
        READ_CONTROL, SetFileInformationByHandle, WRITE_DAC,
    };
    use windows_sys::Win32::System::SystemServices::{
        ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, FILE_CS_FLAG_CASE_SENSITIVE_DIR,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct LocalAllocation(*mut c_void);

    impl Drop for LocalAllocation {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    struct OwnedSid {
        storage: Vec<usize>,
    }

    impl OwnedSid {
        fn copy_from(sid: PSID) -> io::Result<Self> {
            if sid.is_null() {
                return Err(permission_error("Windows account SID is null"));
            }
            let length = unsafe { GetLengthSid(sid) } as usize;
            if length == 0 {
                return Err(io::Error::last_os_error());
            }
            let words = length.div_ceil(size_of::<usize>());
            let mut storage = vec![0usize; words];
            unsafe {
                std::ptr::copy_nonoverlapping(
                    sid.cast::<u8>(),
                    storage.as_mut_ptr().cast::<u8>(),
                    length,
                );
            }
            Ok(Self { storage })
        }

        fn as_ptr(&self) -> PSID {
            self.storage.as_ptr().cast_mut().cast::<c_void>()
        }
    }

    fn wide(value: &std::ffi::OsStr) -> io::Result<Vec<u16>> {
        let mut encoded = value.encode_wide().collect::<Vec<_>>();
        if encoded.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Windows string contains an interior NUL",
            ));
        }
        encoded.push(0);
        Ok(encoded)
    }

    fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
        super::windows_extended_path(path)
    }

    fn current_user_sid() -> io::Result<OwnedSid> {
        let mut token = null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = Handle(token);
        let mut length = 0u32;
        unsafe {
            GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut length);
        }
        if length < size_of::<TOKEN_USER>() as u32 {
            return Err(io::Error::last_os_error());
        }
        let words = (length as usize).div_ceil(size_of::<usize>());
        let mut buffer = vec![0usize; words];
        if unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast::<c_void>(),
                length,
                &mut length,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
        OwnedSid::copy_from(user.User.Sid)
    }

    fn sid_string(sid: PSID) -> io::Result<String> {
        let mut value = null_mut();
        if unsafe { ConvertSidToStringSidW(sid, &mut value) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let allocation = LocalAllocation(value.cast::<c_void>());
        let mut length = 0usize;
        unsafe {
            while *value.add(length) != 0 {
                length += 1;
            }
        }
        let text = String::from_utf16(unsafe { std::slice::from_raw_parts(value, length) })
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Windows SID is not UTF-16"))?;
        drop(allocation);
        Ok(text)
    }

    fn parse_sid(value: &str) -> io::Result<LocalAllocation> {
        let wide = wide(std::ffi::OsStr::new(value))?;
        let mut sid = null_mut();
        if unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut sid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(LocalAllocation(sid))
    }

    fn private_security_attributes() -> io::Result<(LocalAllocation, SECURITY_ATTRIBUTES)> {
        let user = current_user_sid()?;
        let user_text = sid_string(user.as_ptr())?;
        let sddl =
            format!("O:{user_text}D:P(A;OICI;FA;;;{user_text})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
        let sddl = wide(std::ffi::OsStr::new(&sddl))?;
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let descriptor_guard = LocalAllocation(descriptor);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        Ok((descriptor_guard, attributes))
    }

    pub(super) fn create_new_private(path: &Path) -> io::Result<File> {
        let (descriptor_guard, attributes) = private_security_attributes()?;
        let path_wide = wide_path(path)?;
        let handle = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE | READ_CONTROL,
                0,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        drop(descriptor_guard);
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let file = unsafe { File::from_raw_handle(handle.cast::<c_void>()) };
        validate_private(&file, path)?;
        Ok(file)
    }

    pub(super) fn create_new_private_directory(path: &Path) -> io::Result<()> {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let staging = parent.join(format!(
            ".arc-private-directory-create-{}.staging",
            super::namespace_path_digest(path)?
        ));
        let (descriptor_guard, attributes) = private_security_attributes()?;
        let staging_wide = wide_path(&staging)?;
        let created = unsafe { CreateDirectoryW(staging_wide.as_ptr(), &attributes) };
        drop(descriptor_guard);
        if created == 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
        if let Err(error) = validate_private_directory(&staging) {
            if created != 0 {
                let _ = std::fs::remove_dir(&staging);
            }
            return Err(error);
        }
        if std::fs::read_dir(&staging)?.next().transpose()?.is_some() {
            return Err(permission_error(format!(
                "private directory creation staging is not empty: {}",
                staging.display()
            )));
        }
        if let Err(error) = super::windows_move_path_write_through(&staging, path, false) {
            if created != 0 {
                let _ = std::fs::remove_dir(&staging);
            }
            return Err(error);
        }
        validate_private_directory(path)
    }

    pub(super) fn open_private(path: &Path) -> io::Result<File> {
        let file = open_private_raw(path)?;
        validate_private(&file, path)?;
        Ok(file)
    }

    pub(super) fn open_private_read_write(path: &Path) -> io::Result<File> {
        let file = open_private_raw_with_access_and_share(
            path,
            GENERIC_READ | GENERIC_WRITE | READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        )?;
        validate_private(&file, path)?;
        Ok(file)
    }

    pub(super) fn open_owned_private_read_write_repairing(path: &Path) -> io::Result<File> {
        let file = match open_private_raw_with_access_and_share(
            path,
            GENERIC_READ | GENERIC_WRITE | READ_CONTROL | WRITE_DAC,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        ) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                return open_private_read_write(path);
            }
            Err(error) => return Err(error),
        };
        tighten_open_owned_private(&file, path)?;
        Ok(file)
    }

    pub(super) fn open_private_append_owned_migration(path: &Path) -> io::Result<File> {
        let file = open_private_raw_with_access(
            path,
            GENERIC_READ | (FILE_GENERIC_WRITE & !FILE_WRITE_DATA) | READ_CONTROL | WRITE_DAC,
        )?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "private file is not a non-reparse regular file: {}",
                path.display()
            )));
        }
        validate_private_owner(&file, path, "file")?;
        if validate_private_security(&file, path, "file").is_err() {
            apply_private_dacl(&file)?;
        }
        validate_private_security(&file, path, "file")?;
        Ok(file)
    }

    pub(super) fn open_owned_nofollow_read(path: &Path) -> io::Result<File> {
        let file = open_private_raw_with_access(path, GENERIC_READ | READ_CONTROL | WRITE_DAC)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "owner-controlled file is not a non-reparse regular file: {}",
                path.display()
            )));
        }
        validate_private_owner(&file, path, "file")?;
        Ok(file)
    }

    pub(super) fn open_owned_nofollow_directory(path: &Path) -> io::Result<File> {
        let directory = open_private_directory_raw_with_access(path, READ_CONTROL)?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "owner-controlled path is not a non-reparse directory: {}",
                path.display()
            )));
        }
        validate_private_owner(&directory, path, "directory")?;
        Ok(directory)
    }

    pub(super) fn open_owned_nofollow_shared_read(path: &Path) -> io::Result<File> {
        let file = open_private_raw_with_access_and_share(
            path,
            GENERIC_READ | READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        )?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "owner-controlled shared reader is not a non-reparse regular file: {}",
                path.display()
            )));
        }
        validate_private_owner(&file, path, "file")?;
        Ok(file)
    }

    pub(super) fn open_owned_nofollow_identity_probe(path: &Path) -> io::Result<File> {
        open_owned_nofollow_shared_read(path)
    }

    pub(super) fn tighten_open_owned_private(file: &File, path: &Path) -> io::Result<()> {
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "owner-controlled file is not a non-reparse regular file: {}",
                path.display()
            )));
        }
        validate_private_owner(file, path, "file")?;
        if validate_private_security(file, path, "file").is_err() {
            apply_private_dacl(file)?;
        }
        validate_private_security(file, path, "file")
    }

    fn open_private_raw(path: &Path) -> io::Result<File> {
        open_private_raw_with_access(path, GENERIC_READ | READ_CONTROL)
    }

    const WINDOWS_RENAME_REPLACE_IF_EXISTS: u32 = 0x0000_0001;
    const WINDOWS_RENAME_POSIX_SEMANTICS: u32 = 0x0000_0002;

    struct WindowsRenameInfoBuffer {
        storage: Vec<FILE_RENAME_INFO>,
        byte_len: u32,
    }

    impl WindowsRenameInfoBuffer {
        fn build(destination: &[u16], flags: u32) -> io::Result<Self> {
            let filename_units = destination.strip_suffix(&[0]).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Windows replacement path is missing NUL terminator",
                )
            })?;
            if filename_units.is_empty() || filename_units.contains(&0) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Windows replacement path is empty or contains an interior NUL",
                ));
            }
            if destination.len() > 32_767 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "private replacement path exceeds Windows path limit",
                ));
            }
            let filename_bytes = filename_units
                .len()
                .checked_mul(size_of::<u16>())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Windows replacement filename length overflows",
                    )
                })?;
            let filename_length = u32::try_from(filename_bytes).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Windows replacement filename exceeds Win32 limit",
                )
            })?;
            let copied_bytes =
                destination
                    .len()
                    .checked_mul(size_of::<u16>())
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "Windows replacement buffer byte length overflows",
                        )
                    })?;
            let filename_offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
            let required_bytes = filename_offset.checked_add(copied_bytes).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Windows rename info buffer size overflows",
                )
            })?;
            let buffer_bytes = required_bytes.max(size_of::<FILE_RENAME_INFO>());
            let byte_len = u32::try_from(buffer_bytes).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Windows rename info buffer exceeds Win32 size limit",
                )
            })?;
            let elem_count = buffer_bytes.div_ceil(size_of::<FILE_RENAME_INFO>());
            let mut storage = vec![FILE_RENAME_INFO::default(); elem_count];
            storage[0].Anonymous.Flags = flags;
            storage[0].RootDirectory = null_mut();
            storage[0].FileNameLength = filename_length;
            let base = storage.as_mut_ptr().cast::<u8>();
            unsafe {
                std::ptr::copy_nonoverlapping(
                    destination.as_ptr().cast::<u8>(),
                    base.add(filename_offset),
                    copied_bytes,
                );
            }
            Ok(Self { storage, byte_len })
        }

        fn as_mut_ptr(&mut self) -> *mut c_void {
            self.storage.as_mut_ptr().cast::<c_void>()
        }

        fn byte_len(&self) -> u32 {
            self.byte_len
        }
    }

    pub(super) fn replace_private_with_open_readers(
        staging: &Path,
        final_path: &Path,
    ) -> io::Result<()> {
        let destination = wide_path(final_path)?;
        let mut rename_info = WindowsRenameInfoBuffer::build(
            &destination,
            WINDOWS_RENAME_REPLACE_IF_EXISTS | WINDOWS_RENAME_POSIX_SEMANTICS,
        )?;
        let file = open_private_raw_with_access_share_and_flags(
            staging,
            GENERIC_READ | READ_CONTROL | DELETE,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH,
        )?;
        validate_private(&file, staging)?;
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle().cast::<c_void>(),
                FileRenameInfoEx,
                rename_info.as_mut_ptr(),
                rename_info.byte_len(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        validate_private(&file, final_path)
    }

    fn open_private_raw_with_access(path: &Path, desired_access: u32) -> io::Result<File> {
        open_private_raw_with_access_and_share(
            path,
            desired_access,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
        )
    }

    fn open_private_raw_with_access_and_share(
        path: &Path,
        desired_access: u32,
        share_mode: u32,
    ) -> io::Result<File> {
        open_private_raw_with_access_share_and_flags(
            path,
            desired_access,
            share_mode,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
        )
    }

    fn open_private_raw_with_access_share_and_flags(
        path: &Path,
        desired_access: u32,
        share_mode: u32,
        flags_and_attributes: u32,
    ) -> io::Result<File> {
        let path_wide = wide_path(path)?;
        let handle = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                desired_access,
                share_mode,
                null(),
                OPEN_EXISTING,
                flags_and_attributes,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_handle(handle.cast::<c_void>()) })
    }

    fn equal_sid(left: PSID, right: PSID) -> bool {
        unsafe { EqualSid(left, right) != 0 }
    }

    fn owner_matches_private_policy(owner: PSID, current_user: PSID, administrators: PSID) -> bool {
        !owner.is_null() && (equal_sid(owner, current_user) || equal_sid(owner, administrators))
    }

    pub(super) fn validate_private(file: &File, path: &Path) -> io::Result<()> {
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "private file is not a non-reparse regular file: {}",
                path.display()
            )));
        }
        validate_private_security(file, path, "file")
    }

    pub(super) fn remove_private_while_open(file: &File, path: &Path) -> io::Result<()> {
        validate_private(file, path)?;
        let path_wide = wide_path(path)?;
        if unsafe { windows_sys::Win32::Storage::FileSystem::DeleteFileW(path_wide.as_ptr()) } == 0
        {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub(super) fn durably_remove_private_while_open(file: &File, path: &Path) -> io::Result<()> {
        use rand::RngCore as _;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };

        validate_private(file, path)?;
        let mut random = [0u8; 8];
        rand::rngs::OsRng.fill_bytes(&mut random);
        let tombstone = path.with_file_name(format!(
            ".{}.{}.{}.tombstone",
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("private"),
            std::process::id(),
            hex::encode(random)
        ));
        super::windows_move_path_write_through(path, &tombstone, false)?;

        let tombstone_file = open_private(&tombstone)?;
        let identity = |candidate: &File| -> io::Result<(u32, u64)> {
            let mut information: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe {
                GetFileInformationByHandle(candidate.as_raw_handle().cast(), &mut information)
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok((
                information.dwVolumeSerialNumber,
                (u64::from(information.nFileIndexHigh) << 32)
                    | u64::from(information.nFileIndexLow),
            ))
        };
        if identity(file)? != identity(&tombstone_file)? {
            return Err(permission_error(
                "write-through tombstone does not name the validated private file",
            ));
        }
        drop(tombstone_file);
        let _ = std::fs::remove_file(&tombstone);
        Ok(())
    }

    pub(super) fn validate_private_directory(path: &Path) -> io::Result<()> {
        let directory = open_private_directory_raw(path)?;
        validate_private_directory_handle(&directory, path)
    }

    pub(super) fn private_directory_identity(path: &Path) -> io::Result<String> {
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };

        let directory = open_private_directory_raw(path)?;
        validate_private_directory_handle(&directory, path)?;
        let mut information: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(directory.as_raw_handle().cast(), &mut information) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        let file_index =
            (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow);
        Ok(format!(
            "windows:{:08x}:{file_index:016x}",
            information.dwVolumeSerialNumber
        ))
    }

    pub(super) fn validate_case_insensitive_namespace_parent(path: &Path) -> io::Result<()> {
        let directory = open_private_directory_raw_with_access(path, GENERIC_READ)?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "Windows namespace parent is not a non-reparse directory: {}",
                path.display()
            )));
        }
        let mut information = FILE_CASE_SENSITIVE_INFO::default();
        if unsafe {
            GetFileInformationByHandleEx(
                directory.as_raw_handle().cast(),
                FileCaseSensitiveInfo,
                (&mut information as *mut FILE_CASE_SENSITIVE_INFO).cast(),
                size_of::<FILE_CASE_SENSITIVE_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if information.Flags & FILE_CS_FLAG_CASE_SENSITIVE_DIR != 0 {
            return Err(permission_error(format!(
                "Windows case-sensitive namespace parents are unsupported for ARC durable directory sidecars: {}",
                path.display()
            )));
        }
        Ok(())
    }

    pub(super) fn namespace_parent_identity(path: &Path) -> io::Result<(u32, u64)> {
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };

        let directory = open_private_directory_raw_with_access(path, GENERIC_READ)?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "Windows namespace parent is not a non-reparse directory: {}",
                path.display()
            )));
        }
        let mut information = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(directory.as_raw_handle().cast(), &mut information) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        let file_index =
            (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow);
        Ok((information.dwVolumeSerialNumber, file_index))
    }

    fn open_private_directory_raw(path: &Path) -> io::Result<File> {
        open_private_directory_raw_with_access(path, READ_CONTROL)
    }

    fn open_private_directory_raw_with_access(
        path: &Path,
        desired_access: u32,
    ) -> io::Result<File> {
        let path_wide = wide_path(path)?;
        let handle = unsafe {
            CreateFileW(
                path_wide.as_ptr(),
                desired_access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_handle(handle.cast::<c_void>()) })
    }

    pub(super) fn validate_directory_component_no_link(path: &Path) -> io::Result<()> {
        let directory = open_private_directory_raw_with_access(path, 0)?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "private directory tree contains a reparse/non-directory component: {}",
                path.display()
            )));
        }
        Ok(())
    }

    fn validate_private_directory_handle(directory: &File, path: &Path) -> io::Result<()> {
        let metadata = directory.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "private directory is not a non-reparse directory: {}",
                path.display()
            )));
        }
        validate_private_security(directory, path, "directory")
    }

    fn validate_private_owner(file: &File, path: &Path, object: &str) -> io::Result<()> {
        let current_user = current_user_sid()?;
        let administrators = parse_sid("S-1-5-32-544")?;
        let mut owner: PSID = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle().cast::<c_void>(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let _descriptor_guard = LocalAllocation(descriptor);
        if !owner_matches_private_policy(owner, current_user.as_ptr(), administrators.0) {
            return Err(permission_error(format!(
                "private {object} is not owned by the current Windows user or trusted Administrators group: {}",
                path.display()
            )));
        }
        Ok(())
    }

    fn apply_private_dacl(file: &File) -> io::Result<()> {
        let (descriptor_guard, attributes) = private_security_attributes()?;
        let mut dacl_present = 0;
        let mut dacl_defaulted = 0;
        let mut dacl: *mut ACL = null_mut();
        if unsafe {
            GetSecurityDescriptorDacl(
                attributes.lpSecurityDescriptor,
                &mut dacl_present,
                &mut dacl,
                &mut dacl_defaulted,
            )
        } == 0
            || dacl_present == 0
            || dacl.is_null()
        {
            return Err(io::Error::last_os_error());
        }
        let status = unsafe {
            SetSecurityInfo(
                file.as_raw_handle().cast::<c_void>(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                dacl,
                null_mut(),
            )
        };
        drop(descriptor_guard);
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(())
    }

    pub(super) fn secure_private_directory(path: &Path) -> io::Result<()> {
        let directory = match open_private_directory_raw_with_access(path, READ_CONTROL | WRITE_DAC)
        {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return create_new_private_directory(path);
            }
            Err(error) => return Err(error),
        };
        let metadata = directory.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "private directory is not a non-reparse directory: {}",
                path.display()
            )));
        }
        validate_private_owner(&directory, path, "directory")?;
        if validate_private_security(&directory, path, "directory").is_err() {
            apply_private_dacl(&directory)?;
        }
        validate_private_security(&directory, path, "directory")
    }

    pub(super) fn open_private_owned_migration(path: &Path) -> io::Result<File> {
        let file = open_private_raw_with_access(path, GENERIC_READ | READ_CONTROL | WRITE_DAC)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(permission_error(format!(
                "private file is not a non-reparse regular file: {}",
                path.display()
            )));
        }
        validate_private_owner(&file, path, "file")?;
        if validate_private_security(&file, path, "file").is_err() {
            apply_private_dacl(&file)?;
        }
        validate_private_security(&file, path, "file")?;
        Ok(file)
    }

    fn validate_private_security(file: &File, path: &Path, object: &str) -> io::Result<()> {
        let current_user = current_user_sid()?;
        let system = parse_sid("S-1-5-18")?;
        let administrators = parse_sid("S-1-5-32-544")?;
        let mut owner: PSID = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle().cast::<c_void>(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let _descriptor_guard = LocalAllocation(descriptor);
        if !owner_matches_private_policy(owner, current_user.as_ptr(), administrators.0) {
            return Err(permission_error(format!(
                "private {object} is not owned by the current Windows user or trusted Administrators group: {}",
                path.display()
            )));
        }
        if dacl.is_null() {
            return Err(permission_error(format!(
                "private {object} has a null (world-accessible) Windows DACL: {}",
                path.display()
            )));
        }
        let mut control = 0u16;
        let mut revision = 0u32;
        if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if control & SE_DACL_PROTECTED == 0 {
            return Err(permission_error(format!(
                "private {object} Windows DACL inherits from its parent: {}",
                path.display()
            )));
        }

        let mut current_user_full_control = false;
        let ace_count = unsafe { (*dacl).AceCount } as u32;
        for index in 0..ace_count {
            let mut raw_ace = null_mut();
            if unsafe { GetAce(dacl, index, &mut raw_ace) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let header = unsafe { &*(raw_ace.cast::<ACE_HEADER>()) };
            if header.AceType as u32 == ACCESS_DENIED_ACE_TYPE {
                continue;
            }
            if header.AceType as u32 != ACCESS_ALLOWED_ACE_TYPE
                || (header.AceSize as usize) < size_of::<ACCESS_ALLOWED_ACE>()
            {
                return Err(permission_error(format!(
                    "private {object} has an unsupported Windows allow ACE: {}",
                    path.display()
                )));
            }
            let ace = unsafe { &*(raw_ace.cast::<ACCESS_ALLOWED_ACE>()) };
            let sid = (&ace.SidStart as *const u32).cast_mut().cast::<c_void>();
            let is_current = equal_sid(sid, current_user.as_ptr());
            let is_system = equal_sid(sid, system.0);
            let is_admin = equal_sid(sid, administrators.0);
            if !(is_current || is_system || is_admin) {
                return Err(permission_error(format!(
                    "private {object} grants Windows access outside the current user, LocalSystem, and Administrators: {}",
                    path.display()
                )));
            }
            if ace.Mask & FILE_ALL_ACCESS != FILE_ALL_ACCESS {
                return Err(permission_error(format!(
                    "private {object} has a noncanonical Windows access rule: {}",
                    path.display()
                )));
            }
            current_user_full_control |= is_current;
        }
        if !current_user_full_control {
            return Err(permission_error(format!(
                "private {object} does not grant the current Windows user full control: {}",
                path.display()
            )));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn owner_policy_accepts_for_test(owner: &str, user: &str) -> io::Result<bool> {
        let owner = parse_sid(owner)?;
        let user = parse_sid(user)?;
        let administrators = parse_sid("S-1-5-32-544")?;
        Ok(owner_matches_private_policy(
            owner.0,
            user.0,
            administrators.0,
        ))
    }

    #[cfg(test)]
    fn handle_owner_is_current_user_for_test(handle: &File) -> io::Result<bool> {
        let current_user = current_user_sid()?;
        let mut owner: PSID = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let status = unsafe {
            GetSecurityInfo(
                handle.as_raw_handle().cast::<c_void>(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let _descriptor_guard = LocalAllocation(descriptor);
        Ok(!owner.is_null() && equal_sid(owner, current_user.as_ptr()))
    }

    #[cfg(test)]
    pub(super) fn directory_owner_is_current_user_for_test(path: &Path) -> io::Result<bool> {
        let directory = open_private_directory_raw(path)?;
        handle_owner_is_current_user_for_test(&directory)
    }

    #[cfg(test)]
    #[derive(Debug)]
    pub(super) struct RenameInfoInspectionForTest {
        pub(super) aligned: bool,
        pub(super) byte_len: u32,
        pub(super) allocated_bytes: usize,
        pub(super) flags: u32,
        pub(super) root_directory_is_null: bool,
        pub(super) file_name_length: u32,
        pub(super) copied_wide: Vec<u16>,
    }

    #[cfg(test)]
    pub(super) fn inspect_rename_info_buffer_for_test(
        destination: &[u16],
    ) -> io::Result<RenameInfoInspectionForTest> {
        let buffer = WindowsRenameInfoBuffer::build(
            destination,
            WINDOWS_RENAME_REPLACE_IF_EXISTS | WINDOWS_RENAME_POSIX_SEMANTICS,
        )?;
        let filename_offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
        let copied_bytes = destination.len() * size_of::<u16>();
        let mut copied_wide = vec![0u16; destination.len()];
        unsafe {
            std::ptr::copy_nonoverlapping(
                buffer.storage.as_ptr().cast::<u8>().add(filename_offset),
                copied_wide.as_mut_ptr().cast::<u8>(),
                copied_bytes,
            );
        }
        Ok(RenameInfoInspectionForTest {
            aligned: buffer.storage.as_ptr().is_aligned(),
            byte_len: buffer.byte_len(),
            allocated_bytes: buffer.storage.len() * size_of::<FILE_RENAME_INFO>(),
            flags: unsafe { buffer.storage[0].Anonymous.Flags },
            root_directory_is_null: buffer.storage[0].RootDirectory.is_null(),
            file_name_length: buffer.storage[0].FileNameLength,
            copied_wide,
        })
    }

    #[cfg(test)]
    pub(super) fn file_identity_for_test(file: &File) -> io::Result<(u32, u64)> {
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };

        let mut information: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut information) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok((
            information.dwVolumeSerialNumber,
            (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow),
        ))
    }

    #[cfg(test)]
    pub(super) fn file_owner_is_current_user_for_test(path: &Path) -> io::Result<bool> {
        let file = open_private_raw(path)?;
        handle_owner_is_current_user_for_test(&file)
    }
}
