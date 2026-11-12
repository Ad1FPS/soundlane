//! Background application-icon extraction with an in-memory memo.
//!
//! The UI thread never extracts icons. It submits `(exe_name, exe_path)`
//! requests, and a worker thread owns the [`IconCache`] and calls
//! [`IconCache::get_or_extract`] with its own COM apartment. Results are polled
//! from the UI thread and the cached PNG is decoded into a Slint image there.

use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

use mixer_platform::decode_png;
use mixer_platform::find_packaged_app_icon;
use mixer_platform::find_shortcut_icon_candidates;
use mixer_platform::icons::{default_icon_dir, IconCache};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// Requested icon edge length in pixels.
const ICON_SIZE: u32 = 32;

struct Request {
    key: String,
    name: String,
    path: PathBuf,
}

struct IconResult {
    key: String,
    path: PathBuf,
    png_path: Option<PathBuf>,
}

/// Extracts and caches application icons without blocking the UI thread.
pub struct IconService {
    cache_dir: Option<PathBuf>,
    sender: Option<Sender<Request>>,
    results: Arc<Mutex<Vec<IconResult>>>,
    /// Requests submitted to the worker, so duplicate requests are dropped.
    requested: RefCell<HashMap<String, PathBuf>>,
    /// Finished extraction results: the source path and the cached PNG.
    resolved: RefCell<HashMap<String, (PathBuf, Option<PathBuf>)>>,
    /// Decoded Slint images, keyed by lowercase exe name.
    images: RefCell<HashMap<String, Option<Image>>>,
}

impl IconService {
    /// Creates the service and starts its worker thread, if an icon directory
    /// is available.
    ///
    /// `%APPDATA%` is preferred. If it cannot be created (for example under a
    /// restricted sandbox), the per-user temporary directory is used instead.
    pub fn new() -> Self {
        let cache_dir = writable_icon_dir();
        let results = Arc::new(Mutex::new(Vec::new()));
        let sender = cache_dir
            .as_ref()
            .and_then(|dir| spawn_worker(dir.clone(), results.clone()));
        Self {
            cache_dir,
            sender,
            results,
            requested: RefCell::new(HashMap::new()),
            resolved: RefCell::new(HashMap::new()),
            images: RefCell::new(HashMap::new()),
        }
    }

    /// Queues an extraction unless the executable and path are already known.
    ///
    /// Safe to call repeatedly: the same `(name, path)` pair is requested at
    /// most once per service lifetime. An empty path is allowed, because the
    /// worker can still fall back to a matching Start Menu shortcut icon. A
    /// later non-empty path replaces an earlier empty request, so a path found
    /// after startup still refreshes the badge.
    pub fn request(&self, exe_name: &str, exe_path: &str) {
        let key = icon_key(exe_name);
        if key.is_empty() {
            return;
        }
        let path = PathBuf::from(exe_path.trim());

        if let Some((resolved_path, _)) = self.resolved.borrow().get(&key) {
            if resolved_path == &path
                || (path.as_os_str().is_empty() && !resolved_path.as_os_str().is_empty())
            {
                return;
            }
        }
        if let Some(requested_path) = self.requested.borrow().get(&key) {
            if requested_path == &path
                || (path.as_os_str().is_empty() && !requested_path.as_os_str().is_empty())
            {
                return;
            }
        }

        self.images.borrow_mut().remove(&key);
        self.requested
            .borrow_mut()
            .insert(key.clone(), path.clone());
        let sent = self.sender.as_ref().is_some_and(|sender| {
            sender
                .send(Request {
                    key: key.clone(),
                    name: exe_name.trim().to_string(),
                    path,
                })
                .is_ok()
        });
        if !sent {
            // Allow a later attempt, for example if the worker thread failed.
            self.requested.borrow_mut().remove(&key);
        }
    }

    /// Collects finished extraction results. Returns whether anything changed.
    pub fn poll(&self) -> bool {
        let results = {
            let mut queued = self
                .results
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *queued)
        };
        if results.is_empty() {
            return false;
        }

        let mut requested = self.requested.borrow_mut();
        let mut resolved = self.resolved.borrow_mut();
        let mut images = self.images.borrow_mut();
        for result in results {
            // Do not clear a newer request that was queued while this result
            // was in flight.
            if requested.get(&result.key) == Some(&result.path) {
                requested.remove(&result.key);
            }
            images.remove(&result.key);
            resolved.insert(result.key, (result.path, result.png_path));
        }
        true
    }

    /// Returns the decoded icon for `exe_name`, loading it on first use.
    ///
    /// Must be called on the UI thread. The result is memoised, including
    /// failures, so a missing icon is not retried for every row repaint.
    pub fn image(&self, exe_name: &str) -> Option<Image> {
        let key = icon_key(exe_name);
        if let Some(cached) = self.images.borrow().get(&key) {
            return cached.clone();
        }
        let png_path = self
            .resolved
            .borrow()
            .get(&key)
            .and_then(|(_, png_path)| png_path.clone());
        let image = png_path.as_deref().and_then(load_rgba_image);
        self.images.borrow_mut().insert(key, image.clone());
        image
    }

    /// Extracts an icon synchronously, for screenshot rendering only.
    ///
    /// `IconCache::extract_icon` initializes COM itself when needed, so this is
    /// safe on the UI thread in the offscreen screenshot mode.
    pub fn preload_blocking(&self, exe_name: &str, exe_path: &str) {
        let key = icon_key(exe_name);
        let path = exe_path.trim();
        if key.is_empty() || path.is_empty() {
            return;
        }
        let path = PathBuf::from(path);
        if let Some((resolved_path, _)) = self.resolved.borrow().get(&key) {
            if resolved_path == &path {
                return;
            }
        }
        let Some(dir) = self.cache_dir.as_ref() else {
            return;
        };
        let png_path = IconCache::new(dir).get_or_extract(Path::new(&path), ICON_SIZE);
        self.requested
            .borrow_mut()
            .insert(key.clone(), path.clone());
        self.images.borrow_mut().remove(&key);
        self.resolved.borrow_mut().insert(key, (path, png_path));
    }
}

impl Default for IconService {
    fn default() -> Self {
        Self::new()
    }
}

/// Returns the preferred icon cache directory, falling back to the temporary
/// directory when `%APPDATA%` cannot be created.
fn writable_icon_dir() -> Option<PathBuf> {
    mixer_platform::icons::migrate_legacy_icon_cache();
    if let Some(dir) = default_icon_dir() {
        if std::fs::create_dir_all(&dir).is_ok() {
            return Some(dir);
        }
    }
    let fallback = std::env::temp_dir().join("Soundlane").join("icons");
    std::fs::create_dir_all(&fallback).ok()?;
    Some(fallback)
}

/// Lowercases and trims an executable name for use as a memo key.
fn icon_key(exe_name: &str) -> String {
    exe_name.trim().to_lowercase()
}

/// Decodes a cached icon PNG into a straight-alpha Slint image.
///
/// The `slint` image-loading feature pulls in a large decoder dependency and is
/// unavailable in this offline build, so the already-present `png`/platform
/// decoder is used instead.
fn load_rgba_image(path: &Path) -> Option<Image> {
    let bytes = std::fs::read(path).ok()?;
    let decoded = decode_png(&bytes)?;
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(decoded.width, decoded.height);
    let target = buffer.make_mut_bytes();
    if target.len() != decoded.rgba.len() {
        return None;
    }
    target.copy_from_slice(&decoded.rgba);
    Some(Image::from_rgba8(buffer))
}

/// Extracts an executable's icon, falling back to a matching Start Menu
/// shortcut and then to a packaged-app manifest logo or shell image.
fn extract_icon_with_fallback(cache: &IconCache, request: &Request) -> Option<PathBuf> {
    let primary = if request.path.as_os_str().is_empty() {
        None
    } else {
        cache.get_or_extract(&request.path, ICON_SIZE)
    };
    if primary.is_some() {
        return primary;
    }

    let shortcut = find_shortcut_icon_candidates(&request.name)
        .into_iter()
        .find_map(|candidate| {
            if candidate == request.path {
                return None;
            }
            let png_path = cache.get_or_extract(&candidate, ICON_SIZE);
            if png_path.is_some() {
                crate::log_info!(
                    "icon for {} fell back to shortcut source {}",
                    request.key,
                    candidate.display()
                );
            }
            png_path
        });
    if shortcut.is_some() {
        return shortcut;
    }

    // Packaged apps such as Emby have an unreadable WindowsApps executable and
    // may have no shortcut at all. Their manifest logo (or the shell's image
    // for the AppUserModelID) is the last source.
    let source = find_packaged_app_icon(&request.name)?;
    let png_path = cache.store_image(&source.cache_identity, &source.image, ICON_SIZE);
    if png_path.is_some() {
        crate::log_info!(
            "icon for {} fell back to packaged-app source {} ({:?})",
            request.key,
            source.source,
            source.route
        );
    }
    png_path
}

/// Starts the extraction worker. Returns the request sender on success.
fn spawn_worker(dir: PathBuf, results: Arc<Mutex<Vec<IconResult>>>) -> Option<Sender<Request>> {
    let (sender, receiver) = mpsc::channel::<Request>();
    let spawned = std::thread::Builder::new()
        .name("mixer-icon-worker".to_string())
        .spawn(move || {
            // Icon extraction and shortcut resolution initialize COM with an
            // STA themselves, so this worker deliberately leaves COM alone.
            let cache = IconCache::new(dir);
            while let Ok(request) = receiver.recv() {
                // One broken executable must not stop icon extraction for all
                // the others, so each request is isolated.
                let extracted = catch_unwind(AssertUnwindSafe(|| {
                    extract_icon_with_fallback(&cache, &request)
                }));
                let png_path = match extracted {
                    Ok(png_path) => png_path,
                    Err(_) => {
                        crate::log_error!(
                            "icon worker caught a panic while extracting {}",
                            request.key
                        );
                        None
                    }
                };
                if png_path.is_none() {
                    crate::log_info!(
                        "icon extraction failed once for {} ({})",
                        request.key,
                        if request.path.as_os_str().is_empty() {
                            "no executable path".to_string()
                        } else {
                            request.path.display().to_string()
                        }
                    );
                }
                let mut queued = results
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                queued.push(IconResult {
                    key: request.key,
                    path: request.path,
                    png_path,
                });
            }
        });
    match spawned {
        Ok(_) => Some(sender),
        Err(error) => {
            crate::log_error!("failed to start the icon worker: {error}");
            None
        }
    }
}
