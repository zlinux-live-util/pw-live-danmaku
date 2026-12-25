//! Avatar image worker.
//!
//! Avatars are the only image URLs the IPC protocol carries (emote and gift tokens stay tokens in
//! the text fields). A worker thread fetches and decodes them with size limits, downscales to a
//! small square and pre-encodes a ratatui-image protocol for the two-column avatar cell. The main
//! thread never blocks on the network: until an image is ready, the TUI draws a coloured initial.

use std::collections::HashSet;
use std::io::Cursor;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use image::ImageReader;
use ratatui::layout::Size;
use ratatui_image::Resize;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::Protocol;

const MAX_AVATAR_BYTES: u64 = 2 * 1024 * 1024;
const AVATAR_PIXELS: u32 = 64;
const AVATAR_COLS: u16 = 2;
const AVATAR_ROWS: u16 = 1;
const REQUEST_QUEUE: usize = 64;

pub struct ImageWorker {
    request_tx: SyncSender<String>,
    result_rx: Receiver<(String, Result<Protocol, String>)>,
    requested: HashSet<String>,
    /// Shared with the worker so queued requests that scrolled out of the window can be skipped
    /// without spending the 6 s fetch timeout on them.
    active: Arc<Mutex<HashSet<String>>>,
}

impl ImageWorker {
    /// Spawns the fetcher/encoder thread. `picker` is cloned into it so image protocols are built
    /// off the UI thread.
    pub fn spawn(picker: Picker) -> Self {
        let (request_tx, request_rx) = mpsc::sync_channel::<String>(REQUEST_QUEUE);
        let (result_tx, result_rx) = mpsc::channel::<(String, Result<Protocol, String>)>();
        let active: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let worker_active = Arc::clone(&active);

        thread::spawn(move || {
            // ureq defaults to its Rustls provider even when only the native-tls feature is
            // compiled in, and panics on https if that provider is not enabled. Select NativeTls
            // explicitly so avatar fetching uses the system TLS stack like the rest of the project.
            let tls = ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .build();
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(6)))
                .tls_config(tls)
                .build()
                .into();
            while let Ok(url) = request_rx.recv() {
                let still_wanted = worker_active
                    .lock()
                    .map(|set| set.contains(&url))
                    .unwrap_or(false);
                if !still_wanted {
                    continue;
                }
                let result = fetch_avatar(&agent, &url)
                    .and_then(|image| {
                        let image = image.resize_to_fill(
                            AVATAR_PIXELS,
                            AVATAR_PIXELS,
                            image::imageops::FilterType::Lanczos3,
                        );
                        picker
                            .new_protocol(
                                image,
                                Size::new(AVATAR_COLS, AVATAR_ROWS),
                                Resize::Fit(None),
                            )
                            .map_err(|err| err.to_string())
                    });
                if result_tx.send((url, result)).is_err() {
                    break;
                }
            }
        });

        Self {
            request_tx,
            result_rx,
            requested: HashSet::new(),
            active,
        }
    }

    /// Queues a URL once. Returns false when the bounded queue is full and the URL should be
    /// retried later. Repeated avatars in a chat (especially masked names) share one fetch.
    pub fn request(&mut self, url: &str) -> bool {
        if url.is_empty() || self.requested.contains(url) {
            return true;
        }
        self.requested.insert(url.to_owned());
        if let Ok(mut active) = self.active.lock() {
            active.insert(url.to_owned());
        }
        match self.request_tx.try_send(url.to_owned()) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.forget(url);
                false
            }
            Err(TrySendError::Disconnected(_)) => {
                // Worker is gone; keep the URL marked so we do not spin requesting it.
                true
            }
        }
    }

    pub fn forget(&mut self, url: &str) {
        self.requested.remove(url);
        if let Ok(mut active) = self.active.lock() {
            active.remove(url);
        }
    }

    pub fn forget_all(&mut self) {
        self.requested.clear();
        if let Ok(mut active) = self.active.lock() {
            active.clear();
        }
    }

    pub fn try_recv(&self) -> Option<(String, Result<Protocol, String>)> {
        self.result_rx.try_recv().ok()
    }
}

fn fetch_avatar(agent: &ureq::Agent, url: &str) -> Result<image::DynamicImage, String> {
    // The feed can carry http:// avatar URLs (bilibili serves the same path over https); fetch the
    // secure origin, mirroring the main program's own upgrade.
    let url = match url.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_owned(),
    };
    let mut response = agent
        .get(&url)
        .header("User-Agent", "pw-live-danmaku-cli/0.1")
        .call()
        .map_err(|err| err.to_string())?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_AVATAR_BYTES)
        .read_to_vec()
        .map_err(|err| err.to_string())?;

    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| err.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(|err| err.to_string())
}
