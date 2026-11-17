//! Async image loading: worker threads download + decode, results come back
//! to the GTK main loop as ready `gdk::Texture`s. In-memory cache only.
//!
//! - One shared HTTP agent, so CDN connections (and TLS sessions) are reused.
//! - Concurrent requests for the same image share one download.
//! - The cache is bounded by decoded size and evicts least-recently-used.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

use futures_channel::oneshot;
use gtk::prelude::*;
use gtk::{gdk, glib};

type Job = (String, u32, oneshot::Sender<Option<gdk::Texture>>);

static QUEUE: OnceLock<async_channel::Sender<Job>> = OnceLock::new();
static AGENT: OnceLock<ureq::Agent> = OnceLock::new();

const WORKERS: usize = 6;
/// Decoded bytes kept in memory (RGBA).
const CACHE_BYTES: usize = 192 << 20;
/// Largest image download.
const IMAGE_LIMIT: u64 = 40 << 20;
/// Largest file download (saved videos).
const FILE_LIMIT: u64 = 2 << 30;

struct Cache {
    map: HashMap<String, (gdk::Texture, usize, u64)>, // texture, bytes, last use
    bytes: usize,
    clock: u64,
}

impl Cache {
    fn get(&mut self, key: &str) -> Option<gdk::Texture> {
        self.clock += 1;
        let clock = self.clock;
        self.map.get_mut(key).map(|e| {
            e.2 = clock;
            e.0.clone()
        })
    }

    fn insert(&mut self, key: String, tex: gdk::Texture) {
        let size = (tex.width().max(0) as usize) * (tex.height().max(0) as usize) * 4;
        self.clock += 1;
        if let Some(old) = self.map.insert(key, (tex, size, self.clock)) {
            self.bytes -= old.1;
        }
        self.bytes += size;
        while self.bytes > CACHE_BYTES && self.map.len() > 1 {
            let Some(oldest) = self.map.iter().min_by_key(|(_, e)| e.2).map(|(k, _)| k.clone()) else { break };
            if let Some(e) = self.map.remove(&oldest) {
                self.bytes -= e.1;
            }
        }
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache { map: HashMap::new(), bytes: 0, clock: 0 });
    /// Downloads in flight: everyone else waiting for the same key.
    static INFLIGHT: RefCell<HashMap<String, Vec<oneshot::Sender<Option<gdk::Texture>>>>> = RefCell::new(HashMap::new());
}

fn cache_key(url: &str, max_dim: u32) -> String {
    format!("{}#{max_dim}", url.split('?').next().unwrap_or(url))
}

fn agent() -> &'static ureq::Agent {
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .timeout_recv_body(Some(Duration::from_secs(120)))
            .build()
            .into()
    })
}

fn fetch(url: &str, limit: u64) -> Option<Vec<u8>> {
    let h = crate::player::headers();
    let mut req = agent().get(url).header("Referer", "https://www.tiktok.com/");
    if !h.user_agent.is_empty() {
        req = req.header("User-Agent", &h.user_agent);
    }
    if !h.cookie.is_empty() && url.contains("tiktok") {
        req = req.header("Cookie", &h.cookie);
    }
    let resp = req.call().ok()?;
    let mut buf = Vec::new();
    resp.into_body().into_reader().take(limit).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// Download a file (e.g. a video to save) with the session's CDN headers.
pub fn fetch_bytes(url: &str) -> Option<Vec<u8>> {
    fetch(url, FILE_LIMIT)
}

fn decode(bytes: &[u8], max_dim: u32) -> Option<gdk::Texture> {
    let mut img = image::load_from_memory(bytes).ok()?;
    if max_dim > 0 && (img.width() > max_dim || img.height() > max_dim) {
        img = img.resize(max_dim, max_dim, image::imageops::FilterType::Triangle);
    }
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width() as i32, rgba.height() as i32);
    let bytes = glib::Bytes::from_owned(rgba.into_raw());
    Some(gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::R8g8b8a8, &bytes, (w * 4) as usize).upcast())
}

fn queue() -> &'static async_channel::Sender<Job> {
    QUEUE.get_or_init(|| {
        let (tx, rx) = async_channel::unbounded::<Job>();
        for _ in 0..WORKERS {
            let rx = rx.clone();
            std::thread::spawn(move || {
                while let Ok((url, max_dim, reply)) = rx.recv_blocking() {
                    if reply.is_canceled() {
                        continue;
                    }
                    let tex = fetch(&url, IMAGE_LIMIT).and_then(|b| decode(&b, max_dim));
                    let _ = reply.send(tex);
                }
            });
        }
        tx
    })
}

/// Load `url` as a texture, downscaled so neither side exceeds `max_dim`
/// (0 = original size).
pub async fn load(url: &str, max_dim: u32) -> Option<gdk::Texture> {
    if url.is_empty() {
        return None;
    }
    let key = cache_key(url, max_dim);
    if let Some(t) = CACHE.with(|c| c.borrow_mut().get(&key)) {
        return Some(t);
    }
    // Already downloading: wait for that one.
    let (tx, rx) = oneshot::channel();
    let first = INFLIGHT.with(|m| {
        let mut m = m.borrow_mut();
        match m.get_mut(&key) {
            Some(waiters) => {
                waiters.push(tx);
                None
            }
            None => {
                m.insert(key.clone(), Vec::new());
                Some(tx)
            }
        }
    });
    let Some(tx) = first else {
        return rx.await.ok().flatten();
    };
    let tex = match queue().send((url.to_string(), max_dim, tx)).await {
        Ok(()) => rx.await.ok().flatten(),
        Err(_) => None,
    };
    if let Some(t) = &tex {
        CACHE.with(|c| c.borrow_mut().insert(key.clone(), t.clone()));
    }
    let waiters = INFLIGHT.with(|m| m.borrow_mut().remove(&key)).unwrap_or_default();
    for w in waiters {
        let _ = w.send(tex.clone());
    }
    tex
}

/// Fill a `gtk::Picture` once the image arrives (no-op if the widget is gone).
pub fn into_picture(pic: &gtk::Picture, url: &str, max_dim: u32) {
    let weak = pic.downgrade();
    let url = url.to_string();
    glib::spawn_future_local(async move {
        if let Some(tex) = load(&url, max_dim).await {
            if let Some(p) = weak.upgrade() {
                p.set_paintable(Some(&tex));
            }
        }
    });
}

/// A round avatar widget of `size` px that fills in asynchronously.
pub fn avatar(url: &str, size: i32, name: &str) -> adw::Avatar {
    let av = adw::Avatar::new(size, Some(name), true);
    let weak = av.downgrade();
    let url = url.to_string();
    glib::spawn_future_local(async move {
        if let Some(tex) = load(&url, (size * 2).max(96) as u32).await {
            if let Some(a) = weak.upgrade() {
                a.set_custom_image(Some(&tex));
            }
        }
    });
    av
}
