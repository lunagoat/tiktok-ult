//! Paginated comment and reply sheet.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::ctx::Ctx;
use crate::model::{ago, compact, now_unix, Comment, Item};
use crate::{api_comments, icons, images};

struct Row {
    comment: RefCell<Comment>,
    parent: Option<String>,
    children: gtk::Box,
    more: gtk::Button,
    spinner: adw::Spinner,
    cursor: RefCell<String>,
    has_more: Cell<bool>,
    loaded: Cell<bool>,
    loading: Cell<bool>,
    heart: gtk::Image,
    likes: gtk::Label,
    like_button: gtk::Button,
    liking: Cell<bool>,
}

struct Sheet {
    ctx: Rc<Ctx>,
    item: String,
    dialog: glib::WeakRef<adw::Dialog>,
    title: gtk::Label,
    list: gtk::Box,
    scroll: gtk::ScrolledWindow,
    status: gtk::Label,
    action: gtk::Button,
    spinner: adw::Spinner,
    entry: gtk::Entry,
    send: gtk::Button,
    cancel: gtk::Button,
    rows: RefCell<Vec<Rc<Row>>>,
    cursor: RefCell<String>,
    has_more: Cell<bool>,
    loaded: Cell<bool>,
    loading: Cell<bool>,
    failed: Cell<bool>,
    posting: Cell<bool>,
    closed: Cell<bool>,
    reply: RefCell<Option<(String, String)>>,
    total: Cell<i64>,
    posts_before_total: Cell<i64>,
    on_count: Box<dyn Fn(i64)>,
}

fn text_button(text: &str) -> gtk::Button {
    let button = gtk::Button::with_label(text);
    button.add_css_class("flat");
    button.add_css_class("ttu-c-text-button");
    button
}

impl Sheet {
    fn count(&self, total: i64) {
        self.total.set(total.max(0));
        let title = format!("{} comments", compact(self.total.get()));
        self.title.set_text(&title);
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_title(&title);
        }
        (self.on_count)(self.total.get());
    }

    fn message(&self, text: &str, action: Option<&str>) {
        self.status.set_text(text);
        self.status.set_visible(!text.is_empty());
        self.action.set_visible(action.is_some());
        if let Some(label) = action {
            self.action.set_label(label);
        }
    }

    fn near_bottom(self: &Rc<Self>) {
        let a = self.scroll.vadjustment();
        if a.value() + a.page_size() >= a.upper() - 180.0 && !self.failed.get() {
            self.load();
        }
    }

    fn load(self: &Rc<Self>) {
        if self.closed.get() || self.loading.get() || !self.has_more.get() {
            return;
        }
        self.loading.set(true);
        self.failed.set(false);
        self.message("", None);
        self.spinner.set_visible(true);
        let cursor = self.cursor.borrow().clone();
        let first = !self.loaded.get();
        let bridge = self.ctx.bridge.clone();
        let item = self.item.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = api_comments::list(&bridge, &item, &cursor).await;
            let Some(s) = weak.upgrade().filter(|s| !s.closed.get()) else {
                return;
            };
            s.loading.set(false);
            s.spinner.set_visible(false);
            match result {
                Ok(page) => {
                    if first {
                        if let Some(total) = page.total {
                            s.count(total.saturating_add(s.posts_before_total.get()));
                        }
                    }
                    s.loaded.set(true);
                    s.has_more.set(
                        page.has_more
                            && !page.comments.is_empty()
                            && !page.cursor.is_empty()
                            && page.cursor != cursor,
                    );
                    *s.cursor.borrow_mut() = page.cursor;
                    for comment in page.comments {
                        s.insert(comment, None, false);
                    }
                    if s.rows.borrow().is_empty() {
                        s.message("No comments yet. Be the first to comment!", None);
                    }
                    // Also fill a viewport whose first page is shorter than the sheet.
                    let weak = Rc::downgrade(&s);
                    glib::idle_add_local_once(move || {
                        if let Some(s) = weak.upgrade() {
                            s.near_bottom();
                        }
                    });
                }
                Err(e) => {
                    s.failed.set(true);
                    if !s.ctx.logged_in() {
                        s.message("Log in to see comments", Some("Log in"));
                    } else {
                        s.message(&format!("Couldn't load comments: {e}"), Some("Try again"));
                    }
                }
            }
        });
    }

    fn insert(self: &Rc<Self>, comment: Comment, parent: Option<&Rc<Row>>, prepend: bool) {
        if self
            .rows
            .borrow()
            .iter()
            .any(|r| r.comment.borrow().id == comment.id)
        {
            return;
        }
        let root = gtk::Box::new(gtk::Orientation::Vertical, 4);
        root.add_css_class("ttu-c-comment");
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        line.set_valign(gtk::Align::Start);
        let avatar = gtk::Button::new();
        avatar.add_css_class("ttu-c-avatar");
        avatar.set_valign(gtk::Align::Start);
        avatar.set_child(Some(&images::avatar(
            &comment.user.avatar,
            if parent.is_some() { 28 } else { 36 },
            &comment.user.nickname,
        )));
        avatar.set_tooltip_text(Some("View profile"));
        line.append(&avatar);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 3);
        body.set_hexpand(true);
        let name = text_button(if comment.user.nickname.is_empty() {
            &comment.user.unique_id
        } else {
            &comment.user.nickname
        });
        name.add_css_class("ttu-c-name");
        name.set_halign(gtk::Align::Start);
        body.append(&name);
        let text = gtk::Label::new(Some(&comment.text));
        text.set_wrap(true);
        text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        text.set_xalign(0.0);
        text.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
        body.append(&text);
        let meta = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let time = gtk::Label::new(Some(&ago(comment.create_time, now_unix())));
        time.add_css_class("dim-label");
        let reply = text_button("Reply");
        reply.add_css_class("dim-label");
        meta.append(&time);
        meta.append(&reply);
        body.append(&meta);
        line.append(&body);
        let like_button = gtk::Button::new();
        like_button.add_css_class("flat");
        like_button.set_valign(gtk::Align::Start);
        like_button.set_tooltip_text(Some("Like comment"));
        let like_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let heart = icons::image(
            "heart",
            if comment.liked { "#fe2c55" } else { "#888888" },
            18,
        );
        let likes = gtk::Label::new(Some(&compact(comment.likes)));
        likes.add_css_class("ttu-c-like-count");
        like_box.append(&heart);
        like_box.append(&likes);
        like_button.set_child(Some(&like_box));
        line.append(&like_button);
        root.append(&line);
        let children = gtk::Box::new(gtk::Orientation::Vertical, 8);
        children.set_margin_start(if parent.is_some() { 0 } else { 46 });
        root.append(&children);
        let more = text_button(&format!("View {} replies", compact(comment.replies)));
        more.set_halign(gtk::Align::Start);
        more.set_margin_start(46);
        more.set_visible(parent.is_none() && comment.replies > 0);
        root.append(&more);
        let spinner = adw::Spinner::new();
        spinner.set_size_request(20, 20);
        spinner.set_halign(gtk::Align::Center);
        spinner.set_visible(false);
        root.append(&spinner);
        let row = Rc::new(Row {
            parent: parent.map(|p| p.comment.borrow().id.clone()),
            has_more: Cell::new(comment.replies > 0),
            comment: RefCell::new(comment),
            children,
            more,
            spinner,
            cursor: RefCell::new("0".into()),
            loaded: Cell::new(false),
            loading: Cell::new(false),
            heart,
            likes,
            like_button,
            liking: Cell::new(false),
        });
        let container = parent.map(|p| &p.children).unwrap_or(&self.list);
        if prepend {
            container.prepend(&root);
        } else {
            container.append(&root);
        }
        let weak = Rc::downgrade(self);
        let wr = Rc::downgrade(&row);
        let open_profile = move || {
            if let (Some(s), Some(r)) = (weak.upgrade(), wr.upgrade()) {
                if let Some(d) = s.dialog.upgrade() {
                    d.close();
                }
                crate::profile::open(&s.ctx, &r.comment.borrow().user);
            }
        };
        let open = open_profile.clone();
        avatar.connect_clicked(move |_| open());
        name.connect_clicked(move |_| open_profile());
        let weak = Rc::downgrade(self);
        let wr = Rc::downgrade(&row);
        reply.connect_clicked(move |_| {
            if let (Some(s), Some(r)) = (weak.upgrade(), wr.upgrade()) {
                let c = r.comment.borrow();
                let name = if c.user.unique_id.is_empty() {
                    &c.user.nickname
                } else {
                    &c.user.unique_id
                };
                *s.reply.borrow_mut() = Some((
                    r.parent.clone().unwrap_or_else(|| c.id.clone()),
                    name.clone(),
                ));
                s.entry
                    .set_placeholder_text(Some(&format!("Reply to @{name}")));
                s.cancel.set_visible(true);
                s.entry.grab_focus();
            }
        });
        let weak = Rc::downgrade(self);
        let wr = Rc::downgrade(&row);
        row.more.connect_clicked(move |_| {
            if let (Some(s), Some(r)) = (weak.upgrade(), wr.upgrade()) {
                s.load_replies(&r);
            }
        });
        let weak = Rc::downgrade(self);
        let wr = Rc::downgrade(&row);
        row.like_button.connect_clicked(move |_| {
            if let (Some(s), Some(r)) = (weak.upgrade(), wr.upgrade()) {
                s.like(&r);
            }
        });
        self.rows.borrow_mut().push(row);
    }

    fn load_replies(self: &Rc<Self>, row: &Rc<Row>) {
        if row.loading.get() || !row.has_more.get() {
            return;
        }
        row.loading.set(true);
        row.more.set_sensitive(false);
        row.spinner.set_visible(true);
        let bridge = self.ctx.bridge.clone();
        let item = self.item.clone();
        let id = row.comment.borrow().id.clone();
        let cursor = row.cursor.borrow().clone();
        let weak = Rc::downgrade(self);
        let wr = Rc::downgrade(row);
        glib::spawn_future_local(async move {
            let result = api_comments::replies(&bridge, &item, &id, &cursor).await;
            let (Some(s), Some(r)) = (weak.upgrade().filter(|s| !s.closed.get()), wr.upgrade())
            else {
                return;
            };
            r.loading.set(false);
            r.more.set_sensitive(true);
            r.spinner.set_visible(false);
            match result {
                Ok(page) => {
                    r.loaded.set(true);
                    r.has_more.set(
                        page.has_more
                            && !page.comments.is_empty()
                            && !page.cursor.is_empty()
                            && page.cursor != cursor,
                    );
                    *r.cursor.borrow_mut() = page.cursor;
                    for comment in page.comments {
                        s.insert(comment, Some(&r), false);
                    }
                    r.more.set_label("View more");
                    r.more.set_visible(r.has_more.get());
                }
                Err(e) => {
                    r.more.set_label("Couldn't load replies · Try again");
                    s.ctx.toast(&format!("Replies failed: {e}"));
                }
            }
        });
    }

    fn like(self: &Rc<Self>, row: &Rc<Row>) {
        if !self.ctx.require_login() || row.liking.get() {
            return;
        }
        row.liking.set(true);
        row.like_button.set_sensitive(false);
        let (id, on, previous) = {
            let mut c = row.comment.borrow_mut();
            let previous = c.likes;
            c.liked = !c.liked;
            c.likes = if c.liked {
                c.likes.saturating_add(1)
            } else {
                c.likes.saturating_sub(1).max(0)
            };
            (c.id.clone(), c.liked, previous)
        };
        refresh_like(row);
        let bridge = self.ctx.bridge.clone();
        let item = self.item.clone();
        let weak = Rc::downgrade(self);
        let wr = Rc::downgrade(row);
        glib::spawn_future_local(async move {
            let result = api_comments::like(&bridge, &item, &id, on).await;
            if let (Some(s), Some(r)) = (weak.upgrade().filter(|s| !s.closed.get()), wr.upgrade()) {
                r.liking.set(false);
                r.like_button.set_sensitive(true);
                if let Err(e) = result {
                    {
                        let mut c = r.comment.borrow_mut();
                        c.liked = !on;
                        c.likes = previous;
                    }
                    refresh_like(&r);
                    s.ctx.toast(&format!("Like failed: {e}"));
                }
            } else if let Some(r) = wr.upgrade() {
                r.liking.set(false);
                r.like_button.set_sensitive(true);
            }
        });
    }

    fn cancel_reply(&self) {
        self.reply.borrow_mut().take();
        self.entry.set_placeholder_text(Some("Add comment..."));
        self.cancel.set_visible(false);
    }

    fn post(self: &Rc<Self>) {
        if !self.ctx.require_login() || self.posting.get() {
            return;
        }
        let text = self.entry.text().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.posting.set(true);
        self.entry.set_sensitive(false);
        self.send.set_sensitive(false);
        self.cancel.set_sensitive(false);
        let parent = self.reply.borrow().as_ref().map(|(id, _)| id.clone());
        let bridge = self.ctx.bridge.clone();
        let item = self.item.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = api_comments::publish(&bridge, &item, &text, parent.as_deref()).await;
            let Some(s) = weak.upgrade() else { return };
            if s.closed.get() {
                if result.is_ok() {
                    (s.on_count)(s.total.get().saturating_add(1));
                }
                return;
            }
            s.posting.set(false);
            s.entry.set_sensitive(true);
            s.send.set_sensitive(true);
            s.cancel.set_sensitive(true);
            match result {
                Ok(comment) => {
                    let row = parent.as_ref().and_then(|id| {
                        s.rows
                            .borrow()
                            .iter()
                            .find(|r| r.comment.borrow().id == *id)
                            .cloned()
                    });
                    s.insert(comment, row.as_ref(), true);
                    if let Some(row) = row {
                        let replies = {
                            let mut c = row.comment.borrow_mut();
                            c.replies = c.replies.saturating_add(1);
                            c.replies
                        };
                        if !row.loaded.get() {
                            row.has_more.set(true);
                            row.more
                                .set_label(&format!("View {} replies", compact(replies)));
                            row.more.set_visible(true);
                        }
                    }
                    if !s.loaded.get() {
                        s.posts_before_total
                            .set(s.posts_before_total.get().saturating_add(1));
                    }
                    s.count(s.total.get().saturating_add(1));
                    if !s.failed.get() {
                        s.message("", None);
                    }
                    s.entry.set_text("");
                    s.cancel_reply();
                }
                Err(e) => s.ctx.toast(&format!("Comment failed: {e}")),
            }
        });
    }
}

fn refresh_like(row: &Row) {
    let c = row.comment.borrow();
    icons::set(
        &row.heart,
        "heart",
        if c.liked { "#fe2c55" } else { "#888888" },
    );
    row.likes.set_text(&compact(c.likes));
}

/// Open a comment sheet and report the live total to its caller.
pub fn open(ctx: &Rc<Ctx>, item: &Item, on_count: impl Fn(i64) + 'static) {
    let dialog = adw::Dialog::new();
    dialog.set_title(&format!("{} comments", compact(item.stats.comments)));
    dialog.set_presentation_mode(adw::DialogPresentationMode::BottomSheet);
    dialog.set_content_width(420);
    dialog.set_content_height(620);
    let title = gtk::Label::new(Some(&dialog.title()));
    title.add_css_class("heading");
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&title));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    let inner = gtk::Box::new(gtk::Orientation::Vertical, 12);
    inner.add_css_class("ttu-c-list");
    let list = gtk::Box::new(gtk::Orientation::Vertical, 16);
    inner.append(&list);
    let spinner = adw::Spinner::new();
    spinner.set_size_request(28, 28);
    spinner.set_halign(gtk::Align::Center);
    inner.append(&spinner);
    let status = gtk::Label::new(None);
    status.set_wrap(true);
    status.set_justify(gtk::Justification::Center);
    inner.append(&status);
    let action = gtk::Button::with_label("Try again");
    action.add_css_class("pill");
    action.set_halign(gtk::Align::Center);
    action.set_visible(false);
    inner.append(&action);
    scroll.set_child(Some(&inner));
    content.append(&scroll);
    content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let input = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    input.add_css_class("ttu-c-input");
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("Add comment..."));
    entry.set_hexpand(true);
    let cancel = gtk::Button::new();
    cancel.add_css_class("flat");
    cancel.set_child(Some(&icons::image("close", "#888888", 18)));
    cancel.set_tooltip_text(Some("Cancel reply"));
    cancel.set_visible(false);
    let send = gtk::Button::new();
    send.add_css_class("flat");
    send.set_child(Some(&icons::image("send", "#fe2c55", 24)));
    send.set_tooltip_text(Some("Send comment"));
    input.append(&entry);
    input.append(&cancel);
    input.append(&send);
    content.append(&input);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&content));
    dialog.set_child(Some(&toolbar));
    let sheet = Rc::new(Sheet {
        ctx: ctx.clone(),
        item: item.id.clone(),
        dialog: dialog.downgrade(),
        title,
        list,
        scroll,
        status,
        action,
        spinner,
        entry,
        send,
        cancel,
        rows: RefCell::new(Vec::new()),
        cursor: RefCell::new("0".into()),
        has_more: Cell::new(true),
        loaded: Cell::new(false),
        loading: Cell::new(false),
        failed: Cell::new(false),
        posting: Cell::new(false),
        closed: Cell::new(false),
        reply: RefCell::new(None),
        total: Cell::new(item.stats.comments.max(0)),
        posts_before_total: Cell::new(0),
        on_count: Box::new(on_count),
    });
    let weak = Rc::downgrade(&sheet);
    sheet.send.connect_clicked(move |_| {
        if let Some(s) = weak.upgrade() {
            s.post();
        }
    });
    let weak = Rc::downgrade(&sheet);
    sheet.entry.connect_activate(move |_| {
        if let Some(s) = weak.upgrade() {
            s.post();
        }
    });
    let weak = Rc::downgrade(&sheet);
    sheet.cancel.connect_clicked(move |_| {
        if let Some(s) = weak.upgrade() {
            s.cancel_reply();
        }
    });
    let weak = Rc::downgrade(&sheet);
    sheet.action.connect_clicked(move |_| {
        if let Some(s) = weak.upgrade() {
            if !s.ctx.logged_in() {
                s.ctx.start_login();
            } else {
                s.load();
            }
        }
    });
    add_drag_pan(&sheet.scroll);
    let adjustment = sheet.scroll.vadjustment();
    let weak = Rc::downgrade(&sheet);
    adjustment.connect_value_changed(move |_| {
        if let Some(s) = weak.upgrade() {
            s.near_bottom();
        }
    });
    let weak = Rc::downgrade(&sheet);
    adjustment.connect_changed(move |_| {
        if let Some(s) = weak.upgrade() {
            s.near_bottom();
        }
    });
    let weak = Rc::downgrade(&sheet);
    ctx.bridge.subscribe_while(move |event| {
        let Some(s) = weak.upgrade().filter(|s| !s.closed.get()) else {
            return false;
        };
        if matches!(event, crate::bridge::Event::Login(true)) && s.failed.get() {
            s.load();
        }
        true
    });
    sheet.load();
    // The dialog owns the state until close; state only holds a weak dialog.
    let keep = Rc::new(RefCell::new(Some(sheet)));
    dialog.connect_closed(move |_| {
        if let Some(s) = keep.borrow_mut().take() {
            s.closed.set(true);
        }
    });
    dialog.present(Some(&ctx.window));
}

/// Click-and-drag panning with momentum for a mouse, which GTK's
/// ScrolledWindow only does for touch. Runs in the capture phase so a drag
/// may start on a row's buttons; it only claims the pointer past a small
/// threshold, so plain clicks still reach them.
fn add_drag_pan(scroll: &gtk::ScrolledWindow) {
    struct Pan {
        start: Cell<f64>,
        claimed: Cell<bool>,
        // Recent (time µs, offset) samples for the release velocity.
        samples: RefCell<Vec<(i64, f64)>>,
        velocity: Cell<f64>, // px/s, in adjustment units
        last_frame: Cell<i64>,
        tick: RefCell<Option<gtk::TickCallbackId>>,
    }
    let pan = Rc::new(Pan {
        start: Cell::new(0.0),
        claimed: Cell::new(false),
        samples: RefCell::new(Vec::new()),
        velocity: Cell::new(0.0),
        last_frame: Cell::new(0),
        tick: RefCell::new(None),
    });
    let stop_coast = |p: &Pan| {
        if let Some(id) = p.tick.borrow_mut().take() {
            id.remove();
        }
    };

    let drag = gtk::GestureDrag::new();
    drag.set_button(gtk::gdk::BUTTON_PRIMARY);
    drag.set_propagation_phase(gtk::PropagationPhase::Capture);
    let (p, sw) = (pan.clone(), scroll.downgrade());
    drag.connect_drag_begin(move |_, _, _| {
        let Some(sw) = sw.upgrade() else { return };
        stop_coast(&p);
        p.claimed.set(false);
        p.start.set(sw.vadjustment().value());
        p.samples.borrow_mut().clear();
    });
    let (p, sw) = (pan.clone(), scroll.downgrade());
    drag.connect_drag_update(move |g, _, dy| {
        let Some(sw) = sw.upgrade() else { return };
        if !p.claimed.get() {
            if dy.abs() < 8.0 {
                return;
            }
            p.claimed.set(true);
            g.set_state(gtk::EventSequenceState::Claimed);
        }
        let a = sw.vadjustment();
        let max = (a.upper() - a.page_size()).max(a.lower());
        a.set_value((p.start.get() - dy).clamp(a.lower(), max));
        let mut s = p.samples.borrow_mut();
        s.push((glib::monotonic_time(), dy));
        if s.len() > 6 {
            s.remove(0);
        }
    });
    let (p, sw) = (pan.clone(), scroll.downgrade());
    drag.connect_drag_end(move |_, _, _| {
        let Some(sw) = sw.upgrade() else { return };
        if !p.claimed.replace(false) {
            return;
        }
        let v = {
            let s = p.samples.borrow();
            match (s.first(), s.last()) {
                (Some(a), Some(b)) if b.0 - a.0 > 0 && glib::monotonic_time() - b.0 < 80_000 => {
                    -(b.1 - a.1) / ((b.0 - a.0) as f64 / 1e6)
                }
                _ => 0.0,
            }
        };
        if v.abs() < 60.0 {
            return;
        }
        p.velocity.set(v.clamp(-6000.0, 6000.0));
        p.last_frame.set(0);
        let p2 = p.clone();
        let id = sw.add_tick_callback(move |w, clock| {
            let Some(sw) = w.downcast_ref::<gtk::ScrolledWindow>() else {
                return glib::ControlFlow::Break;
            };
            let now = clock.frame_time();
            let last = p2.last_frame.replace(now);
            if last == 0 {
                return glib::ControlFlow::Continue;
            }
            let dt = (now - last) as f64 / 1e6;
            let v = p2.velocity.get() * (-dt * 4.0).exp(); // friction
            p2.velocity.set(v);
            let a = sw.vadjustment();
            let max = (a.upper() - a.page_size()).max(a.lower());
            let next = (a.value() + v * dt).clamp(a.lower(), max);
            a.set_value(next);
            if v.abs() < 20.0 || next <= a.lower() || next >= max {
                p2.tick.borrow_mut().take();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        *p.tick.borrow_mut() = Some(id);
    });
    scroll.add_controller(drag);

    let p_unrealize = pan.clone();
    scroll.connect_unrealize(move |_| {
        stop_coast(&p_unrealize);
    });

    // A wheel/touchpad scroll stops the coast.
    let scroll_ctl = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    scroll_ctl.set_propagation_phase(gtk::PropagationPhase::Capture);
    let p = pan.clone();
    scroll_ctl.connect_scroll(move |_, _, _| {
        stop_coast(&p);
        glib::Propagation::Proceed
    });
    scroll.add_controller(scroll_ctl);
}
