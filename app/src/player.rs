//! GStreamer playbin wrapper rendering into a `gdk::Paintable`
//! (gtk4paintablesink, zero-copy GL when available).
//!
//! State changes, seeks and audio-device calls can block for a long time
//! (network stalls, PulseAudio/PipeWire hiccups). They run in order on a
//! per-player worker thread so the GTK main loop never waits on them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};

use gst::prelude::*;
use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::bridge::MediaHeaders;

static HEADERS: OnceLock<Mutex<MediaHeaders>> = OnceLock::new();

pub fn set_headers(h: MediaHeaders) {
    *HEADERS.get_or_init(Default::default).lock().unwrap() = h;
}

pub fn headers() -> MediaHeaders {
    HEADERS.get_or_init(Default::default).lock().unwrap().clone()
}

pub fn init() {
    gst::init().expect("gstreamer init");
    gstgtk4::plugin_register_static().expect("gtk4paintablesink");
}

type Callback = Rc<dyn Fn()>;
type ErrorCallback = Rc<dyn Fn(&str)>;
type AudioCallback = Rc<dyn Fn(f64, bool)>;
type Job = Box<dyn FnOnce() + Send>;

/// Runs jobs one at a time, in submission order. Exits once the sender drops.
fn spawn_worker() -> mpsc::Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name("ttu-player".into())
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                job();
            }
        })
        .expect("player worker thread");
    tx
}

fn kill_child(mut c: std::process::Child) {
    let _ = c.kill();
    let _ = c.wait();
}

struct Inner {
    jobs: mpsc::Sender<Job>,
    /// Bumped on the main thread for every (re)load; the worker copies it to
    /// `gen_applied` once the old pipeline is torn down. Bus messages that
    /// arrive in between belong to the old media and are ignored.
    gen_wanted: Cell<u64>,
    gen_applied: Arc<AtomicU64>,
    playbin: gst::Element,
    audio_sink: gst::Element,
    audio_enabled: Cell<bool>,
    has_video: bool,
    on_audio_changed: RefCell<Option<AudioCallback>>,
    paintable: Option<gdk::Paintable>,
    urls: RefCell<Vec<String>>,
    url_idx: Cell<usize>,
    want_playing: Cell<bool>,
    looping: Cell<bool>,
    rate: Cell<f64>,
    rate_pending: Arc<AtomicBool>,
    live: Cell<bool>,
    started: Cell<bool>,
    buffering: Cell<bool>,
    on_first_frame: RefCell<Option<Callback>>,
    on_error: RefCell<Option<ErrorCallback>>,
    on_eos: RefCell<Option<Callback>>,
    watch: RefCell<Option<gst::bus::BusWatchGuard>>,
    /// ffmpeg remuxer feeding a LIVE stream (see `load_live`).
    remux: RefCell<Option<std::process::Child>>,
}

#[derive(Clone)]
pub struct Player(Rc<Inner>);

impl Player {
    /// `video == false` builds an audio-only player (slideshow music).
    pub fn new(video: bool) -> Player {
        let playbin = gst::ElementFactory::make("playbin3")
            .build()
            .or_else(|_| gst::ElementFactory::make("playbin").build())
            .expect("playbin");

        let audio_sink = gst::ElementFactory::make("pulsesink")
            .property("client-name", "TikTok Ult")
            .property("stream-properties", gst::Structure::builder("props")
                .field("application.name", "TikTok Ult")
                .field("application.id", "tiktok-ult")
                .field("media.role", "video")
                .build())
            .build()
            .or_else(|_| gst::ElementFactory::make("autoaudiosink").build())
            .expect("audio sink");
        playbin.set_property("audio-sink", &audio_sink);
        // Keep the filter installed at 1x too, avoiding pipeline rebuilds during
        // a hold. scaletempo passes normal-rate audio through unchanged.
        if let Ok(tempo) = gst::ElementFactory::make("scaletempo").build() {
            playbin.set_property("audio-filter", &tempo);
        } else {
            tlog!("player: scaletempo unavailable; speed changes may alter pitch");
        }

        // Notifications may arrive on PulseAudio's thread. Post to the bus;
        // the local bus watch below owns all access to GTK/Rc state.
        for property in ["volume", "mute"] {
            playbin.connect_notify(Some(property), |pb, _| {
                let _ = pb.post_message(gst::message::Application::builder(
                    gst::Structure::new_empty("ttu-audio-changed"),
                ).build());
            });
        }

        let mut paintable = None;
        if video {
            let gtksink = gst::ElementFactory::make("gtk4paintablesink").build().expect("gtk4paintablesink");
            let p = gtksink.property::<gdk::Paintable>("paintable");
            let sink: gst::Element = if p.property::<Option<gdk::GLContext>>("gl-context").is_some() {
                gst::ElementFactory::make("glsinkbin")
                    .property("sink", &gtksink)
                    .build()
                    .unwrap_or(gtksink)
            } else {
                gtksink
            };
            playbin.set_property("video-sink", &sink);
            paintable = Some(p);
        } else {
            let fake = gst::ElementFactory::make("fakesink").build().expect("fakesink");
            playbin.set_property("video-sink", &fake);
        }

        // Session headers for the CDN (it 403s without the chain-token cookie).
        playbin.connect("source-setup", false, |args| {
            let src = args[1].get::<gst::Element>().ok()?;
            let h = headers();
            if src.find_property("user-agent").is_some() && !h.user_agent.is_empty() {
                src.set_property("user-agent", &h.user_agent);
            }
            if src.find_property("extra-headers").is_some() {
                let mut b = gst::Structure::builder("headers").field("Referer", "https://www.tiktok.com/");
                if !h.cookie.is_empty() {
                    b = b.field("Cookie", &h.cookie);
                }
                src.set_property("extra-headers", b.build());
            }
            if src.find_property("keep-alive").is_some() {
                src.set_property("keep-alive", true);
            }
            None
        });

        if std::env::var_os("TTU_DEBUG").is_some() {
            playbin.connect("element-setup", false, |args| {
                if let Ok(e) = args[1].get::<gst::Element>() {
                    if let Some(f) = e.factory() {
                        if f.has_type(gst::ElementFactoryType::DECODER) {
                            eprintln!("[player] decoder: {}", f.name());
                        }
                    }
                }
                None
            });
        }

        let inner = Rc::new(Inner {
            jobs: spawn_worker(),
            gen_wanted: Cell::new(0),
            gen_applied: Arc::new(AtomicU64::new(0)),
            playbin,
            audio_sink,
            audio_enabled: Cell::new(true),
            has_video: video,
            on_audio_changed: RefCell::new(None),
            paintable,
            urls: RefCell::new(Vec::new()),
            url_idx: Cell::new(0),
            want_playing: Cell::new(false),
            looping: Cell::new(true),
            rate: Cell::new(1.0),
            rate_pending: Arc::new(AtomicBool::new(false)),
            live: Cell::new(false),
            started: Cell::new(false),
            buffering: Cell::new(false),
            on_first_frame: RefCell::new(None),
            on_error: RefCell::new(None),
            on_eos: RefCell::new(None),
            watch: RefCell::new(None),
            remux: RefCell::new(None),
        });

        if let Some(p) = &inner.paintable {
            let weak = Rc::downgrade(&inner);
            p.connect_invalidate_contents(move |_| {
                if let Some(i) = weak.upgrade() {
                    if !i.started.replace(true) {
                        let callback = i.on_first_frame.borrow().clone();
                        if let Some(cb) = callback {
                            cb();
                        }
                    }
                }
            });
        }

        let bus = inner.playbin.bus().expect("bus");
        let weak = Rc::downgrade(&inner);
        let guard = bus
            .add_watch_local(move |_, msg| {
                let Some(i) = weak.upgrade() else { return glib::ControlFlow::Break };
                Player(i).on_message(msg);
                glib::ControlFlow::Continue
            })
            .expect("bus watch");
        *inner.watch.borrow_mut() = Some(guard);
        Player(inner)
    }

    fn on_message(&self, msg: &gst::Message) {
        use gst::MessageView;
        if !self.has_media() {
            return;
        }
        let i = &self.0;
        let stale = i.gen_applied.load(Ordering::Acquire) != i.gen_wanted.get();
        if stale && !matches!(msg.view(), MessageView::Application(_)) {
            return;
        }
        match msg.view() {
            MessageView::Application(a) if a.structure().is_some_and(|s| s.name() == "ttu-audio-changed") => {
                if i.audio_enabled.get() {
                    let callback = i.on_audio_changed.borrow().clone();
                    if let Some(cb) = callback {
                        let (volume, muted) = self.audio_settings();
                        cb(volume, muted);
                    }
                }
            }
            MessageView::AsyncDone(_) if i.rate_pending.load(Ordering::Acquire) && !i.live.get() => {
                // A newly loaded URI cannot accept a rate seek until preroll.
                self.seek(self.position());
            }
            MessageView::Eos(_) => {
                if i.looping.get() && !i.live.get() {
                    self.seek(0.0);
                }
                let callback = i.on_eos.borrow().clone();
                if let Some(cb) = callback {
                    cb();
                }
            }
            MessageView::Error(e) => {
                let text = e.error().to_string();
                // Try the next CDN URL before giving up.
                let next = i.url_idx.get() + 1;
                let url = i.urls.borrow().get(next).cloned();
                if let Some(url) = url {
                    i.url_idx.set(next);
                    i.buffering.set(false);
                    i.rate_pending.store(i.rate.get() != 1.0, Ordering::Release);
                    self.replace_media(Some(url), None, true);
                } else {
                    let callback = i.on_error.borrow().clone();
                    if let Some(cb) = callback {
                        tlog!("player: error, no more URLs: {text}");
                        cb(&text);
                    }
                }
            }
            MessageView::Buffering(b) => {
                if i.live.get() || (!i.has_video && !i.audio_enabled.get()) {
                    return;
                }
                i.buffering.set(b.percent() < 100);
                self.apply_state();
            }
            _ => {}
        }
    }

    /// Queue `f` on the worker thread (runs after everything queued before it).
    fn run(&self, f: impl FnOnce(&gst::Element) + Send + 'static) {
        let pb = self.0.playbin.clone();
        let _ = self.0.jobs.send(Box::new(move || f(&pb)));
    }

    fn target_state(&self) -> gst::State {
        // An audio-only slideshow has no video to preroll. With every stream
        // disabled, demuxers can report not-linked; defer it until activation.
        if !self.0.has_video && !self.0.audio_enabled.get() {
            gst::State::Null
        } else if self.0.want_playing.get() && !self.0.buffering.get() {
            gst::State::Playing
        } else {
            gst::State::Paused
        }
    }

    fn apply_state(&self) {
        let st = self.target_state();
        self.run(move |pb| {
            let _ = pb.set_state(st);
        });
    }

    /// Tear the pipeline down, then (on the worker) reap the old remuxer, set
    /// the new URI and optionally start it. The old ffmpeg must outlive the
    /// pipeline reading its pipe, or fdsrc could read a reused descriptor.
    fn replace_media(&self, uri: Option<String>, old: Option<std::process::Child>, start: bool) {
        let i = &self.0;
        let gen = i.gen_wanted.get() + 1;
        i.gen_wanted.set(gen);
        let applied = i.gen_applied.clone();
        let st = start.then(|| self.target_state());
        self.run(move |pb| {
            let _ = pb.set_state(gst::State::Null);
            if let Some(c) = old {
                kill_child(c);
            }
            if let Some(u) = uri {
                pb.set_property("uri", &u);
            }
            applied.store(gen, Ordering::Release);
            if let Some(st) = st {
                let _ = pb.set_state(st);
            }
        });
    }

    pub fn paintable(&self) -> Option<gdk::Paintable> {
        self.0.paintable.clone()
    }

    /// Load candidate URLs (tried in order on error) and preroll paused.
    pub fn load(&self, urls: Vec<String>) {
        let i = &self.0;
        i.live.set(false);
        i.rate_pending.store(i.rate.get() != 1.0, Ordering::Release);
        i.started.set(false);
        i.buffering.set(false);
        i.url_idx.set(0);
        let first = urls.first().cloned();
        let start = first.is_some();
        *i.urls.borrow_mut() = urls;
        let old = i.remux.borrow_mut().take();
        self.replace_media(first, old, start);
    }

    /// Play a LIVE stream. TikTok serves HEVC inside FLV, which GStreamer's
    /// FLV demuxer rejects, so ffmpeg remuxes it (no re-encode) into Matroska
    /// on a pipe that playbin reads.
    pub fn load_live(&self, url: &str) -> Result<(), String> {
        use std::os::fd::AsRawFd;
        use std::process::{Command, Stdio};
        let i = &self.0;
        let old = i.remux.borrow_mut().take();
        i.started.set(false);
        i.buffering.set(false);
        i.url_idx.set(0);
        i.live.set(true);
        i.urls.borrow_mut().clear();
        let h = headers();
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-hide_banner", "-loglevel", "error", "-fflags", "nobuffer"]);
        if !h.user_agent.is_empty() {
            cmd.args(["-user_agent", &h.user_agent]);
        }
        cmd.args(["-referer", "https://www.tiktok.com/", "-i", url, "-c", "copy", "-f", "matroska", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.replace_media(None, old, false);
                return Err(format!("ffmpeg is needed for LIVE: {e}"));
            }
        };
        let Some(fd) = child.stdout.as_ref().map(|o| o.as_raw_fd()) else {
            self.replace_media(None, old, false);
            kill_child(child);
            return Err("no ffmpeg pipe".into());
        };
        *i.remux.borrow_mut() = Some(child);
        let uri = format!("fd://{fd}");
        *i.urls.borrow_mut() = vec![uri.clone()];
        self.replace_media(Some(uri), old, true);
        Ok(())
    }

    pub fn has_media(&self) -> bool {
        !self.0.urls.borrow().is_empty()
    }

    pub fn set_live(&self, live: bool) {
        self.0.live.set(live);
    }

    pub fn set_looping(&self, l: bool) {
        self.0.looping.set(l);
    }

    pub fn play(&self) {
        self.0.want_playing.set(true);
        if self.has_media() {
            self.apply_state();
        }
    }

    pub fn pause(&self) {
        self.0.want_playing.set(false);
        if self.has_media() {
            self.apply_state();
        }
    }

    pub fn is_playing(&self) -> bool {
        self.0.want_playing.get()
    }

    pub fn restart(&self) {
        self.seek(0.0);
    }

    pub fn set_muted(&self, m: bool) {
        self.run(move |pb| pb.set_property("mute", m));
    }

    pub fn set_volume(&self, v: f64) {
        if v.is_finite() {
            let v = v.clamp(0.0, 10.0);
            self.run(move |pb| pb.set_property("volume", v));
        }
    }

    pub fn audio_settings(&self) -> (f64, bool) {
        (self.0.playbin.property("volume"), self.0.playbin.property("mute"))
    }

    pub fn on_audio_changed(&self, f: impl Fn(f64, bool) + 'static) {
        *self.0.on_audio_changed.borrow_mut() = Some(Rc::new(f));
    }

    /// Keep video decoded/prerolled, but release the inactive audio device.
    /// Muting alone still leaves a stream in the system mixer.
    pub fn set_audio_enabled(&self, enabled: bool) {
        let i = &self.0;
        if i.audio_enabled.replace(enabled) == enabled {
            return;
        }
        let sink = i.audio_sink.clone();
        let has_video = i.has_video;
        self.run(move |pb| {
            if !enabled {
                // Close the device before anything queued after this runs.
                sink.set_locked_state(true);
                let _ = sink.set_state(gst::State::Null);
            } else {
                sink.set_locked_state(false);
            }
            if !has_video {
                if !enabled {
                    let _ = pb.set_state(gst::State::Null);
                }
                return;
            }
            let flags = pb.property_value("flags");
            let class = glib::FlagsClass::with_type(flags.type_()).expect("play flags");
            let flags = if enabled {
                class.set_by_nick(flags, "audio")
            } else {
                class.unset_by_nick(flags, "audio")
            }.expect("audio flag");
            pb.set_property_from_value("flags", &flags);
        });
    }

    pub fn set_rate(&self, rate: f64) {
        if !rate.is_finite() || rate <= 0.0 || self.0.live.get() {
            return;
        }
        if self.0.rate.replace(rate) == rate && !self.0.rate_pending.load(Ordering::Acquire) {
            return;
        }
        self.0.rate_pending.store(true, Ordering::Release);
        self.seek(self.position());
    }

    /// Seconds.
    pub fn position(&self) -> f64 {
        self.0
            .playbin
            .query_position::<gst::ClockTime>()
            .map(|t| t.nseconds() as f64 / 1e9)
            .unwrap_or(0.0)
    }

    /// Seconds (0 while unknown).
    pub fn duration(&self) -> f64 {
        self.0
            .playbin
            .query_duration::<gst::ClockTime>()
            .map(|t| t.nseconds() as f64 / 1e9)
            .unwrap_or(0.0)
    }

    pub fn seek(&self, secs: f64) {
        if !secs.is_finite() {
            return;
        }
        let nanos = ((secs.max(0.0) * 1e9) as u64).min(u64::MAX - 1);
        let t = gst::ClockTime::from_nseconds(nanos);
        if self.0.live.get() { return; }
        let rate = self.0.rate.get();
        let flag = self.0.rate_pending.clone();
        self.run(move |pb| {
            // Clear before sending: the flushing seek itself produces AsyncDone.
            let pending = flag.swap(false, Ordering::AcqRel);
            if let Err(e) = pb.seek(
                rate,
                gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                gst::SeekType::Set, t,
                gst::SeekType::None, gst::ClockTime::NONE,
            ) {
                if pending {
                    flag.store(true, Ordering::Release);
                }
                tlog!("player: seek deferred/failed: {e}");
            }
        });
    }

    pub fn on_first_frame(&self, f: impl Fn() + 'static) {
        *self.0.on_first_frame.borrow_mut() = Some(Rc::new(f));
    }

    pub fn on_error(&self, f: impl Fn(&str) + 'static) {
        *self.0.on_error.borrow_mut() = Some(Rc::new(f));
    }

    pub fn on_eos(&self, f: impl Fn() + 'static) {
        *self.0.on_eos.borrow_mut() = Some(Rc::new(f));
    }

    /// Stop and release pipeline resources. The player is unusable afterwards
    /// until `load` is called again.
    pub fn stop(&self) {
        self.0.want_playing.set(false);
        self.0.urls.borrow_mut().clear();
        let old = self.0.remux.borrow_mut().take();
        self.replace_media(None, old, false);
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Finish on the worker; it exits once `jobs` drops after this.
        let pb = self.playbin.clone();
        let old = self.remux.borrow_mut().take();
        let _ = self.jobs.send(Box::new(move || {
            let _ = pb.set_state(gst::State::Null);
            if let Some(c) = old {
                kill_child(c);
            }
        }));
    }
}

#[cfg(test)]
mod speed_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn pump_until(context: &glib::MainContext, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while context.pending() { context.iteration(false); }
            if condition() { return; }
            assert!(Instant::now() < deadline, "media operation timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn speed_survives_preroll_seek_pause_loop_and_reload() {
        gst::init().unwrap();
        let context = glib::MainContext::new();
        context.with_thread_default(|| {
            // Real media and a clocked fake sink exercise segment propagation
            // without a display, network, or an audible system audio stream.
            let path = std::env::temp_dir().join(format!("ttu-speed-{}.wav", std::process::id()));
            let bytes = 48000u32 * 2 * 3;
            let mut wav = Vec::new();
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + bytes).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&48000u32.to_le_bytes());
            wav.extend_from_slice(&96000u32.to_le_bytes());
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&16u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&bytes.to_le_bytes());
            wav.resize(wav.len() + bytes as usize, 0);
            std::fs::write(&path, wav).unwrap();
            let player = Player::new(false);
            let sink = gst::ElementFactory::make("fakesink").property("sync", true).build().unwrap();
            player.0.playbin.set_property("audio-sink", &sink);
            let tempo = player.0.playbin.property::<Option<gst::Element>>("audio-filter").expect("scaletempo installed");
            let uri = glib::filename_to_uri(&path, None).unwrap().to_string();
            player.set_rate(2.0);
            player.load(vec![uri.clone()]);
            player.play();
            pump_until(&context, || player.position() > 0.1 && tempo.property::<f64>("rate") == 2.0);
            player.set_rate(0.75);
            player.seek(1.0);
            pump_until(&context, || (1.0..1.5).contains(&player.position()) && tempo.property::<f64>("rate") == 0.75);
            player.pause();
            player.0.playbin.state(gst::ClockTime::from_seconds(2)).0.unwrap();
            player.seek(1.5);
            pump_until(&context, || (player.position() - 1.5).abs() < 0.05 && !player.0.rate_pending.load(Ordering::Acquire));
            assert_eq!(tempo.property::<f64>("rate"), 0.75);
            let loops = Rc::new(Cell::new(0));
            let count = loops.clone();
            player.on_eos(move || count.set(count.get() + 1));
            player.seek(2.9);
            player.play();
            pump_until(&context, || loops.get() > 0 && player.position() < 0.8);
            assert_eq!(tempo.property::<f64>("rate"), 0.75);
            player.load(vec![uri]);
            pump_until(&context, || player.position() > 0.1 && tempo.property::<f64>("rate") == 0.75 && !player.0.rate_pending.load(Ordering::Acquire));
            player.stop();
            std::fs::remove_file(path).unwrap();
        }).unwrap();
    }
}
