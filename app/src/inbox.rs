//! Inbox: activity notifications, plus a shortcut to direct messages (which
//! open in TikTok's own web UI inside the bridge window).

use std::rc::Rc;

use adw::prelude::*;
use gtk::{glib, pango};
use serde_json::{json, Value};

use crate::bridge::Event;
use crate::ctx::Ctx;
use crate::icons;
use crate::images;
use crate::model::{ago, n, now_unix, s, Author};

struct Notice {
    user: Option<Author>,
    text: String,
    time: i64,
    thumb: String,
}

/// Depth-first search for the first object that looks like a user.
fn find_user(v: &Value, depth: u32) -> Option<Author> {
    if depth > 5 {
        return None;
    }
    match v {
        Value::Object(m) => {
            if m.contains_key("nickname") && (m.contains_key("unique_id") || m.contains_key("uniqueId") || m.contains_key("uid")) {
                return Some(Author::from_json(v));
            }
            m.values().find_map(|x| find_user(x, depth + 1))
        }
        Value::Array(a) => a.iter().find_map(|x| find_user(x, depth + 1)),
        _ => None,
    }
}

fn find_cover(v: &Value, depth: u32) -> Option<String> {
    if depth > 6 {
        return None;
    }
    match v {
        Value::Object(m) => {
            for k in ["cover", "origin_cover", "dynamic_cover"] {
                if let Some(c) = m.get(k) {
                    let u = c
                        .get("url_list")
                        .and_then(Value::as_array)
                        .and_then(|a| a.iter().find_map(|x| x.as_str().map(String::from)))
                        .or_else(|| c.as_str().map(String::from));
                    if let Some(u) = u.filter(|u| !u.is_empty()) {
                        return Some(u);
                    }
                }
            }
            m.values().find_map(|x| find_cover(x, depth + 1))
        }
        Value::Array(a) => a.iter().find_map(|x| find_cover(x, depth + 1)),
        _ => None,
    }
}

/// The first user in a `from_user` / `from_users` value (object or array).
fn first_user(v: Option<&Value>) -> Option<Author> {
    match v? {
        Value::Array(a) => a.first().filter(|u| u.is_object()).map(Author::from_json),
        u @ Value::Object(_) => Some(Author::from_json(u)),
        _ => None,
    }
}

fn notice_from(v: &Value) -> Notice {
    // The payload lives under a key named after the kind of notice.
    let (kind, body) = ["digg", "comment", "follow", "at", "template_notice", "announcement", "vote", "duet", "repost"]
        .iter()
        .find_map(|k| v.get(*k).filter(|b| b.is_object()).map(|b| (*k, b)))
        .unwrap_or(("", v));
    let time = n(v, "create_time");

    // System-rendered notices carry their own text, actor and image.
    if kind == "template_notice" {
        let null = Value::Null;
        let nt = body.get("notice").unwrap_or(&null);
        let title = nt.get("title").unwrap_or(&null);
        let others = n(title, "merge_count") - 1;
        let mut text = s(nt, "content");
        if text.is_empty() {
            text = "sent you a notification".into();
        }
        if others > 0 {
            text = format!("and {others} other{} {text}", if others == 1 { "" } else { "s" });
        }
        let thumb = nt.get("image_url").and_then(|i| find_cover(&serde_json::json!({ "cover": i }), 0)).unwrap_or_default();
        return Notice { user: first_user(title.get("from_users")), text, time, thumb };
    }

    let comment = body.get("comment");
    let comment_text = comment.map(|c| s(c, "text")).filter(|t| !t.is_empty()).unwrap_or_default();
    // Who did it: the explicit sender, else the comment's author. Never fall
    // back to the post (its author is the account owner).
    let user = first_user(body.get("from_user"))
        .or_else(|| first_user(comment.and_then(|c| c.get("user"))))
        .or_else(|| if body.get("aweme").is_none() { find_user(body, 0) } else { None });
    let others = n(body, "merge_count") - 1;
    let mut text = match kind {
        "digg" if comment_text.is_empty() => "liked your video".to_string(),
        "digg" => format!("liked your comment: {comment_text}"),
        "comment" if !comment_text.is_empty() => format!("commented: {comment_text}"),
        "comment" => "commented on your video".to_string(),
        "follow" => "started following you".to_string(),
        "at" => "mentioned you".to_string(),
        "duet" => "made a duet with you".to_string(),
        "repost" => "reposted your video".to_string(),
        "announcement" => {
            let t = [s(body, "title"), s(body, "content")].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>();
            if t.is_empty() { "Announcement".into() } else { t.join(" — ") }
        }
        _ => {
            let t = [s(v, "content"), s(v, "title"), s(body, "content"), s(body, "title")]
                .into_iter()
                .find(|x| !x.is_empty());
            t.unwrap_or_else(|| "sent you a notification".into())
        }
    };
    if others > 0 && user.is_some() {
        text = format!("and {others} other{} {text}", if others == 1 { "" } else { "s" });
    }
    let thumb = body.get("aweme").and_then(|a| find_cover(a, 0)).unwrap_or_default();
    Notice { user, text, time, thumb }
}

thread_local! {
    static RECENT_USERS: std::cell::RefCell<Vec<Author>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn recent_users() -> Vec<Author> {
    RECENT_USERS.with(|u| u.borrow().clone())
}

pub fn remember_user(u: Author) {
    if u.unique_id.is_empty() {
        return;
    }
    RECENT_USERS.with(|users| {
        let mut list = users.borrow_mut();
        if !list.iter().any(|x| x.unique_id == u.unique_id) {
            list.push(u);
        }
    });
}

pub async fn fetch_recent_users(ctx: &Ctx) -> Result<Vec<Author>, String> {
    let cached = recent_users();
    if !cached.is_empty() {
        return Ok(cached);
    }
    if !ctx.logged_in() {
        return Ok(Vec::new());
    }
    let (notices, _, _) = fetch(ctx, 0).await?;
    let mut res = Vec::new();
    for nt in notices {
        if let Some(u) = nt.user {
            remember_user(u.clone());
            if !res.iter().any(|x: &Author| x.unique_id == u.unique_id) {
                res.push(u);
            }
        }
    }
    Ok(res)
}

/// Fetch a page of notifications. Returns (notices, next max_time, has_more).
async fn fetch(ctx: &Ctx, max_time: i64) -> Result<(Vec<Notice>, i64, bool), String> {
    let group = json!([{"count": 20, "is_mark_read": true, "group": 500, "max_time": max_time, "min_time": 0}]);
    let v = ctx.bridge.get("/api/notice/multi/", json!({"group_list": group.to_string()})).await?;
    crate::api::check(&v)?;
    let mut out = Vec::new();
    let mut next = 0;
    let mut more = false;
    if let Some(lists) = v.get("notice_lists").and_then(Value::as_array) {
        for l in lists {
            more |= n(l, "has_more") != 0;
            next = next.max(n(l, "max_time"));
            if let Some(items) = l.get("notice_list").and_then(Value::as_array) {
                out.extend(items.iter().map(notice_from));
            }
        }
    }
    for nt in &out {
        if let Some(ref u) = nt.user {
            remember_user(u.clone());
        }
    }
    Ok((out, next, more))
}

fn notice_row(ctx: &Rc<Ctx>, nt: &Notice) -> gtk::ListBoxRow {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.set_margin_top(9);
    row.set_margin_bottom(9);
    row.set_margin_start(14);
    row.set_margin_end(14);
    let name = nt.user.as_ref().map(|u| if u.nickname.is_empty() { u.unique_id.clone() } else { u.nickname.clone() });
    match &nt.user {
        Some(u) => row.append(&images::avatar(&u.avatar, 44, name.as_deref().unwrap_or(""))),
        None => {
            let ic = icons::image("inbox", "#ffffff", 26);
            ic.set_size_request(44, 44);
            row.append(&ic);
        }
    }
    let label = gtk::Label::new(None);
    let when = ago(nt.time, now_unix());
    let markup = format!(
        "{}{} <span alpha=\"55%\">{}</span>",
        name.map(|x| format!("<b>{}</b> ", glib::markup_escape_text(&x))).unwrap_or_default(),
        glib::markup_escape_text(&nt.text),
        glib::markup_escape_text(&when)
    );
    label.set_markup(&markup);
    label.set_wrap(true);
    label.set_wrap_mode(pango::WrapMode::WordChar);
    label.set_lines(3);
    label.set_ellipsize(pango::EllipsizeMode::End);
    label.set_xalign(0.0);
    label.set_hexpand(true);
    row.append(&label);
    if !nt.thumb.is_empty() {
        let pic = gtk::Picture::new();
        pic.set_content_fit(gtk::ContentFit::Cover);
        pic.set_can_shrink(true);
        pic.set_size_request(40, 54);
        pic.set_valign(gtk::Align::Center);
        pic.set_overflow(gtk::Overflow::Hidden);
        images::into_picture(&pic, &nt.thumb, 160);
        row.append(&pic);
    }
    let r = gtk::ListBoxRow::new();
    r.set_child(Some(&row));
    r.set_activatable(nt.user.is_some());
    if let Some(u) = nt.user.clone() {
        let c = ctx.clone();
        let click = gtk::GestureClick::new();
        click.connect_released(move |_, _, _, _| crate::profile::open(&c, &u));
        r.add_controller(click);
    }
    r
}

fn logged_out(ctx: &Rc<Ctx>) -> gtk::Widget {
    let page = adw::StatusPage::new();
    page.set_title("Inbox");
    page.set_description(Some("Log in to see likes, comments, new followers and messages."));
    let b = gtk::Button::with_label("Log in");
    b.add_css_class("pill");
    b.add_css_class("suggested-action");
    b.set_halign(gtk::Align::Center);
    let c = ctx.clone();
    b.connect_clicked(move |_| c.start_login());
    page.set_child(Some(&b));
    page.upcast()
}

fn logged_in(ctx: &Rc<Ctx>) -> gtk::Widget {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let title = gtk::Label::new(Some("Inbox"));
    title.add_css_class("ttu-page-title");
    title.set_margin_top(12);
    title.set_margin_bottom(8);
    root.append(&title);

    let messages = gtk::Button::new();
    let mb = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    mb.append(&icons::image("send", "#ffffff", 22));
    let ml = gtk::Label::new(Some("Messages"));
    ml.set_hexpand(true);
    ml.set_xalign(0.0);
    mb.append(&ml);
    let hint = gtk::Label::new(Some("Direct messages"));
    hint.add_css_class("dim-label");
    mb.append(&hint);
    messages.set_child(Some(&mb));
    messages.add_css_class("ttu-inbox-messages");
    messages.set_margin_start(12);
    messages.set_margin_end(12);
    messages.set_margin_bottom(8);
    let c = ctx.clone();
    messages.connect_clicked(move |_| crate::dm::open(&c));
    root.append(&messages);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("ttu-list");
    let status = gtk::Label::new(None);
    status.add_css_class("ttu-status");
    status.set_wrap(true);
    status.set_justify(gtk::Justification::Center);
    status.set_margin_top(40);
    status.set_margin_start(24);
    status.set_margin_end(24);
    let spinner = adw::Spinner::new();
    spinner.set_size_request(28, 28);
    spinner.set_margin_top(20);
    spinner.set_margin_bottom(20);
    let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
    inner.append(&list);
    inner.append(&spinner);
    inner.append(&status);
    let sw = gtk::ScrolledWindow::new();
    sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    sw.set_vexpand(true);
    sw.set_child(Some(&inner));
    root.append(&sw);

    // Pagination state: (next max_time, has_more, loading).
    let state = Rc::new(std::cell::Cell::new((0i64, true, false)));
    let load: Rc<dyn Fn()> = {
        let (ctx, list, status, spinner, state) = (ctx.clone(), list.clone(), status.clone(), spinner.clone(), state.clone());
        Rc::new(move || {
            let (max_time, more, loading) = state.get();
            if loading || !more {
                return;
            }
            state.set((max_time, more, true));
            spinner.set_visible(true);
            let (ctx, list, status, spinner, state) = (ctx.clone(), list.clone(), status.clone(), spinner.clone(), state.clone());
            glib::spawn_future_local(async move {
                let r = fetch(&ctx, max_time).await;
                spinner.set_visible(false);
                match r {
                    Ok((items, next, more)) => {
                        let got = !items.is_empty();
                        for nt in &items {
                            list.append(&notice_row(&ctx, nt));
                        }
                        state.set((next, more && got && next != max_time, false));
                        let empty = list.first_child().is_none();
                        status.set_visible(empty);
                        if empty {
                            status.set_text("No notifications yet");
                        }
                    }
                    Err(e) => {
                        state.set((max_time, false, false));
                        if list.first_child().is_none() {
                            status.set_visible(true);
                            status.set_text(&format!("Couldn't load notifications\n{e}"));
                        }
                    }
                }
            });
        })
    };
    let l = load.clone();
    sw.vadjustment().connect_value_changed(move |a| {
        if a.value() + a.page_size() >= a.upper() - 400.0 {
            l();
        }
    });
    load();
    root.upcast()
}

/// Content of the bottom-bar "Inbox" tab.
pub fn tab(ctx: &Rc<Ctx>) -> gtk::Widget {
    let holder = adw::Bin::new();
    holder.add_css_class("ttu-surface");
    let shown: Rc<std::cell::Cell<Option<bool>>> = Rc::new(std::cell::Cell::new(None));
    let rebuild: Rc<dyn Fn()> = {
        let (ctx, holder, shown) = (ctx.clone(), holder.downgrade(), shown.clone());
        Rc::new(move || {
            let Some(holder) = holder.upgrade() else { return };
            let li = ctx.logged_in();
            if shown.replace(Some(li)) == Some(li) {
                return;
            }
            holder.set_child(Some(&if li { logged_in(&ctx) } else { logged_out(&ctx) }));
        })
    };
    // Build lazily on first show; rebuild when the login state flips.
    let r = rebuild.clone();
    holder.connect_map(move |_| r());
    let (r, h) = (rebuild.clone(), holder.downgrade());
    ctx.bridge.subscribe_while(move |ev| {
        let Some(holder) = h.upgrade() else { return false };
        if let Event::Login(_) = ev {
            if holder.is_mapped() {
                r();
            }
        }
        true
    });
    holder.upcast()
}
