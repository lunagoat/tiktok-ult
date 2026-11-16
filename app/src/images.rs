//! Async image loading: worker threads download + decode, results come back
//! to the GTK main loop as ready `gdk::Texture`s. In-memory cache only.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::sync::OnceLock;

use futures_channel::oneshot;
use gtk::prelude::*;
use gtk::{gdk, glib};

type Job = (String, u32, oneshot::Sender<Option<gdk::Texture>>);

static QUEUE: OnceLock<async_channel::Sender<Job>> = OnceLock::new();

thread_local! {
    static CACHE: RefCell<HashMap<String, gdk::Texture>> = RefCell::new(HashMap::new());
}

const WORKERS: usize = 6;
const CACHE_MAX: usize = 400;

fn cache_key(url: &str, max_dim: u32) -> String {
    format!("{}#{max_dim}", url.split('?').next().unwrap_or(url))
}

pub fn fetch_bytes(url: &str) -> Option<Vec<u8>> {
    let h = crate::player::headers();
    let mut req = ureq::get(url).header("Referer", "https://www.tiktok.com/");
    if !h.user_agent.is_empty() {
        req = req.header("User-Agent", &h.user_agent);
    }
    if !h.cookie.is_empty() && url.contains("tiktok") {
        req = req.header("Cookie", &h.cookie);
    }
    let resp = req.call().ok()?;
    let mut buf = Vec::new();
    resp.into_body().into_reader().take(40 << 20).read_to_end(&mut buf).ok()?;
    Some(buf)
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
                    let tex = fetch_bytes(&url).and_then(|b| decode(&b, max_dim));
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
    if let Some(t) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Some(t);
    }
    let (tx, rx) = oneshot::channel();
    queue().send((url.to_string(), max_dim, tx)).await.ok()?;
    let tex = rx.await.ok()??;
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= CACHE_MAX {
            c.clear();
        }
        c.insert(key, tex.clone());
    });
    Some(tex)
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
