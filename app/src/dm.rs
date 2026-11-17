//! Direct messages, drawn natively but backed by TikTok's own messages page
//! running in a hidden tab of the browser bridge. TikTok's messaging protocol
//! is not practical to reimplement, so this reads the rendered conversation
//! list / chat from that page and sends by typing into its input box with
//! real keyboard input.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{glib, pango};
use serde_json::{json, Value};

use crate::ctx::Ctx;
use crate::icons;
use crate::images;
use crate::model::{s, Item};

const TAB: &str = "dm";
const URL: &str = "https://www.tiktok.com/messages";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conversation {
    pub index: i64,
    pub name: String,
    pub preview: String,
    pub time: String,
    pub avatar: String,
}

thread_local! {
    static RECENT_CONVERSATIONS: RefCell<Vec<Conversation>> = const { RefCell::new(Vec::new()) };
}

pub fn cached_conversations() -> Vec<Conversation> {
    RECENT_CONVERSATIONS.with(|c| c.borrow().clone())
}

pub fn update_cached_conversations(convs: Vec<Conversation>) {
    if !convs.is_empty() {
        RECENT_CONVERSATIONS.with(|c| *c.borrow_mut() = convs);
    }
}

/// Fetch recent conversations from the TikTok messages page via the bridge.
/// Uses cached conversations if available; otherwise ensures the dm tab is open
/// and polls for the conversation list.
pub async fn fetch_conversations(ctx: &Ctx) -> Result<Vec<Conversation>, String> {
    let cached = cached_conversations();
    if !cached.is_empty() {
        return Ok(cached);
    }
    if !ctx.logged_in() {
        return Ok(Vec::new());
    }
    let path = exec(ctx, "location.pathname").await.unwrap_or(Value::Null);
    let on_messages = path.as_str().map(|p| p.starts_with("/messages")).unwrap_or(false);
    if !on_messages {
        ctx.bridge.aux(json!({"op": "open", "tab": TAB, "url": URL})).await?;
    }
    for _ in 0..12 {
        pause(300).await;
        if let Ok(Value::Array(rows)) = exec(ctx, LIST_JS).await {
            if !rows.is_empty() {
                let convs: Vec<Conversation> = rows
                    .iter()
                    .map(|r| Conversation {
                        index: r.get("i").and_then(Value::as_i64).unwrap_or(0),
                        name: s(r, "name"),
                        preview: s(r, "preview"),
                        time: s(r, "time"),
                        avatar: s(r, "avatar"),
                    })
                    .collect();
                update_cached_conversations(convs.clone());
                return Ok(convs);
            }
        }
    }
    Ok(Vec::new())
}

fn select_conversation_js(index: Option<i64>, name: &str) -> String {
    let index_expr = match index {
        Some(i) => format!("{i}"),
        None => "-1".to_string(),
    };
    let name_json = serde_json::to_string(name).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(() => {{
  let it = null;
  const idx = {index_expr};
  const all = [...document.querySelectorAll('[data-e2e="dm-new-conversation-item"]')];
  if (idx >= 0 && idx < all.length) {{
    it = all[idx];
  }}
  if (!it && {name_json}) {{
    const want = {name_json}.toLowerCase().trim();
    it = all.find(el => {{
      const n = (el.querySelector('[data-e2e="dm-new-conversation-nickname"]')?.innerText || '').toLowerCase().trim();
      return n === want;
    }});
  }}
  if (!it) return '';
  it.scrollIntoView({{ block: 'center' }});
  const r = it.getBoundingClientRect();
  return JSON.stringify({{ x: r.left + r.width / 3, y: r.top + r.height / 2 }});
}})()"#
    )
}

/// Send a post's share URL (and optional note) to a conversation via TikTok's messages page.
pub async fn send_video_message(
    ctx: &Ctx,
    conversation_index: Option<i64>,
    recipient_name: &str,
    share_url: &str,
    note: Option<&str>,
) -> Result<(), String> {
    let path = exec(ctx, "location.pathname").await.unwrap_or(Value::Null);
    let on_messages = path.as_str().map(|p| p.starts_with("/messages")).unwrap_or(false);
    if !on_messages {
        ctx.bridge.aux(json!({"op": "open", "tab": TAB, "url": URL})).await?;
        for _ in 0..12 {
            pause(300).await;
            if let Ok(Value::Array(rows)) = exec(ctx, LIST_JS).await {
                if !rows.is_empty() {
                    break;
                }
            }
        }
    }

    let mut selected = false;
    for _ in 0..10 {
        let js = select_conversation_js(conversation_index, recipient_name);
        if let Ok(at) = exec(ctx, &js).await {
            if at.get("x").is_some() {
                click_at(ctx, &at).await?;
                selected = true;
                break;
            }
        }
        pause(250).await;
    }
    if !selected {
        return Err(format!("Could not locate conversation with {recipient_name}"));
    }

    pause(350).await;
    let mut editor_at = Value::Null;
    for _ in 0..12 {
        if let Ok(at) = exec(ctx, EDITOR_JS).await {
            if at.get("x").is_some() {
                editor_at = at;
                break;
            }
        }
        pause(200).await;
    }
    if editor_at.is_null() {
        return Err(format!("Message input for {recipient_name} is not available"));
    }

    click_at(ctx, &editor_at).await?;
    pause(150).await;
    let text_now = || async { exec(ctx, EDITOR_TEXT_JS).await.ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default() };
    ctx.bridge.aux(json!({"op": "type", "tab": TAB, "text": share_url})).await?;
    pause(150).await;
    let mut typed = text_now().await;
    if !typed.contains(share_url) {
        // Focus can lag the click: once more.
        tlog!("dm: input box holds {typed:?} after typing; retrying");
        click_at(ctx, &editor_at).await?;
        pause(300).await;
        if !text_now().await.contains(share_url) {
            ctx.bridge.aux(json!({"op": "type", "tab": TAB, "text": share_url})).await?;
            pause(200).await;
        }
        typed = text_now().await;
    }
    if !typed.contains(share_url) {
        tlog!("dm: input box holds {typed:?}; giving up");
        return Err("couldn't type into TikTok's message box".into());
    }
    ctx.bridge.aux(json!({"op": "key", "tab": TAB, "key": "Enter"})).await?;
    // Sent once TikTok clears the input box.
    let mut cleared = false;
    for _ in 0..15 {
        pause(200).await;
        let now = exec(ctx, EDITOR_TEXT_JS).await.ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        if !now.contains(share_url) {
            cleared = true;
            break;
        }
    }
    if !cleared {
        return Err("TikTok didn't send the message".into());
    }

    if let Some(note) = note.filter(|n| !n.trim().is_empty()) {
        pause(300).await;
        if let Ok(at) = exec(ctx, EDITOR_JS).await {
            if at.get("x").is_some() {
                let _ = click_at(ctx, &at).await;
                pause(120).await;
                let _ = ctx.bridge.aux(json!({"op": "type", "tab": TAB, "text": note.trim()})).await;
                pause(120).await;
                let _ = ctx.bridge.aux(json!({"op": "key", "tab": TAB, "key": "Enter"})).await;
            }
        }
    }

    Ok(())
}

/// Conversation list as JSON: [{i, name, preview, time, avatar}].
const LIST_JS: &str = r#"(() => {
  const t = (e) => (e ? (e.innerText || '').trim() : '');
  return JSON.stringify([...document.querySelectorAll('[data-e2e="dm-new-conversation-item"]')].map((it, i) => ({
    i,
    name: t(it.querySelector('[data-e2e="dm-new-conversation-nickname"]')),
    preview: t(it.querySelector('[class*="SpanInfoExtract"]')),
    time: t(it.querySelector('[class*="SpanInfoTime"]')),
    avatar: (it.querySelector('img') || {}).src || '',
  })));
})()"#;

/// The open chat as JSON: {name, uniqueId, items: [...]}.
const CHAT_JS: &str = r#"(() => {
  const box = document.querySelector('[data-e2e="dm-new-chatbox"]');
  if (!box) return JSON.stringify({ none: true });
  const t = (e) => (e ? (e.innerText || '').trim() : '');
  const fiberId = (el) => {
    try {
      const k = Object.keys(el).find((k) => k.startsWith('__reactFiber'));
      let f = el[k];
      for (let d = 0; f && d < 10; d++, f = f.return) {
        const p = f.memoizedProps;
        if (p && p.itemId) return String(p.itemId);
      }
    } catch (e) {}
    return '';
  };
  const items = [];
  box.querySelectorAll('[data-e2e="dm-new-time-separator"],[data-e2e="dm-new-chat-item"]').forEach((el) => {
    if (el.getAttribute('data-e2e') === 'dm-new-time-separator') return items.push({ t: 'time', text: t(el) });
    const h = el.querySelector('[class*="DivMessageHorizontalContainer"]');
    const mine = !!h && getComputedStyle(h).flexDirection === 'row-reverse';
    const av = el.querySelector('[data-e2e="chat-avatar"] img');
    const avatar = av ? av.src || '' : '';
    const text = el.querySelector('[data-e2e="dm-new-message-text"]');
    const vid = el.querySelector('[data-e2e="dm-new-shared-video"]');
    if (text) return items.push({ t: 'text', mine, avatar, text: t(text) });
    if (vid) {
      const img = vid.querySelector('img');
      return items.push({ t: 'video', mine, avatar, cover: img ? img.src || '' : '', author: t(vid).split('\n')[0], itemId: fiberId(vid) });
    }
    const img = el.querySelector('[class*="Message"] img:not([class*="Avatar"])');
    items.push({ t: 'other', mine, avatar, text: t(h).slice(0, 300), cover: img ? img.src || '' : '' });
  });
  return JSON.stringify({
    name: t(box.querySelector('[data-e2e="dm-new-chat-nickname"]')),
    uniqueId: t(box.querySelector('[data-e2e="chat-uniqueid"]')),
    items,
  });
})()"#;

/// Centre of the message input box.
const EDITOR_JS: &str = r#"(() => {
  const e = document.querySelector('[data-e2e="dm-new-input-editor"] [contenteditable="true"], [data-e2e="message-input-area"] [contenteditable="true"]');
  if (!e) return '';
  const r = e.getBoundingClientRect();
  return JSON.stringify({ x: r.left + Math.min(r.width / 2, 60), y: r.top + r.height / 2 });
})()"#;

/// Current text of the message input box, as a JSON string.
const EDITOR_TEXT_JS: &str = r#"(() => {
  const e = document.querySelector('[data-e2e="dm-new-input-editor"] [contenteditable="true"], [data-e2e="message-input-area"] [contenteditable="true"]');
  return JSON.stringify(e ? (e.innerText || '') : '');
})()"#;

fn conversation_rect_js(i: i64) -> String {
    format!(
        r#"(() => {{
  const it = document.querySelectorAll('[data-e2e="dm-new-conversation-item"]')[{i}];
  if (!it) return '';
  it.scrollIntoView({{ block: 'center' }});
  const r = it.getBoundingClientRect();
  return JSON.stringify({{ x: r.left + r.width / 3, y: r.top + r.height / 2 }});
}})()"#
    )
}

async fn pause(ms: u64) {
    glib::timeout_future(Duration::from_millis(ms)).await;
}

async fn exec(ctx: &Ctx, js: &str) -> Result<Value, String> {
    let out = ctx.bridge.aux(json!({"op": "exec", "tab": TAB, "js": js})).await?;
    Ok(serde_json::from_str(&out).unwrap_or(Value::Null))
}

async fn click_at(ctx: &Ctx, at: &Value) -> Result<(), String> {
    let (Some(x), Some(y)) = (at.get("x").and_then(Value::as_f64), at.get("y").and_then(Value::as_f64)) else {
        return Err("element not found on TikTok's page".into());
    };
    ctx.bridge.aux(json!({"op": "click", "tab": TAB, "x": x, "y": y})).await.map(|_| ())
}

fn header(ctx: &Rc<Ctx>, title: &str) -> (gtk::CenterBox, gtk::Label) {
    let bar = gtk::CenterBox::new();
    bar.add_css_class("ttu-dm-bar");
    let back = icons::button("back", "#ffffff", 24, "Back (Esc)");
    let c = ctx.clone();
    back.connect_clicked(move |_| c.pop());
    bar.set_start_widget(Some(&back));
    let l = gtk::Label::new(Some(title));
    l.add_css_class("ttu-page-title");
    l.set_ellipsize(pango::EllipsizeMode::End);
    bar.set_center_widget(Some(&l));
    (bar, l)
}

fn status_label() -> gtk::Label {
    let l = gtk::Label::new(None);
    l.add_css_class("ttu-status");
    l.set_wrap(true);
    l.set_justify(gtk::Justification::Center);
    l.set_margin_top(40);
    l.set_margin_start(24);
    l.set_margin_end(24);
    l
}

// ------------------------------------------------------------------ chat

fn bubble(ctx: &Rc<Ctx>, m: &Value) -> gtk::Widget {
    let kind = s(m, "t");
    if kind == "time" {
        let l = gtk::Label::new(Some(&s(m, "text")));
        l.add_css_class("ttu-dm-time");
        l.set_margin_top(8);
        l.set_margin_bottom(4);
        return l.upcast();
    }
    let mine = m.get("mine").and_then(Value::as_bool).unwrap_or(false);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_margin_start(10);
    row.set_margin_end(10);
    row.set_halign(if mine { gtk::Align::End } else { gtk::Align::Start });
    if !mine {
        let av = images::avatar(&s(m, "avatar"), 30, "");
        av.set_valign(gtk::Align::End);
        row.append(&av);
    }
    let content: gtk::Widget = if kind == "video" || (kind == "other" && !s(m, "cover").is_empty()) {
        let card = gtk::Button::new();
        card.add_css_class("ttu-dm-card");
        card.set_focus_on_click(false);
        let ov = gtk::Overlay::new();
        let pic = gtk::Picture::new();
        pic.set_content_fit(gtk::ContentFit::Cover);
        pic.set_can_shrink(true);
        pic.set_size_request(150, 220);
        pic.set_overflow(gtk::Overflow::Hidden);
        images::into_picture(&pic, &s(m, "cover"), 480);
        ov.set_child(Some(&pic));
        if kind == "video" {
            let play = icons::image("play", "rgba(255,255,255,0.9)", 34);
            play.set_halign(gtk::Align::Center);
            play.set_valign(gtk::Align::Center);
            play.add_css_class("ttu-shadow");
            ov.add_overlay(&play);
            let who = gtk::Label::new(Some(&format!("@{}", s(m, "author").trim_start_matches('@'))));
            who.add_css_class("ttu-rail-count");
            who.set_halign(gtk::Align::Start);
            who.set_valign(gtk::Align::End);
            who.set_margin_start(6);
            who.set_margin_bottom(5);
            who.set_ellipsize(pango::EllipsizeMode::End);
            ov.add_overlay(&who);
            let (c, id) = (ctx.clone(), s(m, "itemId"));
            card.connect_clicked(move |_| open_video(&c, &id));
        }
        card.set_child(Some(&ov));
        card.upcast()
    } else {
        let text = s(m, "text");
        let l = gtk::Label::new(Some(if text.is_empty() { "[unsupported message]" } else { &text }));
        l.set_wrap(true);
        l.set_wrap_mode(pango::WrapMode::WordChar);
        l.set_max_width_chars(28);
        l.set_xalign(0.0);
        l.set_selectable(true);
        l.add_css_class("ttu-dm-bubble");
        l.add_css_class(if mine { "mine" } else { "theirs" });
        l.upcast()
    };
    row.append(&content);
    row.upcast()
}

fn open_video(ctx: &Rc<Ctx>, item_id: &str) {
    if item_id.is_empty() {
        ctx.toast("Can't open this video here");
        return;
    }
    let (ctx, id) = (ctx.clone(), item_id.to_string());
    glib::spawn_future_local(async move {
        let r = ctx.bridge.get("/api/item/detail/", json!({"itemId": id, "from_page": "video"})).await;
        let item = r
            .ok()
            .and_then(|v| v.get("itemInfo").and_then(|i| i.get("itemStruct")).and_then(Item::from_json));
        match item {
            Some(item) => crate::feed::push_feed(&ctx, "Video", vec![item], 0, None),
            None => ctx.toast("This video is unavailable"),
        }
    });
}

fn open_chat(ctx: &Rc<Ctx>, title: &str) {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("ttu-surface");
    let (bar, title_label) = header(ctx, title);
    root.append(&bar);

    let list = gtk::Box::new(gtk::Orientation::Vertical, 6);
    list.set_margin_top(8);
    list.set_margin_bottom(8);
    list.set_valign(gtk::Align::End);
    let status = status_label();
    status.set_text("Loading…");
    let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
    inner.append(&status);
    inner.append(&list);
    let sw = gtk::ScrolledWindow::new();
    sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    sw.set_vexpand(true);
    sw.set_child(Some(&inner));
    root.append(&sw);

    let input = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    input.add_css_class("ttu-dm-input");
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("Send a message…"));
    entry.set_hexpand(true);
    let send = icons::button("send", "#fe2c55", 22, "Send");
    input.append(&entry);
    input.append(&send);
    root.append(&input);

    // Send: focus TikTok's own input box, type, press Enter.
    let sending = Rc::new(Cell::new(false));
    let do_send: Rc<dyn Fn()> = {
        let (ctx, entry, sending) = (ctx.clone(), entry.clone(), sending.clone());
        Rc::new(move || {
            let text = entry.text().trim().to_string();
            if text.is_empty() || sending.replace(true) {
                return;
            }
            let (ctx, entry, sending) = (ctx.clone(), entry.clone(), sending.clone());
            glib::spawn_future_local(async move {
                let r: Result<(), String> = async {
                    let at = exec(&ctx, EDITOR_JS).await?;
                    click_at(&ctx, &at).await?;
                    pause(150).await;
                    ctx.bridge.aux(json!({"op": "type", "tab": TAB, "text": text})).await?;
                    pause(120).await;
                    ctx.bridge.aux(json!({"op": "key", "tab": TAB, "key": "Enter"})).await?;
                    Ok(())
                }
                .await;
                sending.set(false);
                match r {
                    Ok(()) => entry.set_text(""),
                    Err(e) => ctx.toast(&format!("Couldn't send: {e}")),
                }
            });
        })
    };
    let d = do_send.clone();
    entry.connect_activate(move |_| d());
    send.connect_clicked(move |_| do_send());

    // Keep the view in sync with the page.
    let alive = Rc::new(Cell::new(true));
    {
        let (ctx, alive) = (ctx.clone(), alive.clone());
        let (list, status, sw, title_label, page) = (
            list.downgrade(),
            status.downgrade(),
            sw.downgrade(),
            title_label.downgrade(),
            root.downgrade(),
        );
        glib::spawn_future_local(async move {
            let mut last = String::new();
            let mut empty_polls = 0;
            while alive.get() {
                let (Some(list), Some(p)) = (list.upgrade(), page.upgrade()) else { break };
                if p.root().is_none() {
                    break;
                }
                if p.is_mapped() {
                    match exec(&ctx, CHAT_JS).await {
                        Ok(v) => {
                            let items = v.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
                            let sig = serde_json::to_string(&items).unwrap_or_default();
                            if !items.is_empty() && sig != last {
                                last = sig;
                                while let Some(c) = list.first_child() {
                                    list.remove(&c);
                                }
                                for m in &items {
                                    list.append(&bubble(&ctx, m));
                                }
                                if let Some(st) = status.upgrade() {
                                    st.set_visible(false);
                                }
                                let name = s(&v, "name");
                                if let (Some(t), false) = (title_label.upgrade(), name.is_empty()) {
                                    t.set_text(&name);
                                }
                                // Jump to the newest message once it is laid out.
                                let sw = sw.clone();
                                glib::timeout_add_local_once(Duration::from_millis(80), move || {
                                    if let Some(sw) = sw.upgrade() {
                                        let a = sw.vadjustment();
                                        a.set_value(a.upper() - a.page_size());
                                    }
                                });
                            } else if items.is_empty() {
                                empty_polls += 1;
                                if empty_polls == 6 {
                                    if let Some(st) = status.upgrade() {
                                        st.set_text("No messages yet");
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if let Some(st) = status.upgrade() {
                                st.set_visible(true);
                                st.set_text(&format!("Couldn't read messages\n{e}"));
                            }
                        }
                    }
                }
                pause(2000).await;
            }
        });
    }
    {
        let alive = alive.clone();
        root.connect_unrealize(move |w| {
            let (alive, w) = (alive.clone(), w.downgrade());
            glib::idle_add_local_once(move || {
                if w.upgrade().map(|w| w.root().is_none()).unwrap_or(true) {
                    alive.set(false);
                }
            });
        });
    }
    ctx.push(title, &root);
}

// ------------------------------------------------------------------ list

/// Push the Messages screen.
pub fn open(ctx: &Rc<Ctx>) {
    if !ctx.require_login() {
        return;
    }
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("ttu-surface");
    let (bar, _) = header(ctx, "Messages");
    let web = icons::button("browser", "#ffffff", 22, "Open TikTok's web chat");
    let c = ctx.clone();
    web.connect_clicked(move |_| c.bridge.show(Some(URL)));
    bar.set_end_widget(Some(&web));
    root.append(&bar);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("ttu-list");
    let status = status_label();
    status.set_text("Loading conversations…");
    let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
    inner.append(&list);
    inner.append(&status);
    let sw = gtk::ScrolledWindow::new();
    sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    sw.set_vexpand(true);
    sw.set_child(Some(&inner));
    root.append(&sw);

    // Names of the rows currently shown, by position.
    let names: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let (ctx, names) = (ctx.clone(), names.clone());
        list.connect_row_activated(move |_, row| {
            let i = row.index().max(0) as i64;
            let title = names.borrow().get(i as usize).cloned().unwrap_or_else(|| "Chat".into());
            let ctx = ctx.clone();
            glib::spawn_future_local(async move {
                let r: Result<(), String> = async {
                    let at = exec(&ctx, &conversation_rect_js(i)).await?;
                    click_at(&ctx, &at).await
                }
                .await;
                match r {
                    Ok(()) => open_chat(&ctx, &title),
                    Err(e) => ctx.toast(&format!("Couldn't open the chat: {e}")),
                }
            });
        });
    }

    // Refresh only while this page is the one on screen.
    let alive = Rc::new(Cell::new(true));
    {
        let (ctx, alive, names) = (ctx.clone(), alive.clone(), names.clone());
        let (list, status, page) = (list.downgrade(), status.downgrade(), root.downgrade());
        glib::spawn_future_local(async move {
            if let Err(e) = ctx.bridge.aux(json!({"op": "open", "tab": TAB, "url": URL})).await {
                if let Some(st) = status.upgrade() {
                    st.set_text(if e == "unsupported" {
                        "Native messages need the browser helper.\nUse the button at the top right for TikTok's web chat."
                    } else {
                        "Couldn't open messages"
                    });
                }
                return;
            }
            let mut last = String::new();
            let mut tries = 0;
            while alive.get() {
                let (Some(list), Some(p)) = (list.upgrade(), page.upgrade()) else { break };
                if p.root().is_none() {
                    break;
                }
                if p.is_mapped() {
                    if let Ok(Value::Array(rows)) = exec(&ctx, LIST_JS).await {
                        let sig = serde_json::to_string(&rows).unwrap_or_default();
                        if !rows.is_empty() && sig != last {
                            last = sig;
                            list.remove_all();
                            let mut n = Vec::new();
                            let mut convs = Vec::new();
                            for r in &rows {
                                let name = s(r, "name");
                                let preview = s(r, "preview");
                                let time = s(r, "time");
                                let avatar = s(r, "avatar");
                                let idx = r.get("i").and_then(Value::as_i64).unwrap_or(0);
                                convs.push(Conversation {
                                    index: idx,
                                    name: name.clone(),
                                    preview: preview.clone(),
                                    time: time.clone(),
                                    avatar: avatar.clone(),
                                });
                                let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                                row.set_margin_top(9);
                                row.set_margin_bottom(9);
                                row.set_margin_start(14);
                                row.set_margin_end(14);
                                row.append(&images::avatar(&avatar, 48, &name));
                                let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
                                col.set_valign(gtk::Align::Center);
                                col.set_hexpand(true);
                                let nl = gtk::Label::new(Some(&name));
                                nl.set_xalign(0.0);
                                nl.set_ellipsize(pango::EllipsizeMode::End);
                                nl.add_css_class("ttu-dm-name");
                                let pl = gtk::Label::new(Some(&preview.replace('\n', " ")));
                                pl.set_xalign(0.0);
                                pl.set_ellipsize(pango::EllipsizeMode::End);
                                pl.add_css_class("dim-label");
                                col.append(&nl);
                                col.append(&pl);
                                row.append(&col);
                                let tl = gtk::Label::new(Some(&time));
                                tl.add_css_class("ttu-dm-time");
                                tl.set_valign(gtk::Align::Center);
                                row.append(&tl);
                                list.append(&row);
                                n.push(name);
                            }
                            update_cached_conversations(convs);
                            *names.borrow_mut() = n;
                            if let Some(st) = status.upgrade() {
                                st.set_visible(false);
                            }
                        } else if rows.is_empty() {
                            tries += 1;
                            if tries == 8 {
                                if let Some(st) = status.upgrade() {
                                    st.set_text("No conversations");
                                }
                            }
                        }
                    }
                }
                pause(if last.is_empty() { 700 } else { 4000 }).await;
            }
            // Leaving Messages: stop running TikTok's page.
            let _ = ctx.bridge.aux(json!({"op": "close", "tab": TAB})).await;
        });
    }
    // The page is gone for good once it is unrealized while off the stack.
    {
        let alive = alive.clone();
        root.connect_unrealize(move |w| {
            let (alive, w) = (alive.clone(), w.downgrade());
            glib::idle_add_local_once(move || {
                if w.upgrade().map(|w| w.root().is_none()).unwrap_or(true) {
                    alive.set(false);
                }
            });
        });
    }
    ctx.push("Messages", &root);
}
