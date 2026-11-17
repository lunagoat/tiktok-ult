//! LIVE streams: a swipeable feed of live rooms, and single rooms opened
//! from profiles, with live chat polling.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{glib, pango};
use serde_json::{json, Value};

use crate::ctx::Ctx;
use crate::icons;
use crate::images;
use crate::model::{compact, n, s, Author};
use crate::pager::Pager;
use crate::player::Player;

const WEBCAST: &str = "https://webcast.tiktok.com";

#[derive(Clone, Debug, Default)]
struct Room {
    id: String,
    title: String,
    viewers: i64,
    owner: Author,
    cover: String,
    /// FLV pull URLs, best quality first.
    urls: Vec<String>,
    width: i64,
    height: i64,
}

fn url_of(v: Option<&Value>) -> String {
    v.and_then(|c| c.get("url_list"))
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find_map(|u| u.as_str().map(String::from)))
        .unwrap_or_default()
}

fn room_from(r: &Value) -> Option<Room> {
    let id = [s(r, "id_str"), s(r, "id")].into_iter().find(|x| !x.is_empty())?;
    let null = Value::Null;
    let o = r.get("owner").unwrap_or(&null);
    let owner = Author {
        id: [s(o, "id_str"), s(o, "id")].into_iter().find(|x| !x.is_empty()).unwrap_or_default(),
        unique_id: s(o, "display_id"),
        nickname: s(o, "nickname"),
        sec_uid: s(o, "sec_uid"),
        avatar: url_of(o.get("avatar_thumb")),
        avatar_large: url_of(o.get("avatar_medium")),
        room_id: id.clone(),
        ..Default::default()
    };
    let su = r.get("stream_url").unwrap_or(&null);
    let mut urls: Vec<String> = Vec::new();
    let mut push = |u: &str| {
        if !u.is_empty() && !urls.iter().any(|x| x == u) {
            urls.push(u.to_string());
        }
    };
    // Preferred source: the SDK's per-quality table (a JSON string).
    let stream_data = su
        .get("live_core_sdk_data")
        .and_then(|d| d.get("pull_data"))
        .and_then(|d| d.get("stream_data"))
        .and_then(Value::as_str)
        .and_then(|t| serde_json::from_str::<Value>(t).ok());
    if let Some(data) = stream_data.as_ref().and_then(|d| d.get("data")) {
        for q in ["origin", "uhd_60", "hd_60", "hd", "sd", "ld"] {
            if let Some(m) = data.get(q).and_then(|x| x.get("main")) {
                push(&s(m, "flv"));
            }
        }
    }
    if let Some(map) = su.get("flv_pull_url").and_then(Value::as_object) {
        for q in ["FULL_HD1", "HD1", "SD2", "SD1"] {
            if let Some(u) = map.get(q).and_then(Value::as_str) {
                push(u);
            }
        }
        for u in map.values().filter_map(Value::as_str) {
            push(u);
        }
    }
    push(&s(su, "rtmp_pull_url"));
    Some(Room {
        id,
        title: s(r, "title"),
        viewers: n(r, "user_count"),
        owner,
        cover: url_of(r.get("cover")),
        urls,
        width: n(su, "stream_size_width"),
        height: n(su, "stream_size_height"),
    })
}

/// One page of recommended live rooms. Returns (rooms, next max_time).
async fn fetch_feed(ctx: &Ctx, max_time: i64) -> Result<(Vec<Room>, i64), String> {
    let v = ctx
        .bridge
        .get_base(
            WEBCAST,
            "/webcast/feed/",
            json!({
                "channel_id": 86, "content_type": 0, "cpu_number": 8, "device_type": "web_h265",
                "is_non_personalized": 0, "max_time": max_time, "req_from": "pc_web_suggested_host",
            }),
        )
        .await?;
    crate::api::check(&v)?;
    let rooms = v
        .get("data")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|e| e.get("data").and_then(room_from)).collect())
        .unwrap_or_default();
    let next = v.get("extra").map(|e| n(e, "max_time")).unwrap_or(0);
    Ok((rooms, next))
}

async fn fetch_room(ctx: &Ctx, room_id: &str) -> Result<Room, String> {
    let v = ctx.bridge.get_base(WEBCAST, "/webcast/room/info/", json!({"room_id": room_id})).await?;
    crate::api::check(&v)?;
    let data = v.get("data").ok_or("room not found")?;
    if n(data, "status") == 4 {
        return Err("This LIVE has ended".into());
    }
    room_from(data).ok_or_else(|| "room not found".into())
}

// ------------------------------------------------------------------ view

struct LiveInner {
    ctx: Rc<Ctx>,
    root: gtk::Overlay,
    pager: Pager,
    status: gtk::Label,
    spinner: adw::Spinner,
    rooms: RefCell<Vec<Room>>,
    seen: RefCell<HashSet<String>>,
    pages: RefCell<HashMap<i32, Rc<LivePage>>>,
    max_time: Cell<i64>,
    paginated: bool,
    loading: Cell<bool>,
    exhausted: Cell<bool>,
    mapped: Cell<bool>,
}

#[derive(Clone)]
struct LiveView(Rc<LiveInner>);

impl LiveView {
    fn new(ctx: &Rc<Ctx>, paginated: bool) -> LiveView {
        let pager = Pager::new();
        let root = gtk::Overlay::new();
        root.add_css_class("ttu-feed");
        root.set_child(Some(&pager));

        let spinner = adw::Spinner::new();
        spinner.set_size_request(40, 40);
        spinner.set_halign(gtk::Align::Center);
        spinner.set_valign(gtk::Align::Center);
        spinner.set_can_target(false);
        root.add_overlay(&spinner);
        let status = gtk::Label::new(None);
        status.add_css_class("ttu-status");
        status.set_wrap(true);
        status.set_justify(gtk::Justification::Center);
        status.set_halign(gtk::Align::Center);
        status.set_valign(gtk::Align::Center);
        status.set_margin_start(32);
        status.set_margin_end(32);
        status.set_visible(false);
        status.set_can_target(false);
        root.add_overlay(&status);

        let back = icons::button("back", "#ffffff", 24, "Back (Esc)");
        back.add_css_class("ttu-shadow");
        back.set_halign(gtk::Align::Start);
        back.set_valign(gtk::Align::Start);
        back.set_margin_start(8);
        back.set_margin_top(8);
        let c = ctx.clone();
        back.connect_clicked(move |_| c.pop());
        root.add_overlay(&back);

        let view = LiveView(Rc::new(LiveInner {
            ctx: ctx.clone(),
            root,
            pager,
            status,
            spinner,
            rooms: RefCell::new(Vec::new()),
            seen: RefCell::new(HashSet::new()),
            pages: RefCell::new(HashMap::new()),
            max_time: Cell::new(0),
            paginated,
            loading: Cell::new(false),
            exhausted: Cell::new(!paginated),
            mapped: Cell::new(false),
        }));
        view.wire();
        view
    }

    fn weak(&self) -> Weak<LiveInner> {
        Rc::downgrade(&self.0)
    }

    fn wire(&self) {
        let i = &self.0;
        let w = self.weak();
        i.pager.set_factory(move |idx| {
            let Some(inner) = w.upgrade() else { return gtk::Box::new(gtk::Orientation::Vertical, 0).upcast() };
            let room = inner.rooms.borrow()[idx as usize].clone();
            let page = LivePage::new(&inner.ctx, room);
            let (pw, ph) = inner.pager.size();
            page.set_viewport(pw, ph);
            let root = page.root.clone();
            inner.pages.borrow_mut().insert(idx, page);
            root.upcast()
        });
        let w = self.weak();
        i.pager.connect_removed(move |idx| {
            if let Some(inner) = w.upgrade() {
                let page = inner.pages.borrow_mut().remove(&idx);
                if let Some(p) = page {
                    p.set_active(false);
                }
            }
        });
        let w = self.weak();
        i.pager.connect_changed(move |cur| {
            if let Some(inner) = w.upgrade() {
                let v = LiveView(inner);
                v.sync_active();
                if cur >= v.0.rooms.borrow().len() as i32 - 3 {
                    v.load_more();
                }
            }
        });
        let w = self.weak();
        i.pager.connect_resized(move |pw, ph| {
            if let Some(inner) = w.upgrade() {
                for p in inner.pages.borrow().values() {
                    p.set_viewport(pw, ph);
                }
            }
        });
        let w = self.weak();
        i.root.connect_map(move |_| {
            if let Some(inner) = w.upgrade() {
                inner.mapped.set(true);
                *inner.ctx.active_pager.borrow_mut() = Some(inner.pager.clone());
                LiveView(inner).sync_active();
            }
        });
        let w = self.weak();
        i.root.connect_unmap(move |_| {
            if let Some(inner) = w.upgrade() {
                inner.mapped.set(false);
                let mine = inner.ctx.active_pager.borrow().as_ref() == Some(&inner.pager);
                if mine {
                    *inner.ctx.active_pager.borrow_mut() = None;
                }
                LiveView(inner).sync_active();
            }
        });
    }

    fn sync_active(&self) {
        let i = &self.0;
        let cur = i.pager.current();
        let mapped = i.mapped.get();
        for (idx, p) in i.pages.borrow().iter() {
            if !mapped || *idx != cur {
                p.set_active(false);
            }
        }
        if mapped {
            if let Some(p) = i.pages.borrow().get(&cur) {
                p.set_active(true);
            }
        }
    }

    fn show_status(&self, text: Option<&str>) {
        self.0.spinner.set_visible(false);
        match text {
            Some(t) => {
                self.0.status.set_text(t);
                self.0.status.set_visible(true);
            }
            None => self.0.status.set_visible(false),
        }
    }

    fn set_rooms(&self, rooms: Vec<Room>) {
        let nrooms = rooms.len() as i32;
        *self.0.rooms.borrow_mut() = rooms;
        self.0.pager.reset(nrooms, 0);
        self.show_status(if nrooms == 0 { Some("No LIVE videos right now") } else { None });
    }

    fn load_more(&self) {
        let i = &self.0;
        if i.loading.get() || i.exhausted.get() {
            return;
        }
        i.loading.set(true);
        let w = self.weak();
        glib::spawn_future_local(async move {
            let Some(inner) = w.upgrade() else { return };
            let r = fetch_feed(&inner.ctx, inner.max_time.get()).await;
            inner.loading.set(false);
            let v = LiveView(inner);
            match r {
                Ok((rooms, next)) => {
                    v.0.max_time.set(next);
                    let mut added = 0;
                    {
                        let mut seen = v.0.seen.borrow_mut();
                        let mut all = v.0.rooms.borrow_mut();
                        for r in rooms {
                            if r.urls.is_empty() || !seen.insert(r.id.clone()) {
                                continue;
                            }
                            all.push(r);
                            added += 1;
                        }
                    }
                    if added == 0 {
                        v.0.exhausted.set(true);
                    }
                    let total = v.0.rooms.borrow().len() as i32;
                    v.show_status(if total == 0 { Some("No LIVE videos right now") } else { None });
                    v.0.pager.set_count(total);
                }
                Err(e) => {
                    if v.0.rooms.borrow().is_empty() {
                        v.show_status(Some(&format!("Couldn't load LIVE\n{e}")));
                    } else {
                        v.0.ctx.toast(&format!("Couldn't load more: {e}"));
                    }
                }
            }
        });
    }
}

struct LivePage {
    root: gtk::Overlay,
    ctx: Rc<Ctx>,
    room: Room,
    player: Player,
    picture: gtk::Picture,
    cover: gtk::Picture,
    spinner: adw::Spinner,
    ended: gtk::Label,
    chat: gtk::Box,
    /// Bumped to stop the running chat poll.
    chat_gen: Cell<u64>,
    active: Cell<bool>,
    url_idx: Cell<usize>,
}

impl LivePage {
    fn new(ctx: &Rc<Ctx>, room: Room) -> Rc<LivePage> {
        let root = gtk::Overlay::new();
        root.add_css_class("ttu-page");
        let player = Player::new(true);
        player.set_looping(false);
        player.set_audio_enabled(false);

        let picture = gtk::Picture::new();
        picture.set_paintable(player.paintable().as_ref());
        picture.set_can_shrink(true);
        picture.set_hexpand(true);
        picture.set_vexpand(true);
        root.set_child(Some(&picture));

        let cover = gtk::Picture::new();
        cover.set_can_shrink(true);
        cover.set_can_target(false);
        cover.set_content_fit(gtk::ContentFit::Cover);
        cover.add_css_class("ttu-live-cover");
        images::into_picture(&cover, &room.cover, 720);
        root.add_overlay(&cover);

        let spinner = adw::Spinner::new();
        spinner.set_size_request(40, 40);
        spinner.set_halign(gtk::Align::Center);
        spinner.set_valign(gtk::Align::Center);
        spinner.set_can_target(false);
        spinner.set_visible(false);
        root.add_overlay(&spinner);

        let ended = gtk::Label::new(Some("This LIVE has ended"));
        ended.add_css_class("ttu-status");
        ended.set_halign(gtk::Align::Center);
        ended.set_valign(gtk::Align::Center);
        ended.set_can_target(false);
        ended.set_visible(false);
        root.add_overlay(&ended);

        let shade = gtk::Box::new(gtk::Orientation::Vertical, 0);
        shade.add_css_class("ttu-shade");
        shade.set_valign(gtk::Align::End);
        shade.set_height_request(200);
        shade.set_can_target(false);
        root.add_overlay(&shade);

        // host chip (top, right of the back button)
        let name = if room.owner.nickname.is_empty() { room.owner.unique_id.clone() } else { room.owner.nickname.clone() };
        let chip = gtk::Button::new();
        let chip_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        chip_box.append(&images::avatar(&room.owner.avatar, 34, &name));
        let names = gtk::Box::new(gtk::Orientation::Vertical, 0);
        names.set_valign(gtk::Align::Center);
        let nl = gtk::Label::new(Some(&name));
        nl.set_xalign(0.0);
        nl.set_ellipsize(pango::EllipsizeMode::End);
        nl.set_max_width_chars(18);
        nl.add_css_class("ttu-live-name");
        let vl = gtk::Label::new(Some(&format!("{} watching", compact(room.viewers))));
        vl.set_xalign(0.0);
        vl.add_css_class("ttu-live-viewers");
        names.append(&nl);
        names.append(&vl);
        chip_box.append(&names);
        chip.set_child(Some(&chip_box));
        chip.add_css_class("ttu-live-chip");
        chip.set_halign(gtk::Align::Start);
        chip.set_valign(gtk::Align::Start);
        chip.set_margin_start(52);
        chip.set_margin_top(8);
        chip.set_focus_on_click(false);
        root.add_overlay(&chip);

        let badge = gtk::Label::new(Some("LIVE"));
        badge.add_css_class("ttu-live-badge");
        badge.set_halign(gtk::Align::End);
        badge.set_valign(gtk::Align::Start);
        badge.set_margin_end(12);
        badge.set_margin_top(14);
        badge.set_can_target(false);
        root.add_overlay(&badge);

        // Live chat: the most recent messages, bottom-left above the title.
        let chat = gtk::Box::new(gtk::Orientation::Vertical, 4);
        chat.add_css_class("ttu-live-chat");
        chat.set_halign(gtk::Align::Start);
        chat.set_valign(gtk::Align::End);
        chat.set_margin_start(10);
        chat.set_margin_end(70);
        chat.set_margin_bottom(if room.title.trim().is_empty() { 22 } else { 92 });
        chat.set_can_target(false);
        root.add_overlay(&chat);

        if !room.title.trim().is_empty() {
            let title = gtk::Label::new(Some(&room.title));
            title.set_wrap(true);
            title.set_wrap_mode(pango::WrapMode::WordChar);
            title.set_lines(3);
            title.set_ellipsize(pango::EllipsizeMode::End);
            title.set_xalign(0.0);
            title.add_css_class("ttu-desc");
            title.set_halign(gtk::Align::Fill);
            title.set_valign(gtk::Align::End);
            title.set_margin_start(12);
            title.set_margin_end(12);
            title.set_margin_bottom(20);
            title.set_can_target(false);
            root.add_overlay(&title);
        }

        let page = Rc::new(LivePage {
            root,
            ctx: ctx.clone(),
            room,
            player,
            picture,
            cover,
            spinner,
            ended,
            chat,
            chat_gen: Cell::new(0),
            active: Cell::new(false),
            url_idx: Cell::new(0),
        });

        let w = Rc::downgrade(&page);
        chip.connect_clicked(move |_| {
            if let Some(p) = w.upgrade() {
                crate::profile::open(&p.ctx, &p.room.owner);
            }
        });
        let w = Rc::downgrade(&page);
        page.player.on_first_frame(move || {
            if let Some(p) = w.upgrade() {
                p.cover.set_visible(false);
                p.spinner.set_visible(false);
            }
        });
        // App mute/volume (M key, mute button) reaches the stream too.
        let w = Rc::downgrade(&page);
        page.ctx.on_audio_change(move || {
            let Some(p) = w.upgrade() else { return false };
            if p.active.get() {
                p.player.set_muted(p.ctx.muted.get());
                p.player.set_volume(p.ctx.volume.get());
            }
            true
        });
        let w = Rc::downgrade(&page);
        page.player.on_audio_changed(move |volume, muted| {
            if let Some(p) = w.upgrade().filter(|p| p.active.get()) {
                p.ctx.store_audio(volume, muted);
            }
        });
        // A failed or finished stream: try the next quality, then give up.
        let w = Rc::downgrade(&page);
        let failed = move || {
            let Some(p) = w.upgrade() else { return };
            if !p.active.get() {
                return;
            }
            p.url_idx.set(p.url_idx.get() + 1);
            if !p.start() {
                p.player.stop();
                p.spinner.set_visible(false);
                p.ended.set_visible(true);
            }
        };
        let f = failed.clone();
        page.player.on_error(move |_| f());
        page.player.on_eos(failed);
        page
    }

    /// Start the stream at the current URL index; false when none is left.
    fn start(&self) -> bool {
        let Some(url) = self.room.urls.get(self.url_idx.get()) else { return false };
        match self.player.load_live(url) {
            Ok(()) => {
                self.player.set_muted(self.ctx.muted.get());
                self.player.set_volume(self.ctx.volume.get());
                self.player.play();
                true
            }
            Err(e) => {
                self.ctx.toast(&e);
                false
            }
        }
    }

    fn set_viewport(&self, w: i32, h: i32) {
        let va = self.room.width.max(1) as f64 / self.room.height.max(1) as f64;
        let wa = w.max(1) as f64 / h.max(1) as f64;
        let crop = 1.0 - va.min(wa) / va.max(wa);
        let known = self.room.width > 0 && self.room.height > 0;
        let fit = if known && va < 0.8 && crop < 0.25 { gtk::ContentFit::Cover } else { gtk::ContentFit::Contain };
        self.picture.set_content_fit(fit);
    }

    fn push_chat(&self, name: &str, text: &str) {
        let l = gtk::Label::new(None);
        l.set_markup(&format!(
            "<span alpha=\"72%\" weight=\"bold\">{}</span>  {}",
            glib::markup_escape_text(name),
            glib::markup_escape_text(text)
        ));
        l.set_wrap(true);
        l.set_wrap_mode(pango::WrapMode::WordChar);
        l.set_xalign(0.0);
        l.set_halign(gtk::Align::Start);
        l.set_lines(3);
        l.set_ellipsize(pango::EllipsizeMode::End);
        l.add_css_class("ttu-live-chat-line");
        self.chat.append(&l);
        while self.chat.observe_children().n_items() > 8 {
            match self.chat.first_child() {
                Some(c) => self.chat.remove(&c),
                None => break,
            }
        }
    }

    fn clear_chat(&self) {
        while let Some(c) = self.chat.first_child() {
            self.chat.remove(&c);
        }
    }

    /// Poll the room's chat (protobuf over HTTP, through the bridge) while
    /// this page is active.
    fn start_chat(self: &Rc<Self>) {
        let gen = self.chat_gen.get() + 1;
        self.chat_gen.set(gen);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let (mut cursor, mut ext) = (String::new(), String::new());
            let mut first = true;
            loop {
                let Some(p) = weak.upgrade().filter(|p| p.chat_gen.get() == gen) else { break };
                let (bridge, room) = (p.ctx.bridge.clone(), p.room.id.clone());
                drop(p);
                let result = bridge
                    .get_binary(
                        WEBCAST,
                        "/webcast/im/fetch/",
                        json!({
                            "room_id": room, "cursor": cursor, "internal_ext": ext, "fetch_rule": 1,
                            "identity": "audience", "last_rtt": 0, "live_id": 12,
                            "resp_content_type": "protobuf", "version_code": 270000, "did_rule": 3,
                            "device_platform": "web", "update_version_code": "5.0.0", "sup_ws_ds_opt": 1,
                        }),
                    )
                    .await;
                let Some(p) = weak.upgrade().filter(|p| p.chat_gen.get() == gen) else { break };
                let mut wait = 4000;
                if let Ok(data) = result {
                    let mut lines: Vec<(String, String)> = Vec::new();
                    for (field, val) in crate::pb::fields(&data) {
                        let crate::pb::Val::Bytes(msg) = val else { continue };
                        if field != 1 || crate::pb::text(msg, 1) != "WebcastChatMessage" {
                            continue;
                        }
                        let Some(payload) = crate::pb::bytes(msg, 2) else { continue };
                        let name = crate::pb::bytes(payload, 2).map(|u| crate::pb::text(u, 3)).unwrap_or_default();
                        let text = crate::pb::text(payload, 3);
                        if !text.is_empty() {
                            lines.push((name, text));
                        }
                    }
                    let c = crate::pb::text(&data, 2);
                    if !c.is_empty() {
                        cursor = c;
                    }
                    let e = crate::pb::text(&data, 5);
                    if !e.is_empty() {
                        ext = e;
                    }
                    wait = crate::pb::num(&data, 3).clamp(1000, 5000);
                    // The first batch is backlog; show just its tail.
                    if first && lines.len() > 4 {
                        let n = lines.len();
                        lines.drain(..n - 4);
                    }
                    first = false;
                    for (name, text) in &lines {
                        p.push_chat(name, text);
                    }
                }
                drop(p);
                glib::timeout_future(std::time::Duration::from_millis(wait)).await;
            }
        });
    }

    fn set_active(self: &Rc<Self>, active: bool) {
        if self.active.replace(active) == active {
            return;
        }
        if !active {
            self.chat_gen.set(self.chat_gen.get() + 1);
            self.clear_chat();
        } else {
            self.start_chat();
        }
        if active {
            self.player.set_audio_enabled(true);
            self.ended.set_visible(false);
            self.cover.set_visible(true);
            self.spinner.set_visible(true);
            self.url_idx.set(0);
            if !self.start() {
                self.spinner.set_visible(false);
                self.ended.set_visible(true);
            }
        } else {
            let (volume, muted) = self.player.audio_settings();
            self.ctx.store_audio(volume, muted);
            self.player.stop();
            self.player.set_audio_enabled(false);
            self.spinner.set_visible(false);
            self.cover.set_visible(true);
        }
    }
}

/// Push the LIVE feed page.
pub fn open(ctx: &Rc<Ctx>) {
    let view = LiveView::new(ctx, true);
    view.0.spinner.set_visible(true);
    view.load_more();
    ctx.push("LIVE", &view.0.root);
    crate::ctx::keep_alive(&view.0.root, view.clone());
}

/// Push a LIVE room page for the given room id.
pub fn open_room(ctx: &Rc<Ctx>, room_id: &str) {
    let view = LiveView::new(ctx, false);
    view.0.spinner.set_visible(true);
    ctx.push("LIVE", &view.0.root);
    let (v, c, id) = (view.clone(), ctx.clone(), room_id.to_string());
    glib::spawn_future_local(async move {
        match fetch_room(&c, &id).await {
            Ok(room) if !room.urls.is_empty() => v.set_rooms(vec![room]),
            Ok(_) => v.show_status(Some("This LIVE has ended")),
            Err(e) => v.show_status(Some(&e)),
        }
    });
    crate::ctx::keep_alive(&view.0.root, view.clone());
}
