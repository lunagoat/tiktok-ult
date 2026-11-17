//! Send a post to friends as a real TikTok video card, the way the app does.
//!
//! TikTok's chat protocol isn't practical to reimplement, so this drives the
//! website's own "Share to" dialog in a hidden bridge tab: open the post,
//! open its Share dialog, select the recipients, type the optional note and
//! press TikTok's Send button. TikTok itself then sends the video card.
//!
//! The friend strip in that dialog is virtualised (only the visible entries
//! exist in the DOM), so lookups scroll it; anything not in the strip is
//! found through the dialog's search.

use std::time::Duration;

use gtk::glib;
use serde_json::{json, Value};

use crate::ctx::Ctx;

const TAB: &str = "share";

thread_local! {
    /// Last friend list read from TikTok's dialog (same for every post).
    static FRIENDS: std::cell::RefCell<Vec<Friend>> = const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    /// The hidden tab runs one flow at a time.
    static BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Wait (up to ~30 s) for the tab, then hold it until the guard drops.
async fn lock() -> Option<Busy> {
    for _ in 0..150 {
        if !BUSY.with(|b| b.replace(true)) {
            return Some(Busy);
        }
        pause(200).await;
    }
    None
}

struct Busy;
impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.with(|b| b.set(false));
    }
}

/// Friends from the last `friends()` call, for an instant first paint.
pub fn cached_friends() -> Vec<Friend> {
    FRIENDS.with(|f| f.borrow().clone())
}

#[derive(Clone, Debug, Default)]
pub struct Friend {
    pub unique_id: String,
    pub name: String,
    pub avatar: String,
}

/// Why a send failed. `sent_maybe` is true once Send was pressed: the caller
/// must not retry or fall back then, or the friend could get it twice.
#[derive(Debug)]
pub struct SendError {
    pub msg: String,
    pub sent_maybe: bool,
}

fn err(msg: impl Into<String>) -> SendError {
    SendError { msg: msg.into(), sent_maybe: false }
}

async fn pause(ms: u64) {
    glib::timeout_future(Duration::from_millis(ms)).await;
}

async fn exec(ctx: &Ctx, js: &str) -> Value {
    match ctx.bridge.aux(json!({"op": "exec", "tab": TAB, "js": js})).await {
        Ok(out) => serde_json::from_str(&out).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    }
}

async fn click(ctx: &Ctx, at: &Value) -> Result<(), String> {
    let (Some(x), Some(y)) = (at.get("x").and_then(Value::as_f64), at.get("y").and_then(Value::as_f64)) else {
        return Err("element not found".into());
    };
    ctx.bridge.aux(json!({"op": "click", "tab": TAB, "x": x, "y": y})).await.map(|_| ())
}

/// Run `js` until it returns an object with x/y (an element's centre).
async fn wait_for(ctx: &Ctx, js: &str, tries: u32, every: u64) -> Option<Value> {
    for _ in 0..tries {
        let v = exec(ctx, js).await;
        if v.get("x").is_some() {
            return Some(v);
        }
        pause(every).await;
    }
    None
}

// Shared JS prelude: visibility + element-centre helpers, the open dialog.
const PRELUDE: &str = r#"
const vis = e => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
const at = e => { e.scrollIntoView({block: 'nearest', inline: 'nearest'}); const r = e.getBoundingClientRect();
  return JSON.stringify({x: r.left + r.width / 2, y: r.top + r.height / 2}); };
const modal = () => [...document.querySelectorAll('.TUXModal,[role=dialog]')].filter(vis)
  .find(m => m.querySelector('[data-e2e="share-group"],[data-e2e="share-copy"]'));
const strip = () => { const g = modal()?.querySelector('[data-e2e="share-group"]'); if (!g) return null;
  let s = g.querySelector('[data-e2e="share-avatar"]'); while (s && s !== g && !(s.scrollWidth > s.clientWidth + 4 && getComputedStyle(s).overflowX !== 'visible')) s = s.parentElement;
  return s && s !== g ? s : [...g.querySelectorAll('*')].find(e => e.scrollWidth > e.clientWidth + 4); };
const SKIP = /^share-(group|avatar|copy|whatsapp|embed|facebook|telegram|twitter|linkedin|email|reddit|pinterest|line|more|repost|download|duet|stitch|qrcode|.*-icon)$/;
const friends = () => [...(modal()?.querySelectorAll('[data-e2e^="share-"]') || [])]
  .filter(e => !SKIP.test(e.dataset.e2e) && e.querySelector('[data-e2e="share-avatar"]'))
  .map(e => ({ el: e, uid: e.dataset.e2e.slice(6), name: (e.innerText || '').trim(),
               avatar: (e.querySelector('img') || {}).src || '' }));
"#;

fn js(body: &str) -> String {
    format!("(() => {{ {PRELUDE}\n{body} }})()")
}

/// Open the post in the hidden tab and its Share dialog.
async fn open_dialog(ctx: &Ctx, share_url: &str) -> Result<(), SendError> {
    ctx.bridge
        .aux(json!({"op": "open", "tab": TAB, "url": share_url}))
        .await
        .map_err(|e| err(format!("could not open TikTok's page: {e}")))?;
    pause(400).await;
    // The post's own Share button: the top-most visible one.
    let icon = js(r#"
      if (modal()) return JSON.stringify({open: true});
      const b = [...document.querySelectorAll('[data-e2e="share-icon"]')].filter(vis)
        .sort((a, b) => a.getBoundingClientRect().top - b.getBoundingClientRect().top)[0];
      return b ? at(b) : '';"#);
    let mut opened = false;
    for _ in 0..30 {
        let v = exec(ctx, &icon).await;
        if v.get("open").is_some() {
            opened = true;
            break;
        }
        if v.get("x").is_some() {
            // Clicks before React hydrates do nothing: keep clicking until
            // the dialog shows up.
            click(ctx, &v).await.map_err(err)?;
            for _ in 0..8 {
                pause(200).await;
                if exec(ctx, &js("return JSON.stringify({open: !!modal()});")).await["open"] == true {
                    opened = true;
                    break;
                }
            }
            if opened {
                break;
            }
            continue;
        }
        pause(300).await;
    }
    if !opened {
        return Err(err("TikTok's Share dialog did not open"));
    }
    Ok(())
}

async fn close(ctx: &Ctx) {
    let _ = ctx.bridge.aux(json!({"op": "key", "tab": TAB, "key": "Escape"})).await;
}

/// Friends offered by TikTok's Share dialog for this post (read only).
pub async fn friends(ctx: &Ctx, share_url: &str) -> Result<Vec<Friend>, String> {
    let _busy = lock().await.ok_or("TikTok's share page is busy")?;
    open_dialog(ctx, share_url).await.map_err(|e| e.msg)?;
    // Walk the virtualised strip, collecting entries as they render.
    let step = js(r#"
      const out = friends().map(f => ({uid: f.uid, name: f.name, avatar: f.avatar}));
      const s = strip(); let done = true;
      if (s) { done = s.scrollLeft + s.clientWidth >= s.scrollWidth - 2; s.scrollLeft += s.clientWidth * 0.8; }
      return JSON.stringify({out, done});"#);
    let mut list: Vec<Friend> = Vec::new();
    for _ in 0..40 {
        let v = exec(ctx, &step).await;
        for f in v["out"].as_array().into_iter().flatten() {
            let uid = f["uid"].as_str().unwrap_or("").to_string();
            if !uid.is_empty() && !list.iter().any(|x| x.unique_id == uid) {
                list.push(Friend {
                    unique_id: uid,
                    name: f["name"].as_str().unwrap_or("").to_string(),
                    avatar: f["avatar"].as_str().unwrap_or("").to_string(),
                });
            }
        }
        if v["done"] != false {
            break;
        }
        pause(150).await;
    }
    exec(ctx, &js("const s = strip(); if (s) s.scrollLeft = 0; return '';")).await;
    close(ctx).await;
    tlog!("share_card: {} friends in TikTok's share dialog", list.len());
    if !list.is_empty() {
        FRIENDS.with(|f| *f.borrow_mut() = list.clone());
    }
    Ok(list)
}

/// Select one recipient in the open dialog (strip first, then search).
async fn select(ctx: &Ctx, unique_id: &str, name: &str) -> Result<(), SendError> {
    let uid = serde_json::to_string(unique_id).unwrap_or_default();
    let nm = serde_json::to_string(&name.to_lowercase()).unwrap_or_default();
    let find = js(&format!(
        r#"const uid = {uid}, nm = {nm};
        const f = friends().find(f => (uid && f.uid === uid) || (!uid && nm && f.name.toLowerCase() === nm));
        if (f) return at(f.el.querySelector('[tabindex]') || f.el);
        const s = strip();
        if (s && s.scrollLeft + s.clientWidth < s.scrollWidth - 2) {{ s.scrollLeft += s.clientWidth * 0.8; return JSON.stringify({{more: true}}); }}
        return '';"#
    ));
    // Strip.
    exec(ctx, &js("const s = strip(); if (s) s.scrollLeft = 0; return '';")).await;
    for _ in 0..40 {
        let v = exec(ctx, &find).await;
        if v.get("x").is_some() {
            return click(ctx, &v).await.map_err(err);
        }
        if v.get("more").is_none() {
            break;
        }
        pause(120).await;
    }
    // Search: the dialog's leading nav button is a search icon.
    let search_btn = js(r#"const b = modal()?.querySelector('.TUXModalNavBar-leading button'); return b ? at(b) : '';"#);
    let Some(b) = wait_for(ctx, &search_btn, 3, 200).await else {
        return Err(err(format!("{name} is not in TikTok's share list")));
    };
    click(ctx, &b).await.map_err(err)?;
    let input = js(r#"const i = [...(modal()?.querySelectorAll('input') || [])].filter(vis)[0]; return i ? at(i) : '';"#);
    let Some(i) = wait_for(ctx, &input, 10, 150).await else {
        return Err(err("TikTok's share search box did not appear"));
    };
    click(ctx, &i).await.map_err(err)?;
    let q = if unique_id.is_empty() { name } else { unique_id };
    let _ = ctx.bridge.aux(json!({"op": "type", "tab": TAB, "text": q})).await;
    // Result rows: prefer the exact share-<uid> entry, else a row whose text
    // contains the @handle / name.
    let result = js(&format!(
        r#"const uid = {uid}, nm = {nm};
        const f = friends().find(f => (uid && f.uid === uid) || (!uid && nm && f.name.toLowerCase() === nm));
        if (f) return at(f.el.querySelector('[tabindex]') || f.el);
        const rows = [...(modal()?.querySelectorAll('li,[role=option],[role=button],[tabindex]') || [])].filter(vis)
          .filter(e => !e.querySelector('input') && e.tagName !== 'INPUT');
        const t = e => (e.innerText || '').toLowerCase();
        const r = rows.find(e => uid && t(e).split(/\s+/).some(w => w.replace(/^@/, '') === uid.toLowerCase()))
              || rows.find(e => nm && t(e).split('\n').some(l => l.trim() === nm));
        return r ? at(r) : '';"#
    ));
    let Some(r) = wait_for(ctx, &result, 20, 250).await else {
        return Err(err(format!("couldn't find {name} in TikTok's share search")));
    };
    click(ctx, &r).await.map_err(err)
}

/// Send the post at `share_url` to `targets` (unique_id, display name) as a
/// TikTok video card, with an optional note. All recipients are selected in
/// one dialog and sent with a single press of TikTok's Send button.
pub async fn send(ctx: &Ctx, share_url: &str, targets: &[(String, String)], note: Option<&str>) -> Result<(), SendError> {
    tlog!("share_card: sending {share_url} to {} recipient(s)", targets.len());
    let Some(_busy) = lock().await else {
        return Err(err("TikTok's share page is busy"));
    };
    let r = send_inner(ctx, share_url, targets, note).await;
    match &r {
        Ok(()) => tlog!("share_card: sent"),
        Err(e) => tlog!("share_card: failed (pressed Send: {}): {}", e.sent_maybe, e.msg),
    }
    if r.as_ref().is_err_and(|e| !e.sent_maybe) {
        close(ctx).await;
    }
    r
}

async fn send_inner(ctx: &Ctx, share_url: &str, targets: &[(String, String)], note: Option<&str>) -> Result<(), SendError> {
    open_dialog(ctx, share_url).await?;
    for (uid, name) in targets {
        select(ctx, uid, name).await?;
        pause(300).await;
    }
    // Optional note: the message box that appears once someone is selected.
    if let Some(note) = note.map(str::trim).filter(|n| !n.is_empty()) {
        let input = js(r#"
          const i = [...(modal()?.querySelectorAll('textarea,[contenteditable=true],input') || [])].filter(vis)
            .filter(e => !/search/i.test((e.getAttribute('placeholder') || '') + (e.getAttribute('aria-label') || '')))
            .pop();
          return i ? at(i) : '';"#);
        let Some(i) = wait_for(ctx, &input, 10, 150).await else {
            return Err(err("TikTok's message box did not appear"));
        };
        click(ctx, &i).await.map_err(err)?;
        pause(100).await;
        let _ = ctx.bridge.aux(json!({"op": "type", "tab": TAB, "text": note})).await;
        pause(150).await;
    }
    let send_btn = js(r#"
      const b = [...(modal()?.querySelectorAll('button') || [])].filter(vis)
        .find(b => !b.disabled && b.getAttribute('aria-disabled') !== 'true' && /^send\b/i.test((b.innerText || b.getAttribute('aria-label') || '').trim()));
      return b ? at(b) : '';"#);
    let Some(b) = wait_for(ctx, &send_btn, 15, 200).await else {
        return Err(err("TikTok's Send button did not appear"));
    };
    click(ctx, &b).await.map_err(err)?;
    // From here on it may have been sent: never fall back or retry.
    let done = js(r#"
      const m = modal();
      const sent = !m || ![...m.querySelectorAll('button')].filter(vis).some(b => /^send\b/i.test((b.innerText || '').trim()) && !b.disabled)
        || /\bsent\b/i.test(document.body.innerText.slice(-4000));
      return JSON.stringify(sent ? {x: 0, y: 0} : {});"#);
    if wait_for(ctx, &done, 25, 200).await.is_some() {
        close(ctx).await;
        Ok(())
    } else {
        Err(SendError { msg: "pressed Send but couldn't confirm it went through".into(), sent_maybe: true })
    }
}
