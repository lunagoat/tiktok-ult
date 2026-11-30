//! The swipeable full-screen feed: `FeedView` owns a pager of `VideoPage`s.
//! Reused for For You / Following / Explore and for feeds opened from grids.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use gtk::{glib, pango};

use crate::ctx::Ctx;
use crate::icons;
use crate::images;
use crate::model::{compact, Item};
use crate::pager::Pager;
use crate::player::Player;

pub type LoadFuture = Pin<Box<dyn Future<Output = Result<Vec<Item>, String>>>>;
/// Returns the next batch of items; an empty batch means the feed is exhausted.
pub type Loader = Rc<dyn Fn() -> LoadFuture>;

pub const PLAYBACK_SPEEDS: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

const WHITE: &str = "#ffffff";
const RED: &str = "#fe2c55";
const YELLOW: &str = "#face15";

fn format_time(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    if seconds >= 3600 {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

// ---------------------------------------------------------------- FeedView

pub struct FeedInner {
    ctx: Rc<Ctx>,
    root: gtk::Overlay,
    pager: Pager,
    status: gtk::Box,
    status_label: gtk::Label,
    status_spinner: adw::Spinner,
    status_button: gtk::Button,
    items: RefCell<Vec<Item>>,
    seen: RefCell<HashSet<String>>,
    pages: RefCell<HashMap<i32, Rc<VideoPage>>>,
    loader: RefCell<Option<Loader>>,
    loading: Cell<bool>,
    load_generation: Cell<u64>,
    exhausted: Cell<bool>,
    mapped: Cell<bool>,
    empty_text: RefCell<String>,
}

#[derive(Clone)]
pub struct FeedView(Rc<FeedInner>);

impl FeedView {
    pub fn new(ctx: &Rc<Ctx>) -> FeedView {
        let pager = Pager::new();
        let root = gtk::Overlay::new();
        root.add_css_class("ttu-feed");
        root.set_child(Some(&pager));

        let status = gtk::Box::new(gtk::Orientation::Vertical, 14);
        status.set_halign(gtk::Align::Center);
        status.set_valign(gtk::Align::Center);
        status.set_margin_start(32);
        status.set_margin_end(32);
        let status_spinner = adw::Spinner::new();
        status_spinner.set_size_request(40, 40);
        let status_label = gtk::Label::new(None);
        status_label.set_wrap(true);
        status_label.set_justify(gtk::Justification::Center);
        status_label.add_css_class("ttu-status");
        let status_button = gtk::Button::with_label("Retry");
        status_button.add_css_class("pill");
        status_button.set_halign(gtk::Align::Center);
        status.append(&status_spinner);
        status.append(&status_label);
        status.append(&status_button);
        root.add_overlay(&status);

        let inner = Rc::new(FeedInner {
            ctx: ctx.clone(),
            root,
            pager,
            status,
            status_label,
            status_spinner,
            status_button,
            items: RefCell::new(Vec::new()),
            seen: RefCell::new(HashSet::new()),
            pages: RefCell::new(HashMap::new()),
            loader: RefCell::new(None),
            loading: Cell::new(false),
            load_generation: Cell::new(0),
            exhausted: Cell::new(false),
            mapped: Cell::new(false),
            empty_text: RefCell::new("Nothing here yet".into()),
        });
        let feed = FeedView(inner);
        feed.wire();
        feed.set_status(Status::Hidden);
        crate::ctx::keep_alive(&feed.0.root, feed.clone());
        feed
    }

    fn weak(&self) -> Weak<FeedInner> {
        Rc::downgrade(&self.0)
    }

    fn wire(&self) {
        let i = &self.0;
        // Window-level routing mirrors the existing feed shortcuts without
        // requiring focus on a particular video widget.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = self.weak();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            use gtk::gdk;
            if !matches!(key, gdk::Key::r | gdk::Key::R)
                || modifiers.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK) {
                return glib::Propagation::Proceed;
            }
            let Some(inner) = w.upgrade() else { return glib::Propagation::Proceed };
            if !inner.mapped.get() || !inner.ctx.active_feed.borrow().as_ref().is_some_and(|f| Rc::ptr_eq(&f.0, &inner)) {
                return glib::Propagation::Proceed;
            }
            if let Some(focus) = gtk::prelude::RootExt::focus(&inner.ctx.window) {
                if focus.is::<gtk::Text>() || focus.is::<gtk::TextView>() || focus.is::<gtk::Entry>() || focus.is::<gtk::SearchEntry>() {
                    return glib::Propagation::Proceed;
                }
            }
            if inner.ctx.window.visible_dialog().is_some() { return glib::Propagation::Proceed; }
            if let Some(page) = FeedView(inner).current_page() { page.toggle_repost(); }
            glib::Propagation::Stop
        });
        i.ctx.window.add_controller(keys.clone());
        let window = i.ctx.window.downgrade();
        i.root.connect_destroy(move |_| {
            if let Some(window) = window.upgrade() { window.remove_controller(&keys); }
        });
        let w = self.weak();
        i.pager.set_factory(move |idx| {
            let Some(inner) = w.upgrade() else { return gtk::Box::new(gtk::Orientation::Vertical, 0).upcast() };
            let item = inner.items.borrow()[idx as usize].clone();
            let page = VideoPage::new(&inner.ctx, item, Rc::downgrade(&inner));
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
                    p.teardown();
                }
            }
        });
        let w = self.weak();
        i.pager.connect_changed(move |_| {
            if let Some(inner) = w.upgrade() {
                let f = FeedView(inner);
                f.sync_active();
                f.maybe_load_more();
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
                let f = FeedView(inner);
                let previous = f.0.ctx.active_feed.borrow_mut().replace(f.clone());
                if let Some(previous) = previous {
                    // Stack/navigation transitions can keep both feeds mapped.
                    // Release the old feed before the new one starts playing.
                    if !Rc::ptr_eq(&previous.0, &f.0) {
                        previous.sync_active();
                    }
                }
                f.sync_active();
            }
        });
        let w = self.weak();
        i.root.connect_unmap(move |_| {
            if let Some(inner) = w.upgrade() {
                inner.mapped.set(false);
                let f = FeedView(inner);
                let mine = f.0.ctx.active_feed.borrow().as_ref().map(|a| Rc::ptr_eq(&a.0, &f.0)).unwrap_or(false);
                if mine {
                    *f.0.ctx.active_feed.borrow_mut() = None;
                    f.set_frame_aspect(9.0 / 16.0);
                }
                f.sync_active();
            }
        });
        let w = self.weak();
        i.status_button.connect_clicked(move |_| {
            if let Some(inner) = w.upgrade() {
                FeedView(inner).load_more();
            }
        });
    }

    pub fn widget(&self) -> &gtk::Overlay {
        &self.0.root
    }

    pub fn set_empty_text(&self, t: &str) {
        *self.0.empty_text.borrow_mut() = t.to_string();
    }

    /// Install the batch loader and (re)start the feed from scratch.
    pub fn set_loader(&self, loader: Loader) {
        *self.0.loader.borrow_mut() = Some(loader);
        self.reload();
    }

    /// Show a fixed list starting at `index`; `loader` (optional) continues it.
    pub fn set_items(&self, items: Vec<Item>, index: usize, loader: Option<Loader>) {
        let i = &self.0;
        i.load_generation.set(i.load_generation.get().wrapping_add(1));
        *i.loader.borrow_mut() = loader;
        i.exhausted.set(i.loader.borrow().is_none());
        i.loading.set(false);
        *i.seen.borrow_mut() = items.iter().map(|x| x.id.clone()).collect();
        let n = items.len() as i32;
        *i.items.borrow_mut() = items;
        i.pager.reset(n, index as i32);
        if n == 0 {
            self.sync_active();
        }
        self.set_status(if n == 0 { Status::Empty } else { Status::Hidden });
    }

    pub fn reload(&self) {
        let i = &self.0;
        i.load_generation.set(i.load_generation.get().wrapping_add(1));
        i.items.borrow_mut().clear();
        i.seen.borrow_mut().clear();
        i.exhausted.set(false);
        i.loading.set(false);
        i.pager.reset(0, 0);
        self.sync_active();
        self.load_more();
    }

    fn maybe_load_more(&self) {
        let i = &self.0;
        if i.pager.current() >= i.items.borrow().len() as i32 - 3 {
            self.load_more();
        }
    }

    fn load_more(&self) {
        let i = &self.0;
        if i.loading.get() || i.exhausted.get() {
            return;
        }
        let Some(loader) = i.loader.borrow().clone() else { return };
        i.loading.set(true);
        if i.items.borrow().is_empty() {
            self.set_status(Status::Loading);
        }
        let w = self.weak();
        let generation = i.load_generation.get();
        glib::spawn_future_local(async move {
            // Feeds occasionally return only already-seen items; retry a few times.
            let mut result = Ok(0usize);
            for _ in 0..3 {
                let batch = loader().await;
                let Some(inner) = w.upgrade() else { return };
                if inner.load_generation.get() != generation { return; }
                match batch {
                    Ok(items) => {
                        if items.is_empty() {
                            inner.exhausted.set(true);
                            break;
                        }
                        let mut added = 0;
                        {
                            let mut seen = inner.seen.borrow_mut();
                            let mut all = inner.items.borrow_mut();
                            for it in items {
                                if it.is_ad || !seen.insert(it.id.clone()) {
                                    continue;
                                }
                                all.push(it);
                                added += 1;
                            }
                        }
                        result = Ok(added);
                        if added > 0 {
                            break;
                        }
                    }
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                }
            }
            let Some(inner) = w.upgrade() else { return };
            if inner.load_generation.get() != generation { return; }
            inner.loading.set(false);
            let f = FeedView(inner);
            let n = f.0.items.borrow().len();
            match result {
                Err(e) if n == 0 => f.set_status(Status::Error(e)),
                Err(e) => f.0.ctx.toast(&format!("Couldn't load more: {e}")),
                Ok(_) if n == 0 => f.set_status(Status::Empty),
                Ok(_) => {
                    f.set_status(Status::Hidden);
                    f.0.pager.set_count(n as i32);
                }
            }
        });
    }

    fn set_status(&self, s: Status) {
        let i = &self.0;
        match s {
            Status::Hidden => i.status.set_visible(false),
            Status::Loading => {
                i.status.set_visible(true);
                i.status_spinner.set_visible(true);
                i.status_label.set_visible(false);
                i.status_button.set_visible(false);
            }
            Status::Empty => {
                i.status.set_visible(true);
                i.status_spinner.set_visible(false);
                i.status_label.set_visible(true);
                i.status_label.set_text(&i.empty_text.borrow());
                i.status_button.set_visible(i.loader.borrow().is_some());
                i.exhausted.set(false);
            }
            Status::Error(e) => {
                i.status.set_visible(true);
                i.status_spinner.set_visible(false);
                i.status_label.set_visible(true);
                i.status_label.set_text(&format!("Couldn't load videos\n{e}"));
                i.status_button.set_visible(true);
            }
        }
    }

    fn sync_active(&self) {
        let i = &self.0;
        let cur = i.pager.current();
        let mapped = i.mapped.get() && i.ctx.active_feed.borrow().as_ref()
            .is_some_and(|f| Rc::ptr_eq(&f.0, i));
        // HashMap order is arbitrary: always release the outgoing stream first.
        for (idx, p) in i.pages.borrow().iter() {
            if !mapped || *idx != cur {
                p.set_active(false);
            }
        }
        if mapped {
            if let Some(p) = i.pages.borrow().get(&cur) {
                p.set_active(true);
            }
            let aspect = self.current_page().map(|p| {
                let item = p.item.borrow();
                if item.is_photo() || item.video.width == 0 || item.video.height == 0 {
                    9.0 / 16.0
                } else {
                    item.video.width as f64 / item.video.height as f64
                }
            }).unwrap_or(9.0 / 16.0);
            self.set_frame_aspect(aspect);
        }
    }

    fn set_frame_aspect(&self, aspect: f64) {
        let mut ancestor = self.0.root.parent();
        while let Some(widget) = ancestor {
            if let Some(frame) = widget.downcast_ref::<crate::phone_frame::PhoneFrame>() {
                frame.set_media_aspect(aspect);
                break;
            }
            ancestor = widget.parent();
        }
    }

    pub fn current_page(&self) -> Option<Rc<VideoPage>> {
        self.0.pages.borrow().get(&self.0.pager.current()).cloned()
    }

    pub fn next(&self) {
        self.0.pager.next();
    }

    pub fn prev(&self) {
        self.0.pager.prev();
    }

    /// Re-apply the global mute/volume to the playing page.
    pub fn apply_audio(&self) {
        for p in self.0.pages.borrow().values() {
            p.apply_audio();
        }
    }
}

/// Push a full-screen swipeable feed of `items` (starting at `index`) onto
/// the navigation stack. `loader`, if given, continues the list.
pub fn push_feed(ctx: &Rc<Ctx>, title: &str, items: Vec<Item>, index: usize, loader: Option<Loader>) {
    let feed = FeedView::new(ctx);
    feed.set_items(items, index, loader);
    let ov = gtk::Overlay::new();
    ov.set_child(Some(feed.widget()));
    let back = icons::button("back", WHITE, 24, "Back (Esc)");
    back.add_css_class("ttu-shadow");
    back.set_halign(gtk::Align::Start);
    back.set_valign(gtk::Align::Start);
    back.set_margin_start(8);
    back.set_margin_top(8);
    let c = ctx.clone();
    back.connect_clicked(move |_| c.pop());
    ov.add_overlay(&back);
    ctx.push(title, &ov);
}

enum Status {
    Hidden,
    Loading,
    Empty,
    Error(String),
}

// ---------------------------------------------------------------- VideoPage

pub struct VideoPage {
    pub root: gtk::Overlay,
    ctx: Rc<Ctx>,
    feed: Weak<FeedInner>,
    item: RefCell<Item>,
    player: Player,
    picture: Option<gtk::Picture>,
    cover: Option<gtk::Picture>,
    carousel: Option<adw::Carousel>,
    photo_pics: Vec<gtk::Picture>,
    pause_icon: gtk::Image,
    progress: gtk::Scale,
    seek_time: gtk::Label,
    speed_pill: gtk::Label,
    hold_timer: RefCell<Option<glib::SourceId>>,
    hold_active: Cell<bool>,
    hold_dragged: Cell<bool>,
    hold_speed: Cell<f64>,
    suppress_hold_click: Cell<bool>,
    like_icon: gtk::Image,
    like_count: gtk::Label,
    like_busy: Cell<bool>,
    save_icon: gtk::Image,
    save_count: gtk::Label,
    save_busy: Cell<bool>,
    repost_icon: gtk::Image,
    repost_label: gtk::Label,
    repost_button: gtk::Button,
    repost_busy: Cell<bool>,
    comment_count: gtk::Label,
    follow_badge: gtk::Button,
    active: Cell<bool>,
    loaded: Cell<bool>,
    user_paused: Cell<bool>,
    dragging_progress: Cell<bool>,
    tick: RefCell<Option<glib::SourceId>>,
    slide_timer: RefCell<Option<glib::SourceId>>,
    click_timer: RefCell<Option<glib::SourceId>>,
}

fn rail_button(icon: &gtk::Image, label: &gtk::Label, tooltip: &str) -> gtk::Button {
    let b = gtk::Button::new();
    let bx = gtk::Box::new(gtk::Orientation::Vertical, 2);
    icon.add_css_class("ttu-shadow");
    label.add_css_class("ttu-rail-count");
    bx.append(icon);
    bx.append(label);
    b.set_child(Some(&bx));
    b.add_css_class("flat");
    b.add_css_class("ttu-rail-btn");
    b.set_tooltip_text(Some(tooltip));
    b.set_focus_on_click(false);
    b
}

/// Caption markup with clickable #hashtags and @mentions.
fn caption_markup(desc: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = desc.chars().collect();
    let mut i = 0;
    let mut plain = String::new();
    while i < chars.len() {
        let c = chars[i];
        let boundary = i == 0 || chars[i - 1].is_whitespace();
        if (c == '#' || c == '@') && boundary {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_' || chars[j] == '.') {
                j += 1;
            }
            if j > i + 1 {
                out.push_str(&glib::markup_escape_text(&plain));
                plain.clear();
                let word: String = chars[i + 1..j].iter().collect();
                let scheme = if c == '#' { "tag" } else { "user" };
                out.push_str(&format!(
                    "<a href=\"{scheme}:{}\">{}</a>",
                    glib::markup_escape_text(&word),
                    glib::markup_escape_text(&format!("{c}{word}"))
                ));
                i = j;
                continue;
            }
        }
        plain.push(c);
        i += 1;
    }
    out.push_str(&glib::markup_escape_text(&plain));
    out
}

impl VideoPage {
    fn new(ctx: &Rc<Ctx>, item: Item, feed: Weak<FeedInner>) -> Rc<VideoPage> {
        let root = gtk::Overlay::new();
        root.add_css_class("ttu-page");
        let is_photo = item.is_photo();
        let player = Player::new(!is_photo);
        player.set_audio_enabled(false);

        // ---- media layer ----
        let mut picture = None;
        let mut cover = None;
        let mut carousel = None;
        let mut photo_pics = Vec::new();
        if is_photo {
            let car = adw::Carousel::new();
            car.set_allow_long_swipes(false);
            for _ in &item.photos {
                let p = gtk::Picture::new();
                p.set_content_fit(gtk::ContentFit::Contain);
                p.set_can_shrink(true);
                p.set_hexpand(true);
                p.set_vexpand(true);
                car.append(&p);
                photo_pics.push(p);
            }
            root.set_child(Some(&car));
            if item.photos.len() > 1 {
                let dots = adw::CarouselIndicatorDots::new();
                dots.set_carousel(Some(&car));
                dots.set_valign(gtk::Align::End);
                dots.set_halign(gtk::Align::Center);
                dots.set_margin_bottom(4);
                dots.set_can_target(false);
                root.add_overlay(&dots);
            }
            carousel = Some(car);
        } else {
            let pic = gtk::Picture::new();
            pic.set_paintable(player.paintable().as_ref());
            pic.set_can_shrink(true);
            pic.set_hexpand(true);
            pic.set_vexpand(true);
            root.set_child(Some(&pic));
            let cov = gtk::Picture::new();
            cov.set_can_shrink(true);
            cov.set_can_target(false);
            images::into_picture(&cov, &item.video.cover, 1280);
            root.add_overlay(&cov);
            picture = Some(pic);
            cover = Some(cov);
        }

        let shade = gtk::Box::new(gtk::Orientation::Vertical, 0);
        shade.add_css_class("ttu-shade");
        shade.set_valign(gtk::Align::End);
        shade.set_height_request(280);
        shade.set_can_target(false);
        root.add_overlay(&shade);

        let pause_icon = icons::image("play", "rgba(255,255,255,0.75)", 84);
        pause_icon.set_halign(gtk::Align::Center);
        pause_icon.set_valign(gtk::Align::Center);
        pause_icon.set_can_target(false);
        pause_icon.set_visible(false);
        root.add_overlay(&pause_icon);

        // ---- caption block ----
        let info = gtk::Box::new(gtk::Orientation::Vertical, 6);
        info.set_valign(gtk::Align::End);
        info.set_halign(gtk::Align::Fill);
        info.set_margin_start(12);
        info.set_margin_end(78);
        info.set_margin_bottom(22);

        let name_text = if item.author.nickname.is_empty() { item.author.unique_id.clone() } else { item.author.nickname.clone() };
        let name = gtk::Button::new();
        let name_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let name_label = gtk::Label::new(Some(&name_text));
        name_label.set_ellipsize(pango::EllipsizeMode::End);
        name_label.add_css_class("ttu-author");
        name_box.append(&name_label);
        if item.author.verified {
            name_box.append(&icons::image("verified", "#20d5ec", 16));
        }
        name.set_child(Some(&name_box));
        name.add_css_class("flat");
        name.add_css_class("ttu-plain");
        name.set_halign(gtk::Align::Start);
        name.set_focus_on_click(false);
        info.append(&name);

        if !item.desc.trim().is_empty() {
            let desc = gtk::Label::new(None);
            desc.set_markup(&caption_markup(&item.desc));
            desc.set_wrap(true);
            desc.set_wrap_mode(pango::WrapMode::WordChar);
            desc.set_xalign(0.0);
            desc.set_lines(2);
            desc.set_ellipsize(pango::EllipsizeMode::End);
            desc.add_css_class("ttu-desc");
            let click = gtk::GestureClick::new();
            let d = desc.downgrade();
            click.connect_released(move |g, _, _, _| {
                let Some(d) = d.upgrade() else { return };
                // Tap to expand/collapse (links are handled by the label first).
                if d.lines() == 2 {
                    d.set_lines(-1);
                    d.set_ellipsize(pango::EllipsizeMode::None);
                } else {
                    d.set_lines(2);
                    d.set_ellipsize(pango::EllipsizeMode::End);
                }
                g.set_state(gtk::EventSequenceState::Claimed);
            });
            desc.add_controller(click);
            let c = ctx.clone();
            desc.connect_activate_link(move |_, uri| {
                if let Some(tag) = uri.strip_prefix("tag:") {
                    crate::search::open(&c, Some(&format!("#{tag}")));
                } else if let Some(user) = uri.strip_prefix("user:") {
                    crate::profile::open_by_name(&c, user);
                }
                glib::Propagation::Stop
            });
            info.append(&desc);
        }

        let music_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let note = icons::image("music", WHITE, 14);
        note.add_css_class("ttu-shadow");
        music_row.append(&note);
        let music_text = if item.music.title.is_empty() {
            "original sound".to_string()
        } else if item.music.author.is_empty() {
            item.music.title.clone()
        } else {
            format!("{} · {}", item.music.title, item.music.author)
        };
        let music_label = gtk::Label::new(Some(&music_text));
        music_label.set_ellipsize(pango::EllipsizeMode::End);
        music_label.set_xalign(0.0);
        music_label.add_css_class("ttu-music");
        music_row.append(&music_label);
        info.append(&music_row);
        root.add_overlay(&info);

        // ---- right rail ----
        let rail = gtk::Box::new(gtk::Orientation::Vertical, 10);
        rail.set_valign(gtk::Align::End);
        rail.set_halign(gtk::Align::End);
        rail.set_margin_end(6);
        rail.set_margin_bottom(22);

        let av_overlay = gtk::Overlay::new();
        let av_btn = gtk::Button::new();
        av_btn.set_child(Some(&images::avatar(&item.author.avatar, 46, &name_text)));
        av_btn.add_css_class("flat");
        av_btn.add_css_class("circular");
        av_btn.add_css_class("ttu-avatar-btn");
        av_btn.set_margin_bottom(10);
        av_btn.set_focus_on_click(false);
        av_overlay.set_child(Some(&av_btn));
        let follow_badge = gtk::Button::new();
        follow_badge.set_child(Some(&icons::image("add", WHITE, 14)));
        follow_badge.add_css_class("ttu-follow-badge");
        follow_badge.set_halign(gtk::Align::Center);
        follow_badge.set_valign(gtk::Align::End);
        follow_badge.set_tooltip_text(Some("Follow"));
        follow_badge.set_focus_on_click(false);
        follow_badge.set_visible(item.author.relation == 0);
        av_overlay.add_overlay(&follow_badge);
        av_overlay.set_halign(gtk::Align::Center);
        rail.append(&av_overlay);

        let like_icon = icons::image("heart", if item.liked { RED } else { WHITE }, 34);
        let like_count = gtk::Label::new(Some(&compact(item.stats.likes)));
        let like_btn = rail_button(&like_icon, &like_count, "Like (L)");
        rail.append(&like_btn);

        let comment_icon = icons::image("comment", WHITE, 32);
        let comment_count = gtk::Label::new(Some(&compact(item.stats.comments)));
        let comment_btn = rail_button(&comment_icon, &comment_count, "Comments (C)");
        rail.append(&comment_btn);

        let save_icon = icons::image("bookmark", if item.saved { YELLOW } else { WHITE }, 32);
        let save_count = gtk::Label::new(Some(&compact(item.stats.saves)));
        let save_btn = rail_button(&save_icon, &save_count, "Favourite (F) · Right-click to manage collections");
        rail.append(&save_btn);

        let repost_icon = icons::image("repost", if item.reposted { YELLOW } else { WHITE }, 30);
        let repost_label = gtk::Label::new(Some(if item.reposted { "Reposted" } else { "Repost" }));
        let repost_button = rail_button(&repost_icon, &repost_label, "Repost / remove repost (R)");
        rail.append(&repost_button);

        let share_icon = icons::image("share", WHITE, 32);
        let share_count = gtk::Label::new(Some(&compact(item.stats.shares)));
        let share_btn = rail_button(&share_icon, &share_count, "Share / download (S)");
        rail.append(&share_btn);
        root.add_overlay(&rail);

        // ---- progress ----
        let progress = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.001);
        progress.set_draw_value(false);
        progress.set_valign(gtk::Align::End);
        progress.add_css_class("ttu-progress");
        progress.set_focusable(false);
        progress.set_visible(!is_photo);
        root.add_overlay(&progress);

        let seek_time = gtk::Label::new(None);
        seek_time.add_css_class("ttu-seek-time");
        seek_time.set_halign(gtk::Align::Center);
        seek_time.set_valign(gtk::Align::End);
        seek_time.set_margin_bottom(32);
        seek_time.set_can_target(false);
        seek_time.set_visible(false);
        root.add_overlay(&seek_time);

        let speed_pill = gtk::Label::new(None);
        speed_pill.add_css_class("ttu-speed-pill");
        speed_pill.set_halign(gtk::Align::Center);
        speed_pill.set_valign(gtk::Align::Start);
        speed_pill.set_margin_top(28);
        speed_pill.set_can_target(false);
        speed_pill.set_visible(false);
        root.add_overlay(&speed_pill);

        let page = Rc::new(VideoPage {
            root,
            ctx: ctx.clone(),
            feed,
            item: RefCell::new(item),
            player,
            picture,
            cover,
            carousel,
            photo_pics,
            pause_icon,
            progress,
            seek_time,
            speed_pill,
            hold_timer: RefCell::new(None),
            hold_active: Cell::new(false),
            hold_dragged: Cell::new(false),
            hold_speed: Cell::new(2.0),
            suppress_hold_click: Cell::new(false),
            like_icon,
            like_count,
            like_busy: Cell::new(false),
            save_icon,
            save_count,
            save_busy: Cell::new(false),
            repost_icon,
            repost_label,
            repost_button,
            repost_busy: Cell::new(false),
            comment_count,
            follow_badge,
            active: Cell::new(false),
            loaded: Cell::new(false),
            user_paused: Cell::new(false),
            dragging_progress: Cell::new(false),
            tick: RefCell::new(None),
            slide_timer: RefCell::new(None),
            click_timer: RefCell::new(None),
        });

        // Resolve the same current-user membership check TikTok uses. Do not
        // interpret somebody else's entry in repostList as our own repost.
        if !page.item.borrow().repost_user_sec_uids.is_empty() && page.ctx.logged_in() {
            page.repost_busy.set(true);
            page.repost_button.set_sensitive(false);
            let p = page.clone();
            glib::spawn_future_local(async move {
                match crate::api_profile::own_user(&p.ctx.bridge).await {
                    Ok(user) => {
                        let mut item = p.item.borrow_mut();
                        item.reposted = item.reposted || item.repost_user_sec_uids.contains(&user.sec_uid);
                    }
                    Err(e) => tlog!("repost: could not resolve current user: {e}"),
                }
                p.repost_busy.set(false);
                p.repost_button.set_sensitive(true);
                p.refresh_counts();
                p.store();
            });
        }
        let w = Rc::downgrade(&page);
        page.repost_button.connect_clicked(move |_| {
            if let Some(p) = w.upgrade() { p.toggle_repost(); }
        });

        // ---- behaviour ----
        let w = Rc::downgrade(&page);
        page.player.on_audio_changed(move |volume, muted| {
            if let Some(p) = w.upgrade() {
                if p.active.get() {
                    p.ctx.store_audio(volume, muted);
                }
            }
        });
        let w = Rc::downgrade(&page);
        page.player.on_first_frame(move || {
            if let Some(p) = w.upgrade() {
                if let Some(c) = &p.cover {
                    c.set_visible(false);
                }
            }
        });
        let w = Rc::downgrade(&page);
        page.player.on_error(move |e| {
            if let Some(p) = w.upgrade() {
                if p.active.get() {
                    p.ctx.toast(&format!("Playback failed: {e}"));
                }
            }
        });

        let w = Rc::downgrade(&page);
        like_btn.connect_clicked(move |_| {
            if let Some(p) = w.upgrade() {
                p.toggle_like();
            }
        });
        let w = Rc::downgrade(&page);
        save_btn.connect_clicked(move |_| {
            if let Some(p) = w.upgrade() {
                p.toggle_save();
            }
        });
        let manage = gtk::GestureClick::new();
        manage.set_button(3);
        let w = Rc::downgrade(&page);
        manage.connect_released(move |_, _, _, _| {
            if let Some(p) = w.upgrade() { p.manage_collections(); }
        });
        save_btn.add_controller(manage);
        let w = Rc::downgrade(&page);
        comment_btn.connect_clicked(move |_| {
            if let Some(p) = w.upgrade() {
                p.open_comments();
            }
        });
        let w = Rc::downgrade(&page);
        share_btn.connect_clicked(move |_| {
            if let Some(p) = w.upgrade() {
                p.open_share();
            }
        });
        let w = Rc::downgrade(&page);
        let open_profile = move || {
            if let Some(p) = w.upgrade() {
                let a = p.item.borrow().author.clone();
                crate::profile::open(&p.ctx, &a);
            }
        };
        let op = open_profile.clone();
        av_btn.connect_clicked(move |_| op());
        name.connect_clicked(move |_| open_profile());
        let w = Rc::downgrade(&page);
        page.follow_badge.connect_clicked(move |_| {
            if let Some(p) = w.upgrade() {
                p.follow_author();
            }
        });

        // tap = pause/resume, double tap = like
        let click = gtk::GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_PRIMARY);
        let w = Rc::downgrade(&page);
        click.connect_pressed(move |_, _, _, _| {
            if let Some(p) = w.upgrade() { p.suppress_hold_click.set(false); }
        });
        let w = Rc::downgrade(&page);
        click.connect_released(move |_, n, x, y| {
            let Some(p) = w.upgrade() else { return };
            if p.suppress_hold_click.get() { return; }
            if let Some(id) = p.click_timer.borrow_mut().take() {
                id.remove();
            }
            if n >= 2 {
                p.like_burst(x, y);
                if !p.item.borrow().liked {
                    p.toggle_like();
                }
                return;
            }
            let w2 = Rc::downgrade(&p);
            let id = glib::timeout_add_local_once(Duration::from_millis(230), move || {
                if let Some(p) = w2.upgrade() {
                    p.click_timer.borrow_mut().take();
                    p.toggle_pause();
                }
            });
            *p.click_timer.borrow_mut() = Some(id);
        });
        page.root.add_controller(click);

        // This child gesture stays unclaimed during the hold delay, letting
        // the pager claim quick vertical swipes. Claiming at timeout denies
        // the ancestor pager before any subsequent speed-scrubbing motion.
        let hold = gtk::GestureDrag::new();
        hold.set_button(gtk::gdk::BUTTON_PRIMARY);
        let w = Rc::downgrade(&page);
        hold.connect_drag_begin(move |g, x, y| {
            let Some(p) = w.upgrade() else { return };
            p.finish_speed_hold(false);
            if p.picture.is_none() || !p.active.get() || x < p.root.width() as f64 * 2.0 / 3.0 {
                g.set_state(gtk::EventSequenceState::Denied);
                return;
            }
            // Never intercept the action rail, captions or progress control.
            let mut target = p.root.pick(x, y, gtk::PickFlags::DEFAULT);
            while let Some(widget) = target {
                if widget == p.root { break; }
                if widget.is::<gtk::Button>() || widget.is::<gtk::Range>() || widget.is::<gtk::Label>() {
                    g.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                target = widget.parent();
            }
            let weak_g = g.downgrade();
            let w = Rc::downgrade(&p);
            let timer = glib::timeout_add_local_once(Duration::from_millis(350), move || {
                let (Some(p), Some(g)) = (w.upgrade(), weak_g.upgrade()) else { return };
                p.hold_timer.borrow_mut().take();
                if !p.active.get() || !g.is_active() { return; }
                p.hold_active.set(true);
                p.suppress_hold_click.set(true);
                if let Some(id) = p.click_timer.borrow_mut().take() { id.remove(); }
                if !g.set_state(gtk::EventSequenceState::Claimed) {
                    p.finish_speed_hold(false);
                    return;
                }
                p.hold_speed.set(2.0);
                p.player.set_rate(2.0);
                p.player.play();
                p.show_speed(2.0);
            });
            *p.hold_timer.borrow_mut() = Some(timer);
        });
        let w = Rc::downgrade(&page);
        hold.connect_drag_update(move |g, dx, dy| {
            let Some(p) = w.upgrade() else { return };
            if !p.hold_active.get() {
                if dx.abs() >= 10.0 || dy.abs() >= 10.0 {
                    p.finish_speed_hold(false);
                    g.set_state(gtk::EventSequenceState::Denied);
                }
                return;
            }
            let steps = (dy / 40.0).round() as i32;
            if steps != 0 { p.hold_dragged.set(true); }
            let speed = PLAYBACK_SPEEDS[(5 - steps).clamp(0, 5) as usize];
            p.hold_speed.set(speed);
            p.player.set_rate(speed);
            p.show_speed(speed);
        });
        let w = Rc::downgrade(&page);
        hold.connect_drag_end(move |_, _, _| {
            if let Some(p) = w.upgrade() { p.finish_speed_hold(true); }
        });
        let w = Rc::downgrade(&page);
        hold.connect_cancel(move |_, _| {
            if let Some(p) = w.upgrade() { p.finish_speed_hold(false); }
        });
        page.root.add_controller(hold);

        // seeking
        // Observe raw events without competing with GtkRange's drag gesture.
        let events = gtk::EventControllerLegacy::new();
        events.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = Rc::downgrade(&page);
        events.connect_event(move |_, event| {
            if let Some(p) = w.upgrade() {
                match event.event_type() {
                    gtk::gdk::EventType::ButtonPress | gtk::gdk::EventType::TouchBegin => {
                        p.dragging_progress.set(true);
                        p.show_seek_time(p.progress.value());
                    }
                    gtk::gdk::EventType::ButtonRelease | gtk::gdk::EventType::TouchEnd
                    | gtk::gdk::EventType::TouchCancel => p.end_seek(),
                    _ => {}
                }
            }
            glib::Propagation::Proceed
        });
        page.progress.add_controller(events);
        let w = Rc::downgrade(&page);
        page.progress.connect_change_value(move |_, _, v| {
            if let Some(p) = w.upgrade() {
                let d = p.player.duration();
                if d > 0.0 {
                    p.player.seek(v.clamp(0.0, 1.0) * d);
                    if p.dragging_progress.get() {
                        p.show_seek_time(v);
                    }
                }
            }
            glib::Propagation::Proceed
        });

        if let Some(car) = &page.carousel {
            let w = Rc::downgrade(&page);
            car.connect_page_changed(move |_, idx| {
                if let Some(p) = w.upgrade() {
                    p.load_photos_around(idx as usize);
                }
            });
        }

        page.preload();
        page
    }

    /// Start fetching media so the page is ready when swiped to.
    fn preload(&self) {
        if self.loaded.replace(true) {
            return;
        }
        let item = self.item.borrow();
        if item.is_photo() {
            self.load_photos_around(0);
            if !item.music.play_url.is_empty() {
                self.player.load(vec![item.music.play_url.clone()]);
            }
        } else {
            self.player.load(item.video.play_urls(0));
        }
        self.apply_audio();
    }

    fn load_photos_around(&self, idx: usize) {
        let item = self.item.borrow();
        for i in idx.saturating_sub(1)..=(idx + 1).min(item.photos.len().saturating_sub(1)) {
            if let Some(pic) = self.photo_pics.get(i) {
                if pic.paintable().is_none() {
                    images::into_picture(pic, &item.photos[i].url, 1600);
                }
            }
        }
    }

    pub fn item(&self) -> Item {
        self.item.borrow().clone()
    }

    pub fn apply_audio(&self) {
        self.player.set_muted(self.ctx.muted.get());
        self.player.set_volume(self.ctx.volume.get());
    }

    fn show_seek_time(&self, fraction: f64) {
        let duration = self.player.duration();
        if duration > 0.0 {
            self.seek_time.set_text(&format!("{} / {}",
                format_time(fraction.clamp(0.0, 1.0) * duration), format_time(duration)));
            self.seek_time.set_visible(true);
        }
    }

    fn end_seek(&self) {
        self.dragging_progress.set(false);
        self.seek_time.set_visible(false);
    }

    /// Fit the video to the viewport: fill it when only a little would be
    /// cropped (like the phone app), letterbox otherwise.
    fn set_viewport(&self, w: i32, h: i32) {
        let item = self.item.borrow();
        let (vw, vh) = (item.video.width.max(1) as f64, item.video.height.max(1) as f64);
        let va = vw / vh;
        let wa = w.max(1) as f64 / h.max(1) as f64;
        let crop = 1.0 - va.min(wa) / va.max(wa);
        let fit = if va < 0.8 && crop < 0.2 { gtk::ContentFit::Cover } else { gtk::ContentFit::Contain };
        if let Some(p) = &self.picture {
            p.set_content_fit(fit);
        }
        if let Some(c) = &self.cover {
            c.set_content_fit(fit);
        }
    }

    fn set_active(self: &Rc<Self>, active: bool) {
        if self.active.replace(active) == active {
            return;
        }
        if active {
            self.user_paused.set(false);
            self.pause_icon.set_visible(false);
            self.apply_audio();
            self.player.set_audio_enabled(true);
            self.player.set_rate(self.ctx.playback_speed.get());
            self.player.play();
            // Slideshows have no progress control to update.
            if self.picture.is_some() {
                let w = Rc::downgrade(self);
                let id = glib::timeout_add_local(Duration::from_millis(100), move || {
                    let Some(p) = w.upgrade() else { return glib::ControlFlow::Break };
                    let d = p.player.duration();
                    if d > 0.0 && !p.dragging_progress.get() {
                        p.progress.set_value(p.player.position() / d);
                    }
                    glib::ControlFlow::Continue
                });
                if let Some(old) = self.tick.borrow_mut().replace(id) {
                    old.remove();
                }
            }
            self.start_slides();
        } else {
            self.finish_speed_hold(false);
            let (volume, muted) = self.player.audio_settings();
            self.ctx.store_audio(volume, muted);
            self.player.pause();
            self.player.set_audio_enabled(false);
            self.end_seek();
            if self.player.has_media() && !self.item.borrow().is_photo() {
                self.player.restart();
            }
            self.progress.set_value(0.0);
            if let Some(id) = self.tick.borrow_mut().take() {
                id.remove();
            }
            if let Some(id) = self.slide_timer.borrow_mut().take() {
                id.remove();
            }
        }
    }

    fn start_slides(self: &Rc<Self>) {
        let Some(car) = self.carousel.clone() else { return };
        if car.n_pages() < 2 {
            return;
        }
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(3500), move || {
            let Some(p) = w.upgrade() else { return glib::ControlFlow::Break };
            if !p.user_paused.get() {
                let n = car.n_pages();
                let next = ((car.position().round() as u32) + 1) % n;
                car.scroll_to(&car.nth_page(next), true);
            }
            glib::ControlFlow::Continue
        });
        if let Some(old) = self.slide_timer.borrow_mut().replace(id) {
            old.remove();
        }
    }

    pub fn toggle_pause(&self) {
        if !self.active.get() {
            return;
        }
        let paused = !self.user_paused.get();
        self.user_paused.set(paused);
        self.pause_icon.set_visible(paused);
        if paused {
            self.player.pause();
        } else {
            self.player.play();
        }
    }

    fn show_speed(&self, speed: f64) {
        self.speed_pill.set_label(&format!("{speed}x ▸▸"));
        self.speed_pill.set_visible(true);
    }

    fn finish_speed_hold(&self, commit: bool) {
        if let Some(id) = self.hold_timer.borrow_mut().take() { id.remove(); }
        if !self.hold_active.replace(false) { return; }
        if commit && self.hold_dragged.get() {
            self.ctx.playback_speed.set(self.hold_speed.get());
            self.ctx.toast(&format!("Playback speed: {}x", self.hold_speed.get()));
        }
        self.hold_dragged.set(false);
        self.speed_pill.set_visible(false);
        self.player.set_rate(self.ctx.playback_speed.get());
        if self.user_paused.get() { self.player.pause(); }
    }

    pub fn set_speed(&self, speed: f64) {
        if !PLAYBACK_SPEEDS.contains(&speed) { return; }
        self.ctx.playback_speed.set(speed);
        self.player.set_rate(speed);
        self.ctx.toast(&format!("Playback speed: {speed}x"));
    }

    pub fn step_speed(&self, step: i32) {
        let index = PLAYBACK_SPEEDS.iter().position(|s| *s == self.ctx.playback_speed.get()).unwrap_or(2);
        self.set_speed(PLAYBACK_SPEEDS[(index as i32 + step).clamp(0, 5) as usize]);
    }

    pub fn seek_relative(&self, secs: f64) {
        let d = self.player.duration();
        if d > 0.0 {
            self.player.seek((self.player.position() + secs).clamp(0.0, (d - 0.2).max(0.0)));
        }
    }

    fn like_burst(&self, x: f64, y: f64) {
        let heart = icons::image("heart", RED, 96);
        heart.add_css_class("ttu-burst");
        heart.set_can_target(false);
        heart.set_halign(gtk::Align::Start);
        heart.set_valign(gtk::Align::Start);
        heart.set_margin_start((x as i32 - 48).max(0));
        heart.set_margin_top((y as i32 - 48).max(0));
        self.root.add_overlay(&heart);
        let root = self.root.downgrade();
        glib::timeout_add_local_once(Duration::from_millis(700), move || {
            if let Some(r) = root.upgrade() {
                r.remove_overlay(&heart);
            }
        });
    }

    fn refresh_counts(&self) {
        let it = self.item.borrow();
        icons::set(&self.like_icon, "heart", if it.liked { RED } else { WHITE });
        self.like_count.set_text(&compact(it.stats.likes));
        icons::set(&self.save_icon, "bookmark", if it.saved { YELLOW } else { WHITE });
        self.save_count.set_text(&compact(it.stats.saves));
        icons::set(&self.repost_icon, "repost", if it.reposted { YELLOW } else { WHITE });
        self.repost_label.set_text(if it.reposted { "Reposted" } else { "Repost" });
        self.repost_button.set_tooltip_text(Some(if it.reposted { "Remove repost (R)" } else { "Repost (R)" }));
        self.comment_count.set_text(&compact(it.stats.comments));
        self.follow_badge.set_visible(it.author.relation == 0);
    }

    /// Mirror a state change back into the feed's item list so it survives
    /// the page being recycled.
    fn store(&self) {
        if let Some(feed) = self.feed.upgrade() {
            let it = self.item.borrow();
            if let Some(slot) = feed.items.borrow_mut().iter_mut().find(|x| x.id == it.id) {
                *slot = it.clone();
            }
        }
    }

    pub fn toggle_repost(self: &Rc<Self>) {
        if self.repost_busy.get() || !self.ctx.require_login() { return; }
        self.repost_busy.set(true);
        self.repost_button.set_sensitive(false);
        let p = self.clone();
        glib::spawn_future_local(async move {
            // Recheck membership before mutating, including after a failed
            // initial identity lookup. Never guess that another user's repost is ours.
            let result = async {
                let user = crate::api_profile::own_user(&p.ctx.bridge).await?;
                if user.sec_uid.is_empty() { return Err("Missing signed-in user ID".into()); }
                let (id, on) = {
                    let item = p.item.borrow();
                    (item.id.clone(), !(item.reposted || item.repost_user_sec_uids.contains(&user.sec_uid)))
                };
                crate::api::repost(&p.ctx.bridge, &id, on).await?;
                let mut item = p.item.borrow_mut();
                item.reposted = on;
                item.repost_user_sec_uids.retain(|sec| sec != &user.sec_uid);
                if on { item.repost_user_sec_uids.push(user.sec_uid); }
                Ok::<bool, String>(on)
            }.await;
            p.repost_busy.set(false);
            p.repost_button.set_sensitive(true);
            match result {
                Ok(on) => {
                    p.refresh_counts();
                    p.store();
                    tlog!("repost: {} {}", if on { "published" } else { "removed" }, p.item.borrow().id);
                    p.ctx.toast(if on { "Reposted" } else { "Removed repost" });
                }
                Err(e) => {
                    tlog!("repost: change failed: {e}");
                    p.ctx.toast(&format!("Repost failed: {e}"));
                }
            }
        });
    }

    pub fn toggle_like(self: &Rc<Self>) {
        if self.like_busy.get() || !self.ctx.require_login() {
            return;
        }
        self.like_busy.set(true);
        let (id, url, on) = {
            let mut it = self.item.borrow_mut();
            it.liked = !it.liked;
            it.stats.likes += if it.liked { 1 } else { -1 };
            let url = if it.author.unique_id.is_empty() || it.id.is_empty() {
                String::new()
            } else {
                it.share_url()
            };
            (it.id.clone(), url, it.liked)
        };
        self.refresh_counts();
        self.store();
        let w = Rc::downgrade(self);
        let bridge = self.ctx.bridge.clone();
        glib::spawn_future_local(async move {
            let r = crate::api::like(&bridge, &id, &url, on).await;
            let Some(p) = w.upgrade() else { return };
            p.like_busy.set(false);
            if let Err(e) = r {
                {
                    let mut it = p.item.borrow_mut();
                    it.liked = !on;
                    it.stats.likes += if on { -1 } else { 1 };
                }
                p.refresh_counts();
                p.store();
                p.ctx.toast(&format!("Like failed: {e}"));
            }
        });
    }

    fn manage_collections(self: &Rc<Self>) {
        if !self.ctx.require_login() { return; }
        if !self.item.borrow().saved || self.save_busy.get() {
            self.ctx.toast("Favourite this video first");
            return;
        }
        let weak = Rc::downgrade(self);
        crate::collections::open_picker(&self.ctx, &self.item.borrow(), Rc::new(move |id| {
            if let Some(p) = weak.upgrade() {
                p.item.borrow_mut().collection_id = id.to_string();
                p.store();
            }
        }));
    }

    pub fn toggle_save(self: &Rc<Self>) {
        if self.save_busy.get() || !self.ctx.require_login() {
            return;
        }
        self.save_busy.set(true);
        let (id, on) = {
            let mut it = self.item.borrow_mut();
            it.saved = !it.saved;
            it.stats.saves += if it.saved { 1 } else { -1 };
            (it.id.clone(), it.saved)
        };
        let sec = self.item.borrow().author.sec_uid.clone();
        self.refresh_counts();
        self.store();
        let w = Rc::downgrade(self);
        let bridge = self.ctx.bridge.clone();
        glib::spawn_future_local(async move {
            let r = crate::api::save(&bridge, &id, &sec, on).await;
            let Some(p) = w.upgrade() else { return };
            p.save_busy.set(false);
            match r {
                Ok(()) => {
                    if on {
                        let weak = Rc::downgrade(&p);
                        let item = p.item.borrow().clone();
                        let ctx = p.ctx.clone();
                        crate::collections::saved_toast(&p.ctx, move || {
                            if let Some(p) = weak.upgrade() {
                                p.manage_collections();
                            } else {
                                crate::collections::open_picker(&ctx, &item, Rc::new(|_| {}));
                            }
                        });
                    } else {
                        p.item.borrow_mut().collection_id.clear();
                        p.store();
                        p.ctx.toast("Removed from Favourites");
                    }
                },
                Err(e) => {
                    {
                        let mut it = p.item.borrow_mut();
                        it.saved = !on;
                        it.stats.saves += if on { -1 } else { 1 };
                    }
                    p.refresh_counts();
                    p.store();
                    p.ctx.toast(&format!("Favourite failed: {e}"));
                }
            }
        });
    }

    fn follow_author(self: &Rc<Self>) {
        if !self.ctx.require_login() {
            return;
        }
        let author = {
            let mut it = self.item.borrow_mut();
            it.author.relation = 1;
            it.author.clone()
        };
        self.refresh_counts();
        self.store();
        let w = Rc::downgrade(self);
        let bridge = self.ctx.bridge.clone();
        glib::spawn_future_local(async move {
            let r = crate::api::follow(&bridge, &author, true).await;
            let Some(p) = w.upgrade() else { return };
            match r {
                Ok(()) => p.ctx.toast(&format!("Following @{}", author.unique_id)),
                Err(e) => {
                    p.item.borrow_mut().author.relation = 0;
                    p.refresh_counts();
                    p.store();
                    p.ctx.toast(&format!("Follow failed: {e}"));
                }
            }
        });
    }

    pub fn open_comments(self: &Rc<Self>) {
        let item = self.item();
        let w = Rc::downgrade(self);
        crate::comments::open(&self.ctx, &item, move |total| {
            // The sheet reports the live comment count back.
            if let Some(p) = w.upgrade() {
                p.item.borrow_mut().stats.comments = total;
                p.refresh_counts();
                p.store();
            }
        });
    }

    pub fn open_share(&self) {
        crate::share::open(&self.ctx, &self.item());
    }

    fn teardown(&self) {
        self.finish_speed_hold(false);
        if self.active.get() {
            let (volume, muted) = self.player.audio_settings();
            self.ctx.store_audio(volume, muted);
        }
        self.active.set(false);
        for t in [&self.tick, &self.slide_timer, &self.click_timer] {
            if let Some(id) = t.borrow_mut().take() {
                id.remove();
            }
        }
        self.player.stop();
    }
}

impl Drop for VideoPage {
    fn drop(&mut self) {
        self.teardown();
    }
}
