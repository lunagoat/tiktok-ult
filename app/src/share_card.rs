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

// Shared JS prelude. TikTok's dialog has two views: "Share to" (a friend
// strip + share targets) and, behind its search button, "Send to friends"
// (every friend as a row with a checkbox, a Search box, and the message box
// and Send button once someone is ticked). Everything here uses the second.
const PRELUDE: &str = r#"
const vis = e => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
const at = e => { e.scrollIntoView({block: 'center', inline: 'nearest'}); const r = e.getBoundingClientRect();
  return JSON.stringify({x: r.left + r.width / 2, y: r.top + r.height / 2}); };
const modal = () => { const ms = [...document.querySelectorAll('.TUXModal')].filter(vis);
  return ms.find(m => /share to|send to/i.test(m.querySelector('.TUXModalNavBar-title')?.innerText || ''))
      || ms.find(m => m.querySelector('[data-e2e="share-group"],[data-e2e="share-copy"]')); };
const shareView = () => !!modal()?.querySelector('[data-e2e="share-group"]');
const stripReady = () => !!modal()?.querySelector('[data-e2e="share-group"] [data-e2e="share-avatar"]');
const searchBox = () => [...(modal()?.querySelectorAll('input') || [])].filter(vis)
  .find(i => i.type !== 'checkbox' && /search/i.test(i.placeholder + ' ' + (i.getAttribute('aria-label') || '')));
const txt = e => (e?.innerText || '').trim();
// Rows of the "Send to friends" list: the element holding one checkbox.
const rows = () => [...(modal()?.querySelectorAll('input[type=checkbox]') || [])].map(cb => {
  let r = cb; while (r && r !== modal() && !(r.querySelector('img') && r.querySelectorAll('input[type=checkbox]').length === 1 && txt(r))) r = r.parentElement;
  if (!r || r === modal()) return null;
  const uidEl = r.querySelector('[class*="UniqueId"]'), nameEl = r.querySelector('[class*="Nickname"]');
  const lines = txt(r).split('\n').map(l => l.trim()).filter(Boolean);
  return { el: r, cb, uid: txt(uidEl) || lines[1] || '', name: txt(nameEl) || lines[0] || '',
           avatar: (r.querySelector('img') || {}).src || '' };
}).filter(Boolean);
"#;

fn js(body: &str) -> String {
    format!("(() => {{ {PRELUDE}\n{body} }})()")
}

/// Open the post in the hidden tab, its Share dialog, and the dialog's
/// "Send to friends" list.
async fn open_dialog(ctx: &Ctx, share_url: &str) -> Result<(), SendError> {
    ctx.bridge
        .aux(json!({"op": "open", "tab": TAB, "url": share_url}))
        .await
        .map_err(|e| err(format!("could not open TikTok's page: {e}")))?;
    pause(400).await;
    // 1. The post's own Share button (the top-most visible one). Clicks
    //    before React hydrates do nothing, so keep clicking until it opens.
    let icon = js(r#"
      if (modal()) return JSON.stringify({open: true});
      const b = [...document.querySelectorAll('[data-e2e="share-icon"]')].filter(vis)
        .sort((a, b) => a.getBoundingClientRect().top - b.getBoundingClientRect().top)[0];
      return b ? at(b) : '';"#);
    let mut opened = false;
    'outer: for _ in 0..30 {
        let v = exec(ctx, &icon).await;
        if v.get("open").is_some() {
            opened = true;
            break;
        }
        if v.get("x").is_some() {
            click(ctx, &v).await.map_err(err)?;
            for _ in 0..8 {
                pause(200).await;
                if exec(ctx, &js("return JSON.stringify({open: !!modal()});")).await["open"] == true {
                    opened = true;
                    break 'outer;
                }
            }
            continue;
        }
        pause(300).await;
    }
    if !opened {
        return Err(err("TikTok's Share dialog did not open"));
    }
    // 2. Its search button leads to "Send to friends". The friend strip
    //    loads a moment after the dialog; wait for it so the view is live.
    let search_btn = js(r#"
      if (!shareView()) return JSON.stringify({there: true});
      if (!stripReady()) return '';
      const b = modal().querySelector('.TUXModalNavBar-leading button'); return b ? at(b) : '';"#);
    let mut there = false;
    for _ in 0..25 {
        let v = exec(ctx, &search_btn).await;
        if v.get("there").is_some() {
            there = true;
            break;
        }
        if v.get("x").is_some() {
            click(ctx, &v).await.map_err(err)?;
        }
        pause(250).await;
    }
    if !there {
        return Err(err("TikTok's \"Send to friends\" list did not open"));
    }
    // 3. Wait for its rows.
    let ready = js("return rows().length ? JSON.stringify({x: 0, y: 0}) : '';");
    if wait_for(ctx, &ready, 25, 200).await.is_none() {
        return Err(err("TikTok's friend list is empty"));
    }
    Ok(())
}

async fn close(ctx: &Ctx) {
    let _ = ctx.bridge.aux(json!({"op": "key", "tab": TAB, "key": "Escape"})).await;
}

/// Friends offered by TikTok's "Send to friends" list (read only).
pub async fn friends(ctx: &Ctx, share_url: &str) -> Result<Vec<Friend>, String> {
    let _busy = lock().await.ok_or("TikTok's share page is busy")?;
    open_dialog(ctx, share_url).await.map_err(|e| e.msg)?;
    // Collect rows, scrolling the list in case it loads more on scroll.
    let step = js(r#"
      const rs = rows();
      const out = rs.map(f => ({uid: f.uid, name: f.name, avatar: f.avatar}));
      const last = rs[rs.length - 1]; if (last) last.el.scrollIntoView({block: 'end'});
      return JSON.stringify({out});"#);
    let mut list: Vec<Friend> = Vec::new();
    for _ in 0..6 {
        let v = exec(ctx, &step).await;
        let before = list.len();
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
        if list.len() == before {
            break;
        }
        pause(400).await;
    }
    close(ctx).await;
    tlog!("share_card: {} friends in TikTok's send-to list", list.len());
    if !list.is_empty() {
        FRIENDS.with(|f| *f.borrow_mut() = list.clone());
    }
    Ok(list)
}

/// Tick one recipient in the "Send to friends" list, searching if needed.
async fn select(ctx: &Ctx, unique_id: &str, name: &str) -> Result<(), SendError> {
    let uid = serde_json::to_string(&unique_id.to_lowercase()).unwrap_or_default();
    let nm = serde_json::to_string(&name.to_lowercase()).unwrap_or_default();
    let find = js(&format!(
        r#"const uid = {uid}, nm = {nm};
        const r = rows().find(r => uid && r.uid.toLowerCase() === uid)
               || rows().find(r => !uid && nm && r.name.toLowerCase() === nm);
        if (!r) return '';
        if (r.cb.checked) return JSON.stringify({{done: true}});
        const box = r.el.querySelector('.TUXCheckboxStandalone-indicator, label') || r.cb;
        return at(vis(box) ? box : r.el);"#
    ));
    let checked = js(&format!(
        r#"const uid = {uid}, nm = {nm};
        const r = rows().find(r => uid && r.uid.toLowerCase() === uid)
               || rows().find(r => !uid && nm && r.name.toLowerCase() === nm);
        return r && r.cb.checked ? JSON.stringify({{x: 0, y: 0}}) : '';"#
    ));
    let mut target = exec(ctx, &find).await;
    if target.get("done").is_some() {
        return Ok(());
    }
    if target.get("x").is_none() {
        // Not listed: type into the list's Search box.
        let Some(b) = wait_for(ctx, &js("const i = searchBox(); return i ? at(i) : '';"), 10, 150).await else {
            return Err(err("TikTok's friend search box did not appear"));
        };
        click(ctx, &b).await.map_err(err)?;
        let q = if unique_id.is_empty() { name } else { unique_id };
        let _ = ctx.bridge.aux(json!({"op": "type", "tab": TAB, "text": q})).await;
        let Some(t) = wait_for(ctx, &find, 20, 250).await else {
            return Err(err(format!("{name} isn't in your TikTok friends list")));
        };
        target = t;
    }
    click(ctx, &target).await.map_err(err)?;
    if wait_for(ctx, &checked, 10, 150).await.is_none() {
        return Err(err(format!("couldn't select {name} in TikTok's list")));
    }
    Ok(())
}

/// Send the post at `share_url` to `targets` (unique_id, display name) as a
/// TikTok video card, with an optional note. All recipients are ticked in
/// one dialog and sent with a single press of TikTok's Send button.
pub async fn send(ctx: &Ctx, share_url: &str, targets: &[(String, String)], note: Option<&str>) -> Result<(), SendError> {
    let Some(_busy) = lock().await else {
        return Err(err("TikTok's share page is busy"));
    };
    tlog!("share_card: sending {share_url} to {} recipient(s)", targets.len());
    let r = send_inner(ctx, share_url, targets, note).await;
    match &r {
        Ok(()) => tlog!("share_card: sent"),
        Err(e) => tlog!("share_card: failed (pressed Send: {}): {}", e.sent_maybe, e.msg),
    }
    if r.as_ref().is_err_and(|e| !e.sent_maybe) {
        // Leave nothing half-selected behind.
        let _ = ctx.bridge.aux(json!({"op": "open", "tab": TAB, "url": "about:blank"})).await;
    }
    r
}

/// What the dialog shows once someone is ticked, for the log on failure.
const DESCRIBE_JS: &str = r#"
  const m = modal(); if (!m) return JSON.stringify({modal: false});
  return JSON.stringify({
    title: txt(m.querySelector('.TUXModalNavBar-title')),
    checked: rows().filter(r => r.cb.checked).length,
    fields: [...m.querySelectorAll('textarea,[contenteditable=true],input:not([type=checkbox])')].filter(vis)
      .map(e => e.tagName + ':' + (e.placeholder || e.getAttribute('aria-label') || e.getAttribute('data-e2e') || '')),
    buttons: [...m.querySelectorAll('button,[role=button]')].filter(vis)
      .map(b => (txt(b) || b.getAttribute('aria-label') || '').slice(0, 24) + (b.disabled ? '(disabled)' : '')),
  });"#;

async fn send_inner(ctx: &Ctx, share_url: &str, targets: &[(String, String)], note: Option<&str>) -> Result<(), SendError> {
    open_dialog(ctx, share_url).await?;
    for (uid, name) in targets {
        select(ctx, uid, name).await?;
        pause(200).await;
    }
    let describe = || async { exec(ctx, &js(DESCRIBE_JS)).await.to_string() };
    // Optional note: the message box that appears once someone is ticked.
    if let Some(note) = note.map(str::trim).filter(|n| !n.is_empty()) {
        let input = js(r#"
          const i = [...(modal()?.querySelectorAll('textarea,[contenteditable=true],input:not([type=checkbox])') || [])]
            .filter(vis).filter(e => e !== searchBox()).pop();
          return i ? at(i) : '';"#);
        let Some(i) = wait_for(ctx, &input, 10, 150).await else {
            tlog!("share_card: dialog after selecting: {}", describe().await);
            return Err(err("TikTok's message box did not appear"));
        };
        click(ctx, &i).await.map_err(err)?;
        pause(100).await;
        let _ = ctx.bridge.aux(json!({"op": "type", "tab": TAB, "text": note})).await;
        pause(150).await;
    }
    let send_btn = js(r#"
      const b = [...(modal()?.querySelectorAll('button,[role=button]') || [])].filter(vis)
        .find(b => !b.disabled && b.getAttribute('aria-disabled') !== 'true'
                && /^send\b/i.test((b.innerText || b.getAttribute('aria-label') || '').trim()));
      return b ? at(b) : '';"#);
    let Some(b) = wait_for(ctx, &send_btn, 15, 200).await else {
        tlog!("share_card: dialog after selecting: {}", describe().await);
        return Err(err("TikTok's Send button did not appear"));
    };
    click(ctx, &b).await.map_err(err)?;
    // From here on it may have been sent: never fall back or retry.
    let done = js(r#"
      const m = modal();
      const pending = m && [...m.querySelectorAll('button,[role=button]')].filter(vis)
        .some(b => /^send\b/i.test((b.innerText || '').trim()) && !b.disabled);
      const ticked = m ? rows().filter(r => r.cb.checked).length : 0;
      return (!pending || !ticked) ? JSON.stringify({x: 0, y: 0}) : '';"#);
    if wait_for(ctx, &done, 25, 200).await.is_some() {
        close(ctx).await;
        Ok(())
    } else {
        tlog!("share_card: dialog after Send: {}", describe().await);
        Err(SendError { msg: "pressed Send but couldn't confirm it went through".into(), sent_maybe: true })
    }
}
