//! Client for the `ttu-bridge` helper process (the offscreen tiktok.com
//! webview). All methods must be used from the GTK main thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

use futures_channel::oneshot;
use gtk::glib;
use serde_json::{json, Value};

#[derive(Clone, Debug)]
pub enum Event {
    /// The page finished loading and can serve API calls.
    Ready,
    /// Login state changed (or was first learned).
    Login(bool),
    /// The bridge's (login) window was shown or hidden.
    Window(bool),
    /// An API response the page fetched on its own.
    Captured { path: String, url: String, body: String },
}

#[derive(Clone, Debug, Default)]
pub struct MediaHeaders {
    pub cookie: String,
    pub user_agent: String,
}

type Reply = Result<(i64, String), String>;
/// A request's reply channel and its timeout (removed once answered).
type Pending = (oneshot::Sender<Reply>, glib::SourceId);
/// Returns false to unsubscribe.
type Listener = Rc<dyn Fn(&Event) -> bool>;

struct Inner {
    stdin: RefCell<Option<ChildStdin>>,
    child: RefCell<Option<Child>>,
    next_id: Cell<u64>,
    pending: RefCell<HashMap<u64, Pending>>,
    ready: Cell<bool>,
    ready_waiters: RefCell<Vec<oneshot::Sender<()>>>,
    logged_in: Cell<Option<bool>>,
    listeners: RefCell<Vec<Listener>>,
    debug: bool,
    /// The bridge process exited: fail requests instead of waiting.
    dead: Cell<bool>,
}

#[derive(Clone)]
pub struct Bridge(Rc<Inner>);

fn bridge_exe() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("TTU_BRIDGE") {
        return p.into();
    }
    // Next to the app (cargo builds), or in ../lib/tiktok-ult (installed).
    if let Ok(me) = std::env::current_exe() {
        if let Some(dir) = me.parent() {
            for p in [dir.join("ttu-bridge"), dir.join("../lib/tiktok-ult/ttu-bridge")] {
                if p.exists() {
                    return p;
                }
            }
        }
    }
    if let Some(p) = dirs::home_dir().map(|h| h.join(".local/lib/tiktok-ult/ttu-bridge")) {
        if p.exists() {
            return p;
        }
    }
    "ttu-bridge".into()
}

/// Directory of a script-based bridge (`bridge-cdp`, `bridge-electron`).
fn script_bridge_dir(name: &str) -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(me) = std::env::current_exe() {
        if let Some(dir) = me.parent() {
            candidates.push(dir.join("../lib/tiktok-ult").join(name)); // installed
            candidates.push(dir.join("../..").join(name)); // cargo target dir
        }
    }
    if let Some(h) = dirs::home_dir() {
        candidates.push(h.join(".local/lib/tiktok-ult").join(name));
    }
    candidates.into_iter().find(|d| d.join("main.js").exists())
}

fn in_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

/// Chromium-family browsers the DevTools bridge can drive.
const BROWSERS: &[&str] = &[
    "helium-browser", "helium", "chromium", "google-chrome-stable", "google-chrome", "brave",
    "brave-browser", "vivaldi", "vivaldi-stable", "microsoft-edge-stable",
];

/// The command that starts the bridge. Engines, in order of preference:
///   browser  - an installed Chromium-family browser driven over DevTools
///   electron - Electron's bundled Chromium
///   webkit   - the built-in WebKitGTK bridge
/// TikTok applies likes/favourites only from clients it trusts, which the
/// embedded engines are not. `TTU_ENGINE` forces one; `TTU_BRIDGE` a binary.
fn bridge_command() -> (Command, String) {
    let engine = std::env::var("TTU_ENGINE").unwrap_or_default();
    let want = |e: &str| engine.is_empty() || engine == e;
    if std::env::var_os("TTU_BRIDGE").is_none() {
        if want("browser") && in_path("node") {
            let has_browser = std::env::var_os("TTU_BROWSER").is_some() || BROWSERS.iter().any(|b| in_path(b));
            if let (Some(dir), true) = (script_bridge_dir("bridge-cdp"), has_browser) {
                let mut c = Command::new("node");
                c.arg(dir.join("main.js"));
                return (c, format!("node {}", dir.join("main.js").display()));
            }
        }
        if want("electron") && in_path("electron") {
            if let Some(dir) = script_bridge_dir("bridge-electron") {
                let mut c = Command::new("electron");
                c.arg(&dir).arg("--ozone-platform-hint=auto");
                return (c, format!("electron {}", dir.display()));
            }
        }
    }
    let exe = bridge_exe();
    let name = exe.display().to_string();
    (Command::new(exe), name)
}

impl Bridge {
    pub fn spawn() -> Result<Bridge, String> {
        let (mut command, exe) = bridge_command();
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // The bridge writes only errors to stderr: keep them (the log file).
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("cannot start {exe}: {e}"))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or("no stdout")?;

        let (tx, rx) = async_channel::unbounded::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Some(rest) = line.strip_prefix("@ttu ") {
                    if tx.send_blocking(rest.to_string()).is_err() {
                        break;
                    }
                }
            }
        });

        let inner = Rc::new(Inner {
            stdin: RefCell::new(stdin),
            child: RefCell::new(Some(child)),
            next_id: Cell::new(1),
            pending: RefCell::new(HashMap::new()),
            ready: Cell::new(false),
            ready_waiters: RefCell::new(Vec::new()),
            logged_in: Cell::new(None),
            listeners: RefCell::new(Vec::new()),
            debug: std::env::var_os("TTU_DEBUG").is_some(),
            dead: Cell::new(false),
        });
        tlog!("bridge: started {exe}");
        let weak = Rc::downgrade(&inner);
        glib::spawn_future_local(async move {
            while let Ok(line) = rx.recv().await {
                let Some(inner) = weak.upgrade() else { break };
                Bridge(inner).dispatch(&line);
            }
            // Bridge died: fail everything outstanding and anything later.
            if let Some(inner) = weak.upgrade() {
                tlog!("bridge: process exited");
                inner.dead.set(true);
                let pending: Vec<_> = inner.pending.borrow_mut().drain().collect();
                for (_, (tx, timeout)) in pending {
                    timeout.remove();
                    let _ = tx.send(Err("bridge exited".into()));
                }
                for w in inner.ready_waiters.borrow_mut().drain(..) {
                    let _ = w.send(());
                }
            }
        });
        Ok(Bridge(inner))
    }

    fn send(&self, v: Value) {
        if let Some(stdin) = self.0.stdin.borrow_mut().as_mut() {
            let _ = writeln!(stdin, "{v}");
            let _ = stdin.flush();
        }
    }

    fn emit(&self, ev: Event) {
        let ls: Vec<_> = self.0.listeners.borrow().clone();
        let mut dropped = Vec::new();
        for l in ls {
            if !l(&ev) {
                dropped.push(l);
            }
        }
        if !dropped.is_empty() {
            self.0.listeners.borrow_mut().retain(|l| !dropped.iter().any(|d| Rc::ptr_eq(l, d)));
        }
    }

    fn set_login(&self, v: bool) {
        if self.0.logged_in.get() != Some(v) {
            self.0.logged_in.set(Some(v));
            tlog!("bridge: logged_in = {v}");
            self.emit(Event::Login(v));
        }
    }

    fn dispatch(&self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "resp" | "cookies" => {
                let id = v.get("id").and_then(Value::as_u64).unwrap_or(0);
                let entry = self.0.pending.borrow_mut().remove(&id);
                if let Some((tx, timeout)) = entry {
                    timeout.remove();
                    let r = if ty == "cookies" {
                        Ok((200, line.to_string()))
                    } else if let Some(e) = v.get("error").and_then(Value::as_str) {
                        Err(e.to_string())
                    } else {
                        Ok((
                            v.get("status").and_then(Value::as_i64).unwrap_or(0),
                            v.get("body").and_then(Value::as_str).unwrap_or("").to_string(),
                        ))
                    };
                    let _ = tx.send(r);
                }
            }
            "ready" => {
                self.set_login(v.get("user").map(|u| u.is_object()).unwrap_or(false));
                self.0.ready.set(true);
                for w in self.0.ready_waiters.borrow_mut().drain(..) {
                    let _ = w.send(());
                }
                self.emit(Event::Ready);
            }
            "page" => {
                let finished = v.get("finished").and_then(Value::as_bool).unwrap_or(false);
                // Login state is NOT taken from here: this only knows whether a
                // session cookie exists, and a stale cookie is not a login. The
                // page's own "ready" report (which carries the user) decides.
                if !finished {
                    self.0.ready.set(false);
                }
            }
            "window" => self.emit(Event::Window(v.get("visible").and_then(Value::as_bool).unwrap_or(false))),
            "captured" => {
                if self.0.debug {
                    eprintln!(
                        "[captured] {} ({} bytes)",
                        v.get("url").and_then(Value::as_str).unwrap_or(""),
                        v.get("body").and_then(Value::as_str).map(str::len).unwrap_or(0)
                    );
                }
                self.emit(Event::Captured {
                    path: v.get("path").and_then(Value::as_str).unwrap_or("").into(),
                    url: v.get("url").and_then(Value::as_str).unwrap_or("").into(),
                    body: v.get("body").and_then(Value::as_str).unwrap_or("").into(),
                });
            }
            _ => {}
        }
    }

    /// Listen for the app's lifetime.
    pub fn subscribe(&self, f: impl Fn(&Event) + 'static) {
        self.subscribe_while(move |ev| {
            f(ev);
            true
        });
    }

    /// Listen until `f` returns false (e.g. once its view is gone), so
    /// short-lived views don't pile up listeners.
    pub fn subscribe_while(&self, f: impl Fn(&Event) -> bool + 'static) {
        self.0.listeners.borrow_mut().push(Rc::new(f));
    }

    pub fn logged_in(&self) -> bool {
        self.0.logged_in.get().unwrap_or(false)
    }

    pub async fn wait_ready(&self) {
        if self.0.ready.get() || self.0.dead.get() {
            return;
        }
        let (tx, rx) = oneshot::channel();
        self.0.ready_waiters.borrow_mut().push(tx);
        let _ = rx.await;
    }

    async fn request(&self, mut cmd: Value) -> Reply {
        self.wait_ready().await;
        if self.0.dead.get() {
            return Err("the TikTok bridge stopped; restart the app".into());
        }
        let id = self.0.next_id.get();
        self.0.next_id.set(id + 1);
        cmd["id"] = json!(id);
        let (tx, rx) = oneshot::channel();
        let weak = Rc::downgrade(&self.0);
        let what = cmd.get("cmd").and_then(Value::as_str).unwrap_or("?").to_string();
        let timeout = glib::timeout_add_local_once(Duration::from_secs(25), move || {
            if let Some(inner) = weak.upgrade() {
                let entry = inner.pending.borrow_mut().remove(&id);
                if let Some((tx, _)) = entry {
                    tlog!("bridge: {what} request timed out");
                    let _ = tx.send(Err("timed out".into()));
                }
            }
        });
        self.0.pending.borrow_mut().insert(id, (tx, timeout));
        self.send(cmd);
        rx.await.unwrap_or_else(|_| Err("bridge gone".into()))
    }

    async fn json_request(&self, cmd: Value) -> Result<Value, String> {
        let what = cmd.get("path").and_then(Value::as_str).unwrap_or("?").to_string();
        let (status, body) = self.request(cmd).await?;
        if self.0.debug {
            eprintln!("[api] {what} -> {status} ({} bytes)", body.len());
        }
        if body.trim().is_empty() {
            return Err(format!("{what}: empty response (HTTP {status})"));
        }
        serde_json::from_str(&body).map_err(|e| format!("{what}: bad JSON ({e})"))
    }

    /// Signed GET against www.tiktok.com through the page.
    pub async fn get(&self, path: &str, params: Value) -> Result<Value, String> {
        self.json_request(json!({"cmd": "call", "path": path, "params": params})).await
    }

    /// Signed POST; `params` go in the query string, `body` is form-encoded.
    pub async fn post(&self, path: &str, params: Value, body: Value) -> Result<Value, String> {
        self.json_request(json!({"cmd": "call", "path": path, "params": params, "method": "POST", "body": body}))
            .await
    }

    /// Like `get` but against another host (e.g. https://webcast.tiktok.com).
    pub async fn get_base(&self, base: &str, path: &str, params: Value) -> Result<Value, String> {
        self.json_request(json!({"cmd": "call", "base": base, "path": path, "params": params})).await
    }

    /// GET a binary resource (e.g. protobuf) through the page.
    pub async fn get_binary(&self, base: &str, path: &str, params: Value) -> Result<Vec<u8>, String> {
        let (status, body) = self
            .request(json!({"cmd": "call", "base": base, "path": path, "params": params, "binary": true}))
            .await?;
        if body.is_empty() {
            return Err(format!("{path}: empty response (HTTP {status})"));
        }
        Ok(glib::base64_decode(&body))
    }

    /// Fetch a tiktok.com page and return its embedded rehydration JSON
    /// (`__UNIVERSAL_DATA_FOR_REHYDRATION__.__DEFAULT_SCOPE__`).
    pub async fn page_data(&self, path: &str) -> Result<Value, String> {
        let (status, body) = self.request(json!({"cmd": "pagedata", "path": path})).await?;
        if body.trim().is_empty() {
            return Err(format!("{path}: no page data (HTTP {status})"));
        }
        serde_json::from_str(&body).map_err(|e| format!("{path}: bad JSON ({e})"))
    }

    /// Debug aid: evaluate a script in the hidden page and return its value
    /// as text (supported by the browser and Electron bridges).
    pub async fn exec(&self, js: &str) -> Result<String, String> {
        let (_, body) = self.request(json!({"cmd": "exec", "js": js})).await?;
        Ok(body)
    }

    /// Debug aid: recent write requests made by the bridge's pages.
    pub async fn netlog(&self, pattern: &str) -> Result<String, String> {
        let (_, body) = self.request(json!({"cmd": "netlog", "match": pattern})).await?;
        Ok(body)
    }

    /// Drive the bridge's second hidden tab (used for direct messages).
    /// `op` is e.g. {"op":"open","url":..}, {"op":"exec","js":..},
    /// {"op":"type","text":..}, {"op":"key","key":"Enter"}, {"op":"click","x":..,"y":..}.
    pub async fn aux(&self, mut op: Value) -> Result<String, String> {
        op["cmd"] = json!("aux");
        let (_, body) = self.request(op).await?;
        Ok(body)
    }

    pub async fn media_headers(&self) -> MediaHeaders {
        match self.request(json!({"cmd": "cookies"})).await {
            Ok((_, line)) => {
                let v: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                MediaHeaders {
                    cookie: v.get("cookie").and_then(Value::as_str).unwrap_or("").into(),
                    user_agent: v.get("ua").and_then(Value::as_str).unwrap_or("").into(),
                }
            }
            Err(_) => MediaHeaders::default(),
        }
    }

    /// Show the bridge's real browser window at `url` (login, messages, captcha).
    pub fn show(&self, url: Option<&str>) {
        if let Some(u) = url {
            self.send(json!({"cmd": "navigate", "url": u}));
        }
        self.send(json!({"cmd": "show"}));
    }

    /// Forget the whole web session (cookies and site data) and reload.
    /// Used for logging out and before logging in from a logged-out state.
    pub fn reset_session(&self) {
        self.0.ready.set(false);
        self.send(json!({"cmd": "reset"}));
    }

    pub fn hide(&self) {
        self.send(json!({"cmd": "hide"}));
    }

    pub fn navigate(&self, url: &str) {
        self.0.ready.set(false);
        self.send(json!({"cmd": "navigate", "url": url}));
    }

    pub fn shutdown(&self) {
        self.send(json!({"cmd": "quit"}));
        self.0.stdin.borrow_mut().take();
        if let Some(mut c) = self.0.child.borrow_mut().take() {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(600));
                let _ = c.kill();
                let _ = c.wait();
            });
        }
    }
}
