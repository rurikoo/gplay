use std::fmt;
use std::io;
use std::path::{Component, Path};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use base64::engine::general_purpose::{
    STANDARD_NO_PAD_INDIFFERENT, URL_SAFE_NO_PAD, URL_SAFE_NO_PAD_INDIFFERENT,
};
use base64::Engine as _;
use futures_util::{stream, StreamExt};
use reqwest::header::{HeaderValue, COOKIE};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncWriteExt, BufWriter};
use url::Url;

use crate::consts::defaults::DEFAULT_MAX_CONCURRENT_DOWNLOADS;
use crate::error::{Error as GpapiError, ErrorKind as GpapiErrorKind};

const WRITE_BUFFER_CAPACITY: usize = 64 * 1024;
static PART_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Progress callback receiving bytes downloaded so far for one file.
pub type ProgressCallback = Box<dyn Fn(u64) + Send + Sync>;

/// Factory callback receiving `(filename, total_bytes)` and returning a per-file progress callback.
pub type DownloadCallback = Box<dyn Fn(String, u64) -> ProgressCallback + Send + Sync>;

/// Metadata for a single downloadable artifact returned by Google Play delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadFile {
    pub name: String,
    pub url: String,
    pub sha256: Option<String>,
    pub sha1: Option<String>,
    pub size: Option<u64>,
}

/// Download URLs, integrity hashes, and auth cookies for a package release.
#[derive(Clone, PartialEq, Eq)]
pub struct DownloadInfo {
    pub main_apk: Option<DownloadFile>,
    pub splits: Vec<DownloadFile>,
    pub additional_files: Vec<DownloadFile>,
    pub dex_metadata: Option<DownloadFile>,
    pub auth_cookies: Vec<(String, String)>,
}

impl fmt::Debug for DownloadInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_cookies: Vec<(&str, &str)> = self
            .auth_cookies
            .iter()
            .map(|(k, _)| (k.as_str(), "[REDACTED]"))
            .collect();
        f.debug_struct("DownloadInfo")
            .field("main_apk", &self.main_apk)
            .field("splits", &self.splits)
            .field("additional_files", &self.additional_files)
            .field("dex_metadata", &self.dex_metadata)
            .field("auth_cookies", &redacted_cookies)
            .finish()
    }
}

/// Controls which artifacts [`crate::Gpapi::download`] fetches and how downloads execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadOptions {
    pub split_if_available: bool,
    pub dex_metadata_if_available: bool,
    pub include_additional_files: bool,
    pub max_concurrent: usize,
    pub verify_checksums: bool,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            split_if_available: true,
            dex_metadata_if_available: true,
            include_additional_files: true,
            max_concurrent: DEFAULT_MAX_CONCURRENT_DOWNLOADS,
            verify_checksums: true,
        }
    }
}

pub(crate) fn validate_path_segment(segment: &str) -> Result<(), GpapiError> {
    if segment.is_empty()
        || segment.contains('/')
        || segment.contains('\\')
        || segment.contains('\0')
    {
        return Err(GpapiError::new(GpapiErrorKind::InvalidPath(
            segment.to_owned(),
        )));
    }
    let mut components = Path::new(segment).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(GpapiError::new(GpapiErrorKind::InvalidPath(
            segment.to_owned(),
        ))),
    }
}

enum FileHasher {
    None,
    Sha256 { hasher: Sha256, expected: String },
    Sha1 { hasher: Sha1, expected: String },
}

impl FileHasher {
    fn from_file(file: &DownloadFile, verify: bool) -> Self {
        if !verify {
            return Self::None;
        }
        if let Some(expected) = &file.sha256 {
            Self::Sha256 {
                hasher: Sha256::new(),
                expected: expected.clone(),
            }
        } else if let Some(expected) = &file.sha1 {
            Self::Sha1 {
                hasher: Sha1::new(),
                expected: expected.clone(),
            }
        } else {
            Self::None
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::None => {}
            Self::Sha256 { hasher, .. } => hasher.update(bytes),
            Self::Sha1 { hasher, .. } => hasher.update(bytes),
        }
    }

    fn verify(self) -> Result<(), GpapiError> {
        let (actual, expected) = match self {
            Self::None => return Ok(()),
            Self::Sha256 { hasher, expected } => (hasher.finalize().to_vec(), expected),
            Self::Sha1 { hasher, expected } => (hasher.finalize().to_vec(), expected),
        };
        if hash_matches(&expected, &actual) {
            Ok(())
        } else {
            Err(GpapiError::new(GpapiErrorKind::ChecksumMismatch {
                expected,
                actual: URL_SAFE_NO_PAD.encode(&actual),
            }))
        }
    }
}

pub(crate) fn hash_matches(expected: &str, actual: &[u8]) -> bool {
    let trimmed = expected.trim();
    if trimmed.len() == actual.len() * 2 {
        if let Some(hex_bytes) = decode_hex(trimmed) {
            return hex_bytes == actual;
        }
    }
    if let Ok(decoded) = URL_SAFE_NO_PAD_INDIFFERENT.decode(trimmed) {
        if decoded.len() == actual.len() {
            return decoded == actual;
        }
    }
    if let Ok(decoded) = STANDARD_NO_PAD_INDIFFERENT.decode(trimmed) {
        if decoded.len() == actual.len() {
            return decoded == actual;
        }
    }
    false
}

fn decode_hex(input: &str) -> Option<Vec<u8>> {
    if !input.is_ascii() || !input.len().is_multiple_of(2) {
        return None;
    }
    let bytes = input.as_bytes();
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(chunks.len());
    for pair in chunks {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn build_cookie_header(
    cookies: &[(String, String)],
) -> Result<Option<HeaderValue>, GpapiError> {
    if cookies.is_empty() {
        return Ok(None);
    }
    let joined = cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    let mut header = HeaderValue::from_str(&joined)?;
    header.set_sensitive(true);
    Ok(Some(header))
}

pub(crate) fn validate_download_url(raw_url: &str, has_cookies: bool) -> Result<Url, GpapiError> {
    let url = Url::parse(raw_url)?;
    if has_cookies && url.scheme() != "https" {
        return Err(GpapiError::new(GpapiErrorKind::InvalidResponse));
    }
    Ok(url)
}

enum TransferOutcome {
    Done,
    Cancelled,
}

async fn publish_staged_file(part_path: &Path, final_path: &Path) -> Result<(), GpapiError> {
    match tokio::fs::hard_link(part_path, final_path).await {
        Ok(()) => {
            let _ = tokio::fs::remove_file(part_path).await;
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            Err(GpapiError::new(GpapiErrorKind::FileExists))
        }
        Err(err) if err.kind() == io::ErrorKind::Unsupported => {
            if tokio::fs::try_exists(final_path).await? {
                return Err(GpapiError::new(GpapiErrorKind::FileExists));
            }
            tokio::fs::rename(part_path, final_path).await?;
            Ok(())
        }
        Err(err) => Err(GpapiError::from(err)),
    }
}

async fn download_single_file(
    client: &reqwest::Client,
    file: &DownloadFile,
    dst_dir: &Path,
    cookie: Option<&HeaderValue>,
    verify_checksums: bool,
    cb: Option<&DownloadCallback>,
    cancel: &AtomicBool,
) -> Result<TransferOutcome, GpapiError> {
    if cancel.load(Ordering::Acquire) {
        return Ok(TransferOutcome::Cancelled);
    }

    validate_path_segment(&file.name)?;
    let url = validate_download_url(&file.url, cookie.is_some())?;

    let final_path = dst_dir.join(&file.name);
    if tokio::fs::try_exists(&final_path).await? {
        return Err(GpapiError::new(GpapiErrorKind::FileExists));
    }

    let mut req = client.get(url);
    if let Some(cookie_val) = cookie {
        req = req.header(COOKIE, cookie_val.clone());
    }

    let resp = req.send().await?;
    if cookie.is_some() && resp.url().scheme() != "https" {
        return Err(GpapiError::new(GpapiErrorKind::InvalidResponse));
    }

    let status = resp.status();
    if !status.is_success() {
        let body = resp.bytes().await.unwrap_or_default();
        let message = String::from_utf8_lossy(&body)
            .chars()
            .take(512)
            .collect::<String>();
        return Err(GpapiError::new(GpapiErrorKind::HttpStatus {
            status: status.as_u16(),
            message,
        }));
    }

    let progress = cb.and_then(|factory| {
        resp.content_length()
            .or(file.size)
            .map(|len| factory(file.name.clone(), len))
    });

    let seq = PART_COUNTER.fetch_add(1, Ordering::Relaxed);
    let part_path = dst_dir.join(format!(".{}.{}.{seq}.part", file.name, std::process::id()));
    let dest = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part_path)
        .await?;

    let transfer = async {
        let mut writer = BufWriter::with_capacity(WRITE_BUFFER_CAPACITY, dest);
        let mut hasher = FileHasher::from_file(file, verify_checksums);
        let mut stream = resp.bytes_stream();
        let mut downloaded: u64 = 0;

        while let Some(chunk) = stream.next().await {
            if cancel.load(Ordering::Acquire) {
                return Ok(TransferOutcome::Cancelled);
            }
            let chunk = chunk?;
            hasher.update(&chunk);
            writer.write_all(&chunk).await?;
            downloaded += chunk.len() as u64;
            if let Some(ref progress_cb) = progress {
                progress_cb(downloaded);
            }
        }
        writer.flush().await?;
        drop(writer);
        hasher.verify()?;
        publish_staged_file(&part_path, &final_path).await?;
        Ok::<TransferOutcome, GpapiError>(TransferOutcome::Done)
    }
    .await;

    if !matches!(transfer, Ok(TransferOutcome::Done)) {
        let _ = tokio::fs::remove_file(&part_path).await;
    }
    transfer
}

pub(crate) async fn download_package(
    client: &reqwest::Client,
    pkg_name: &str,
    info: DownloadInfo,
    options: DownloadOptions,
    dst_path: &Path,
    cb: Option<&DownloadCallback>,
) -> Result<(), GpapiError> {
    validate_path_segment(pkg_name)?;

    let Some(main_apk) = info.main_apk else {
        return Err(GpapiError::new(GpapiErrorKind::InvalidApp));
    };

    let mut queue = Vec::new();
    if options.include_additional_files {
        queue.extend(info.additional_files);
    }
    if options.split_if_available {
        queue.extend(info.splits);
    }
    if options.dex_metadata_if_available {
        if let Some(dm) = info.dex_metadata {
            queue.push(dm);
        }
    }
    queue.push(main_apk);

    let cookie_header = build_cookie_header(&info.auth_cookies)?;
    for file in &queue {
        validate_path_segment(&file.name)?;
        validate_download_url(&file.url, cookie_header.is_some())?;
    }

    let meta = tokio::fs::metadata(dst_path)
        .await
        .map_err(|_| GpapiError::new(GpapiErrorKind::DirectoryMissing))?;
    if !meta.is_dir() {
        return Err(GpapiError::new(GpapiErrorKind::DirectoryMissing));
    }

    let created_subdir = queue.len() > 1;
    let target_dir = if created_subdir {
        let sub = dst_path.join(pkg_name);
        match tokio::fs::create_dir(&sub).await {
            Ok(()) => sub,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(GpapiError::new(GpapiErrorKind::DirectoryExists));
            }
            Err(err) => return Err(GpapiError::from(err)),
        }
    } else {
        dst_path.to_path_buf()
    };

    let concurrency = options.max_concurrent.max(1);
    let cancel = AtomicBool::new(false);
    let results: Vec<Result<TransferOutcome, GpapiError>> = stream::iter(queue)
        .map(|file| {
            let target_dir = &target_dir;
            let cookie = cookie_header.as_ref();
            let cancel = &cancel;
            async move {
                let res = download_single_file(
                    client,
                    &file,
                    target_dir,
                    cookie,
                    options.verify_checksums,
                    cb,
                    cancel,
                )
                .await;
                if res.is_err() {
                    cancel.store(true, Ordering::Release);
                }
                res
            }
        })
        .buffer_unordered(concurrency)
        .collect()
        .await;

    let first_err = results.into_iter().find_map(Result::err);
    if let Some(err) = first_err {
        if created_subdir {
            if let Err(rm_err) = tokio::fs::remove_dir_all(&target_dir).await {
                if rm_err.kind() != io::ErrorKind::NotFound {
                    return Err(GpapiError::from(io::Error::new(
                        rm_err.kind(),
                        format!("{err}; failed to remove {}: {rm_err}", target_dir.display()),
                    )));
                }
            }
        }
        return Err(err);
    }

    Ok(())
}
