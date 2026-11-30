use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use crate::exit;
use crate::hashing::sha256_file;
use crate::logging::Log;

pub const USER_AGENT: &str = concat!("arc-legacy-bridge/", env!("CARGO_PKG_VERSION"));
const ATTEMPTS: u32 = 3;
#[cfg(any(windows, test))]
const WINDOWS_ERROR_SHARING_VIOLATION: i32 = 32;
#[cfg(any(windows, test))]
const WINDOWS_ERROR_LOCK_VIOLATION: i32 = 33;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DownloadStart {
    Fresh,
    ResumedOrExisting,
}

fn is_transient_http_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

#[cfg(any(windows, test))]
fn is_transient_windows_raw_os_error(code: Option<i32>) -> bool {
    matches!(
        code,
        Some(WINDOWS_ERROR_SHARING_VIOLATION | WINDOWS_ERROR_LOCK_VIOLATION)
    )
}

fn is_transient_fs_io_error(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    ) {
        return true;
    }
    #[cfg(windows)]
    if is_transient_windows_raw_os_error(error.raw_os_error()) {
        return true;
    }
    false
}

fn is_transient_fs_anyhow_error(error: &anyhow::Error) -> bool {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())
        .is_some_and(is_transient_fs_io_error)
}

pub struct Fetcher {
    agent: ureq::Agent,
    base: String,
    retry_pause: Duration,
}

impl Fetcher {
    pub fn github_release(repository: &str, tag: &str) -> Fetcher {
        Fetcher::with_base(
            format!("https://github.com/{repository}/releases/download/{tag}"),
            true,
        )
    }

    pub fn https_prefix(base: &str) -> Fetcher {
        Fetcher::with_base(base.trim_end_matches('/').to_string(), true)
    }

    fn with_base(base: String, https_only: bool) -> Fetcher {
        let agent = ureq::AgentBuilder::new()
            .https_only(https_only)
            .redirects(8)
            .timeout_connect(Duration::from_secs(20))
            .timeout_read(Duration::from_secs(60))
            .user_agent(USER_AGENT)
            .build();
        Fetcher {
            agent,
            base,
            retry_pause: Duration::from_secs(2),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_local_test_server(base: String) -> Fetcher {
        let mut fetcher = Fetcher::with_base(base, false);
        fetcher.retry_pause = Duration::from_millis(10);
        fetcher
    }

    pub fn url(&self, name: &str) -> String {
        format!("{}/{name}", self.base)
    }

    pub fn ensure_file(
        &self,
        name: &str,
        sha256: &str,
        size: u64,
        dest: &Path,
        log: &mut Log,
    ) -> Result<bool> {
        self.ensure_file_with(name, sha256, size, dest, log, file_matches, rename_path)
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_file_with(
        &self,
        name: &str,
        sha256: &str,
        size: u64,
        dest: &Path,
        log: &mut Log,
        mut verify_file: impl FnMut(&Path, &str, u64) -> Result<bool>,
        mut rename_file: impl FnMut(&Path, &Path) -> io::Result<()>,
    ) -> Result<bool> {
        if fs::symlink_metadata(dest).is_ok() {
            match verify_file(dest, sha256, size) {
                Ok(true) => return Ok(false),
                Ok(false) => {
                    log.warn(&format!(
                        "cached {name} does not match its pinned digest; fetching it again"
                    ));
                    if let Err(error) = fs::remove_file(dest) {
                        if is_transient_fs_io_error(&error) {
                            return Err(exit::unavailable(format!(
                                "cannot remove mismatching {}: {error}",
                                dest.display()
                            )));
                        }
                        return Err(anyhow::Error::new(error)
                            .context(format!("cannot remove mismatching {}", dest.display())));
                    }
                }
                Err(error) if is_transient_fs_anyhow_error(&error) => {
                    return Err(exit::unavailable(format!(
                        "cannot verify cached {}: {error:#}",
                        dest.display()
                    )));
                }
                Err(error) => return Err(error),
            }
        }
        let partial = partial_path(dest)?;
        let mut last_error = anyhow!("no download attempt was made");
        for attempt in 1..=ATTEMPTS {
            match self.download_once(name, size, &partial) {
                Ok(start) => match verify_file(&partial, sha256, size) {
                    Ok(true) => match rename_file(&partial, dest) {
                        Ok(()) => return Ok(true),
                        Err(error) if is_transient_fs_io_error(&error) => {
                            let error = anyhow::Error::new(error)
                                .context(format!("cannot move {} into place", dest.display()));
                            log.warn(&format!(
                                "moving verified {name} into place failed transiently (attempt {attempt}/{ATTEMPTS}): {error:#}"
                            ));
                            last_error = error;
                        }
                        Err(error) => {
                            return Err(anyhow::Error::new(error)
                                .context(format!("cannot move {} into place", dest.display())));
                        }
                    },
                    Ok(false) => {
                        let _ = fs::remove_file(&partial);
                        log.warn(&format!(
                            "downloaded {name} does not match its pinned SHA-256 (attempt {attempt}/{ATTEMPTS}); discarded"
                        ));
                        if start == DownloadStart::Fresh {
                            last_error = exit::refused(format!(
                                "downloaded {name} does not match its pinned SHA-256"
                            ));
                            break;
                        }
                        last_error = anyhow!(
                            "resumed or cached {name} does not match its pinned SHA-256; discarded"
                        );
                    }
                    Err(error) if is_transient_fs_anyhow_error(&error) => {
                        log.warn(&format!(
                            "verifying downloaded {name} failed transiently (attempt {attempt}/{ATTEMPTS}): {error:#}"
                        ));
                        last_error = error;
                    }
                    Err(error) => return Err(error),
                },
                Err(error) => {
                    log.warn(&format!(
                        "download of {name} failed (attempt {attempt}/{ATTEMPTS}): {error:#}"
                    ));
                    let non_retryable = exit::code_for(&error) == exit::EX_CONFIG;
                    last_error = error;
                    if non_retryable {
                        break;
                    }
                }
            }
            if attempt < ATTEMPTS {
                std::thread::sleep(self.retry_pause * attempt);
            }
        }
        if exit::code_for(&last_error) == exit::EX_CONFIG {
            return Err(exit::refused(format!(
                "refused {name} from {}: {last_error:#}",
                self.url(name)
            )));
        }
        Err(exit::unavailable(format!(
            "could not fetch the pinned {name} from {}: {last_error:#}",
            self.url(name)
        )))
    }

    fn download_once(&self, name: &str, size: u64, partial: &Path) -> Result<DownloadStart> {
        let offset = match fs::symlink_metadata(partial) {
            Ok(metadata) if metadata.is_file() && metadata.len() <= size => metadata.len(),
            Ok(_) => {
                fs::remove_file(partial)
                    .with_context(|| format!("cannot reset {}", partial.display()))?;
                0
            }
            Err(_) => 0,
        };
        if offset == size {
            return Ok(DownloadStart::ResumedOrExisting);
        }
        let mut request = self
            .agent
            .get(&self.url(name))
            .set("Accept-Encoding", "identity");
        if offset > 0 {
            request = request.set("Range", &format!("bytes={offset}-"));
        }
        let response = match request.call() {
            Ok(response) => response,
            Err(ureq::Error::Status(416, _)) if offset > 0 => {
                let _ = fs::remove_file(partial);
                bail!("the server rejected resuming {name}; the next attempt starts over");
            }
            Err(ureq::Error::Status(status, _)) => {
                if is_transient_http_status(status) {
                    bail!("GET {name} returned HTTP {status}");
                }
                return Err(exit::refused(format!("GET {name} returned HTTP {status}")));
            }
            Err(error) => bail!("GET {name} failed: {error}"),
        };
        let status = response.status();
        let (mut file, mut written, start) = if status == 206 && offset > 0 {
            let expected = format!("bytes {offset}-");
            let range_ok = response
                .header("Content-Range")
                .is_some_and(|value| value.starts_with(&expected));
            if !range_ok {
                let _ = fs::remove_file(partial);
                bail!("GET {name} returned an unexpected byte range");
            }
            let file = OpenOptions::new()
                .append(true)
                .open(partial)
                .with_context(|| format!("cannot append to {}", partial.display()))?;
            (file, offset, DownloadStart::ResumedOrExisting)
        } else if status == 200 {
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(partial)
                .with_context(|| format!("cannot write {}", partial.display()))?;
            (file, 0, DownloadStart::Fresh)
        } else {
            return Err(exit::refused(format!("GET {name} returned HTTP {status}")));
        };

        let mut reader = response.into_reader().take(size - written + 1);
        let mut buffer = vec![0_u8; 256 * 1024];
        loop {
            let read = reader
                .read(&mut buffer)
                .with_context(|| format!("reading {name} was interrupted"))?;
            if read == 0 {
                break;
            }
            written += read as u64;
            if written > size {
                drop(file);
                let _ = fs::remove_file(partial);
                if start == DownloadStart::Fresh {
                    return Err(exit::refused(format!(
                        "{name} is larger than its pinned size"
                    )));
                }
                bail!(
                    "{name} exceeded its pinned size while resuming; the next attempt starts over"
                );
            }
            file.write_all(&buffer[..read])
                .with_context(|| format!("cannot write {}", partial.display()))?;
        }
        file.sync_all()
            .with_context(|| format!("cannot flush {}", partial.display()))?;
        if written != size {
            bail!("{name} ended after {written} of {size} bytes; the next attempt resumes");
        }
        Ok(start)
    }
}

fn rename_path(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

pub fn file_matches(path: &Path, sha256: &str, size: u64) -> Result<bool> {
    file_matches_with_metadata(path, sha256, size, fs::symlink_metadata(path))
}

fn file_matches_with_metadata(
    path: &Path,
    sha256: &str,
    size: u64,
    metadata: io::Result<fs::Metadata>,
) -> Result<bool> {
    let metadata = match metadata {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(anyhow::Error::new(error)
                .context(format!("cannot inspect pinned file {}", path.display())));
        }
    };
    if !metadata.is_file() || metadata.len() != size {
        return Ok(false);
    }
    let digest = sha256_file(path).with_context(|| format!("cannot hash {}", path.display()))?;
    Ok(digest == sha256)
}

pub(crate) fn partial_path(dest: &Path) -> Result<PathBuf> {
    let name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("{} has no file name", dest.display()))?;
    Ok(dest.with_file_name(format!("{name}.partial")))
}

#[cfg(test)]
pub(crate) mod test_server {
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    pub struct TestServer {
        pub base: String,
        pub requests: Arc<Mutex<Vec<String>>>,
    }

    pub fn serve(files: BTreeMap<String, Vec<u8>>, cut_after: Option<usize>) -> TestServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        std::thread::spawn(move || {
            let mut cut = cut_after;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    continue;
                }
                let mut range_start: Option<usize> = None;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                        break;
                    }
                    let lower = header.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("range: bytes=") {
                        range_start = value.trim().trim_end_matches('-').parse().ok();
                    }
                }
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .to_string();
                seen.lock()
                    .unwrap()
                    .push(format!("{path} range={range_start:?}"));
                let Some(body) = files.get(&path) else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                };
                let (status, start) = match range_start {
                    Some(start) if start < body.len() => ("206 Partial Content", start),
                    _ => ("200 OK", 0),
                };
                let mut slice = &body[start..];
                let mut header = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    slice.len()
                );
                if start > 0 {
                    header.push_str(&format!(
                        "Content-Range: bytes {start}-{}/{}\r\n",
                        body.len() - 1,
                        body.len()
                    ));
                }
                header.push_str("\r\n");
                let _ = stream.write_all(header.as_bytes());
                if let Some(limit) = cut.take() {
                    slice = &slice[..limit.min(slice.len())];
                }
                let _ = stream.write_all(slice);
            }
        });
        TestServer { base, requests }
    }
}

#[cfg(test)]
mod tests {
    use super::test_server::serve;
    use super::*;
    use crate::hashing::sha256_bytes;
    use crate::layout::test_support::TempDir;
    use std::collections::BTreeMap;

    fn payload() -> Vec<u8> {
        (0..700_000_u32).map(|value| (value % 253) as u8).collect()
    }

    fn files(body: &[u8]) -> BTreeMap<String, Vec<u8>> {
        let mut files = BTreeMap::new();
        files.insert("asset".to_string(), body.to_vec());
        files
    }

    #[test]
    fn downloads_verifies_and_then_reuses_the_cache() {
        let body = payload();
        let server = serve(files(&body), None);
        let fetcher = Fetcher::for_local_test_server(server.base.clone());
        let temp = TempDir::new("fetch-cache");
        let dest = temp.path().join("asset");
        let mut log = Log::stderr_only();
        let digest = sha256_bytes(&body);
        assert!(
            fetcher
                .ensure_file("asset", &digest, body.len() as u64, &dest, &mut log)
                .unwrap()
        );
        assert_eq!(fs::read(&dest).unwrap(), body);
        assert!(
            !fetcher
                .ensure_file("asset", &digest, body.len() as u64, &dest, &mut log)
                .unwrap()
        );
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }

    #[test]
    fn an_interrupted_download_resumes_with_a_range() {
        let body = payload();
        let server = serve(files(&body), Some(123_457));
        let fetcher = Fetcher::for_local_test_server(server.base.clone());
        let temp = TempDir::new("fetch-resume");
        let dest = temp.path().join("asset");
        let mut log = Log::stderr_only();
        fetcher
            .ensure_file(
                "asset",
                &sha256_bytes(&body),
                body.len() as u64,
                &dest,
                &mut log,
            )
            .unwrap();
        assert_eq!(fs::read(&dest).unwrap(), body);
        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(requests[1].contains("range=Some(123457)"), "{requests:?}");
    }

    #[test]
    fn a_tampered_cache_is_replaced_and_a_wrong_payload_is_rejected() {
        let body = payload();
        let server = serve(files(&body), None);
        let fetcher = Fetcher::for_local_test_server(server.base.clone());
        let temp = TempDir::new("fetch-tamper");
        let dest = temp.path().join("asset");
        let mut log = Log::stderr_only();
        let mut tampered = body.clone();
        tampered[10] ^= 1;
        fs::write(&dest, &tampered).unwrap();
        fetcher
            .ensure_file(
                "asset",
                &sha256_bytes(&body),
                body.len() as u64,
                &dest,
                &mut log,
            )
            .unwrap();
        assert_eq!(fs::read(&dest).unwrap(), body);

        let other = temp.path().join("other");
        let before_wrong_requests = server.requests.lock().unwrap().len();
        let error = fetcher
            .ensure_file(
                "asset",
                &"0".repeat(64),
                body.len() as u64,
                &other,
                &mut log,
            )
            .unwrap_err();
        assert_eq!(exit::code_for(&error), exit::EX_CONFIG);
        assert_eq!(
            server.requests.lock().unwrap().len() - before_wrong_requests,
            1
        );
        assert!(!other.exists());
        assert!(!temp.path().join("other.partial").exists());
    }

    #[test]
    fn an_oversized_or_missing_asset_is_rejected() {
        let body = payload();
        let server = serve(files(&body), None);
        let fetcher = Fetcher::for_local_test_server(server.base.clone());
        let temp = TempDir::new("fetch-oversize");
        let mut log = Log::stderr_only();
        let short = temp.path().join("short");
        let oversize = fetcher
            .ensure_file(
                "asset",
                &sha256_bytes(&body[..1000]),
                1000,
                &short,
                &mut log,
            )
            .unwrap_err();
        assert_eq!(exit::code_for(&oversize), exit::EX_CONFIG);
        assert_eq!(server.requests.lock().unwrap().len(), 1);
        assert!(!short.exists());
        let missing = temp.path().join("missing");
        let not_found = fetcher
            .ensure_file("absent", &sha256_bytes(b""), 1, &missing, &mut log)
            .unwrap_err();
        assert_eq!(exit::code_for(&not_found), exit::EX_CONFIG);
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }

    #[test]
    fn corrupt_existing_partial_recovers_on_fresh_retry_and_http_503_is_transient() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let body = payload();
        let server = serve(files(&body), None);
        let fetcher = Fetcher::for_local_test_server(server.base.clone());
        let temp = TempDir::new("fetch-corrupt-partial");
        let dest = temp.path().join("asset");
        let mut corrupt_partial = body.clone();
        corrupt_partial[0] ^= 0xFF;
        fs::write(partial_path(&dest).unwrap(), &corrupt_partial).unwrap();
        let mut log = Log::stderr_only();
        assert!(
            fetcher
                .ensure_file(
                    "asset",
                    &sha256_bytes(&body),
                    body.len() as u64,
                    &dest,
                    &mut log,
                )
                .unwrap()
        );
        assert_eq!(fs::read(&dest).unwrap(), body);
        assert_eq!(server.requests.lock().unwrap().len(), 1);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(Mutex::new(0u32));
        let seen = Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming().take(ATTEMPTS as usize) {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok() {
                    if line.trim().is_empty() {
                        break;
                    }
                    line.clear();
                }
                *seen.lock().unwrap() += 1;
                let _ = stream.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        let transient_fetcher = Fetcher::for_local_test_server(base);
        let unavailable_dest = temp.path().join("outage");
        let err = transient_fetcher
            .ensure_file(
                "asset",
                &sha256_bytes(&body),
                body.len() as u64,
                &unavailable_dest,
                &mut log,
            )
            .unwrap_err();
        assert_eq!(exit::code_for(&err), exit::EX_UNAVAILABLE);
        assert_eq!(*hits.lock().unwrap(), ATTEMPTS);
    }

    #[test]
    fn metadata_errors_remain_distinct_from_missing_or_corrupt_files() {
        let temp = TempDir::new("fetch-metadata-errors");
        let path = temp.path().join("asset");
        let body = payload();
        let digest = sha256_bytes(&body);
        assert!(!file_matches(&path, &digest, body.len() as u64).unwrap());
        fs::write(&path, &body).unwrap();
        assert!(file_matches(&path, &digest, body.len() as u64).unwrap());
        for kind in [
            io::ErrorKind::Interrupted,
            io::ErrorKind::WouldBlock,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::Other,
        ] {
            let error = file_matches_with_metadata(
                &path,
                &digest,
                body.len() as u64,
                Err(io::Error::from(kind)),
            )
            .expect_err(
                "metadata I/O errors must reach retry classification, not become a digest mismatch",
            );
            assert_eq!(
                is_transient_fs_anyhow_error(&error),
                matches!(kind, io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock)
            );
            assert_eq!(fs::read(&path).unwrap(), body);
        }
    }

    fn read_http_range_start(stream: &std::net::TcpStream) -> Option<usize> {
        use std::io::{BufRead, BufReader};

        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = String::new();
        let _ = reader.read_line(&mut request_line);
        let mut range_start: Option<usize> = None;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                break;
            }
            let lower = header.to_ascii_lowercase();
            if let Some(value) = lower.strip_prefix("range: bytes=") {
                range_start = value.trim().trim_end_matches('-').parse().ok();
            }
        }
        range_start
    }

    #[test]
    fn final_attempt_resumed_corrupt_partial_returns_unavailable_and_next_call_recovers_fresh() {
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let body = payload();
        let digest = sha256_bytes(&body);
        let prefix_len = 123_457usize;
        let temp = TempDir::new("fetch-final-resumed-corrupt");
        let dest = temp.path().join("asset");
        let partial = partial_path(&dest).unwrap();
        let mut corrupt_prefix = body[..prefix_len].to_vec();
        corrupt_prefix[0] ^= 0xFF;
        fs::write(&partial, &corrupt_prefix).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let seen_ranges = Arc::clone(&ranges);
        let server_body = body.clone();
        let server_thread = std::thread::spawn(move || {
            for (index, stream) in listener.incoming().take(4).enumerate() {
                let mut stream = stream.unwrap();
                let range_start = read_http_range_start(&stream);
                seen_ranges.lock().unwrap().push(range_start);
                match index {
                    0 | 1 => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                    2 => {
                        let start = range_start.unwrap();
                        let tail = &server_body[start..];
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{}\r\nConnection: close\r\n\r\n",
                            tail.len(),
                            server_body.len() - 1,
                            server_body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(tail);
                    }
                    3 => {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            server_body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&server_body);
                    }
                    _ => unreachable!(),
                }
            }
        });

        let fetcher = Fetcher::for_local_test_server(base);
        let mut log = Log::stderr_only();
        let err = fetcher
            .ensure_file("asset", &digest, body.len() as u64, &dest, &mut log)
            .unwrap_err();
        assert_eq!(exit::code_for(&err), exit::EX_UNAVAILABLE);
        assert!(!partial.exists());
        assert!(!dest.exists());
        assert_eq!(
            ranges.lock().unwrap().clone(),
            vec![Some(prefix_len), Some(prefix_len), Some(prefix_len)]
        );

        assert!(
            fetcher
                .ensure_file("asset", &digest, body.len() as u64, &dest, &mut log)
                .unwrap()
        );
        server_thread.join().unwrap();
        assert_eq!(fs::read(&dest).unwrap(), body);
        assert!(!partial.exists());
        assert_eq!(
            ranges.lock().unwrap().clone(),
            vec![Some(prefix_len), Some(prefix_len), Some(prefix_len), None]
        );
    }

    #[test]
    fn transient_post_download_rename_and_verify_io_retry_preserving_verified_partial() {
        assert!(is_transient_fs_io_error(&io::Error::from(
            io::ErrorKind::Interrupted
        )));
        assert!(is_transient_fs_io_error(&io::Error::from(
            io::ErrorKind::WouldBlock
        )));
        assert!(!is_transient_fs_io_error(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
        assert!(!is_transient_fs_io_error(&io::Error::from(
            io::ErrorKind::NotFound
        )));
        assert!(!is_transient_fs_io_error(&io::Error::other(
            "permanent disk error"
        )));
        assert!(is_transient_windows_raw_os_error(Some(
            WINDOWS_ERROR_SHARING_VIOLATION
        )));
        assert!(is_transient_windows_raw_os_error(Some(
            WINDOWS_ERROR_LOCK_VIOLATION
        )));
        assert!(!is_transient_windows_raw_os_error(Some(5)));
        assert!(!is_transient_windows_raw_os_error(None));
        #[cfg(windows)]
        {
            assert!(is_transient_fs_io_error(&io::Error::from_raw_os_error(
                WINDOWS_ERROR_SHARING_VIOLATION
            )));
            assert!(is_transient_fs_io_error(&io::Error::from_raw_os_error(
                WINDOWS_ERROR_LOCK_VIOLATION
            )));
            assert!(!is_transient_fs_io_error(&io::Error::from_raw_os_error(5)));
        }
        #[cfg(unix)]
        {
            assert!(!is_transient_fs_io_error(&io::Error::from_raw_os_error(
                WINDOWS_ERROR_SHARING_VIOLATION
            )));
            assert!(!is_transient_fs_io_error(&io::Error::from_raw_os_error(
                WINDOWS_ERROR_LOCK_VIOLATION
            )));
        }

        let body = payload();
        let digest = sha256_bytes(&body);
        let server = serve(files(&body), None);
        let fetcher = Fetcher::for_local_test_server(server.base.clone());
        let temp = TempDir::new("fetch-transient-rename");
        let mut log = Log::stderr_only();

        let dest_recovers = temp.path().join("rename-recovers");
        let partial_recovers = partial_path(&dest_recovers).unwrap();
        let mut rename_calls = 0u32;
        assert!(
            fetcher
                .ensure_file_with(
                    "asset",
                    &digest,
                    body.len() as u64,
                    &dest_recovers,
                    &mut log,
                    file_matches,
                    |from, to| {
                        rename_calls += 1;
                        assert_eq!(from, partial_recovers.as_path());
                        assert!(from.exists());
                        match rename_calls {
                            1 => Err(io::Error::from(io::ErrorKind::WouldBlock)),
                            2 => Err(io::Error::from(io::ErrorKind::Interrupted)),
                            _ => fs::rename(from, to),
                        }
                    },
                )
                .unwrap()
        );
        assert_eq!(rename_calls, 3);
        assert_eq!(server.requests.lock().unwrap().len(), 1);
        assert_eq!(fs::read(&dest_recovers).unwrap(), body);
        assert!(!partial_recovers.exists());

        let dest_exhausted = temp.path().join("rename-exhausted");
        let partial_exhausted = partial_path(&dest_exhausted).unwrap();
        let requests_before_exhausted = server.requests.lock().unwrap().len();
        let mut exhausted_renames = 0u32;
        let exhausted_err = fetcher
            .ensure_file_with(
                "asset",
                &digest,
                body.len() as u64,
                &dest_exhausted,
                &mut log,
                file_matches,
                |from, _| {
                    exhausted_renames += 1;
                    assert_eq!(from, partial_exhausted.as_path());
                    Err(io::Error::from(io::ErrorKind::WouldBlock))
                },
            )
            .unwrap_err();
        assert_eq!(exit::code_for(&exhausted_err), exit::EX_UNAVAILABLE);
        assert_eq!(exhausted_renames, ATTEMPTS);
        assert_eq!(
            server.requests.lock().unwrap().len() - requests_before_exhausted,
            1
        );
        assert!(partial_exhausted.exists());
        assert!(!dest_exhausted.exists());

        assert!(
            fetcher
                .ensure_file(
                    "asset",
                    &digest,
                    body.len() as u64,
                    &dest_exhausted,
                    &mut log,
                )
                .unwrap()
        );
        assert_eq!(
            server.requests.lock().unwrap().len() - requests_before_exhausted,
            1
        );
        assert_eq!(fs::read(&dest_exhausted).unwrap(), body);
        assert!(!partial_exhausted.exists());

        let dest_verify = temp.path().join("verify-transient");
        let requests_before_verify = server.requests.lock().unwrap().len();
        let mut verify_calls = 0u32;
        assert!(
            fetcher
                .ensure_file_with(
                    "asset",
                    &digest,
                    body.len() as u64,
                    &dest_verify,
                    &mut log,
                    |path, sha, size| {
                        verify_calls += 1;
                        if verify_calls == 1 {
                            let io_err = io::Error::from(io::ErrorKind::Interrupted);
                            return Err(anyhow::Error::new(io_err).context("transient hash read"));
                        }
                        file_matches(path, sha, size)
                    },
                    rename_path,
                )
                .unwrap()
        );
        assert_eq!(verify_calls, 2);
        assert_eq!(
            server.requests.lock().unwrap().len() - requests_before_verify,
            1
        );
        assert_eq!(fs::read(&dest_verify).unwrap(), body);

        let dest_perm_rename = temp.path().join("rename-perm-denied");
        let mut perm_rename_calls = 0u32;
        let perm_rename_err = fetcher
            .ensure_file_with(
                "asset",
                &digest,
                body.len() as u64,
                &dest_perm_rename,
                &mut log,
                file_matches,
                |_, _| {
                    perm_rename_calls += 1;
                    Err(io::Error::from(io::ErrorKind::PermissionDenied))
                },
            )
            .unwrap_err();
        assert_eq!(exit::code_for(&perm_rename_err), exit::EX_SOFTWARE);
        assert_eq!(perm_rename_calls, 1);

        let dest_perm_verify = temp.path().join("verify-perm-denied");
        let mut perm_verify_calls = 0u32;
        let perm_verify_err = fetcher
            .ensure_file_with(
                "asset",
                &digest,
                body.len() as u64,
                &dest_perm_verify,
                &mut log,
                |_, _, _| {
                    perm_verify_calls += 1;
                    let io_err = io::Error::from(io::ErrorKind::PermissionDenied);
                    Err(anyhow::Error::new(io_err).context("cannot hash"))
                },
                rename_path,
            )
            .unwrap_err();
        assert_eq!(exit::code_for(&perm_verify_err), exit::EX_SOFTWARE);
        assert_eq!(perm_verify_calls, 1);
    }

    #[test]
    fn http_416_resets_resumed_download_and_fails_closed_on_fresh_request() {
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        assert!(!is_transient_http_status(416));
        assert!(is_transient_http_status(408));
        assert!(is_transient_http_status(429));
        assert!(is_transient_http_status(503));

        let body = payload();
        let digest = sha256_bytes(&body);
        let temp = TempDir::new("fetch-416");
        let mut log = Log::stderr_only();

        let dest_resume = temp.path().join("resumed-416");
        let partial_resume = partial_path(&dest_resume).unwrap();
        fs::write(&partial_resume, &body[..1024]).unwrap();
        let resume_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let resume_base = format!("http://{}", resume_listener.local_addr().unwrap());
        let resume_ranges = Arc::new(Mutex::new(Vec::new()));
        let seen_resume_ranges = Arc::clone(&resume_ranges);
        let server_body = body.clone();
        let resume_thread = std::thread::spawn(move || {
            for (index, stream) in resume_listener.incoming().take(2).enumerate() {
                let mut stream = stream.unwrap();
                let range_start = read_http_range_start(&stream);
                seen_resume_ranges.lock().unwrap().push(range_start);
                if index == 0 {
                    let _ = stream.write_all(
                        b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                } else {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        server_body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&server_body);
                }
            }
        });
        let resume_fetcher = Fetcher::for_local_test_server(resume_base);
        assert!(
            resume_fetcher
                .ensure_file("asset", &digest, body.len() as u64, &dest_resume, &mut log,)
                .unwrap()
        );
        resume_thread.join().unwrap();
        assert_eq!(fs::read(&dest_resume).unwrap(), body);
        assert!(!partial_resume.exists());
        assert_eq!(
            resume_ranges.lock().unwrap().clone(),
            vec![Some(1024), None]
        );

        let dest_fresh = temp.path().join("fresh-416");
        let partial_fresh = partial_path(&dest_fresh).unwrap();
        let fresh_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let fresh_base = format!("http://{}", fresh_listener.local_addr().unwrap());
        let fresh_ranges = Arc::new(Mutex::new(Vec::new()));
        let seen_fresh_ranges = Arc::clone(&fresh_ranges);
        let fresh_thread = std::thread::spawn(move || {
            for stream in fresh_listener.incoming().take(1) {
                let mut stream = stream.unwrap();
                let range_start = read_http_range_start(&stream);
                seen_fresh_ranges.lock().unwrap().push(range_start);
                let _ = stream.write_all(
                    b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        let fresh_fetcher = Fetcher::for_local_test_server(fresh_base);
        let fresh_err = fresh_fetcher
            .ensure_file("asset", &digest, body.len() as u64, &dest_fresh, &mut log)
            .unwrap_err();
        fresh_thread.join().unwrap();
        assert_eq!(exit::code_for(&fresh_err), exit::EX_CONFIG);
        assert_eq!(fresh_ranges.lock().unwrap().clone(), vec![None]);
        assert!(!dest_fresh.exists());
        assert!(!partial_fresh.exists());
    }
}
