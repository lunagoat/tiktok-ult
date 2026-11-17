//! Search and the bottom-bar "Discover" tab.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{glib, pango};

use crate::api_search;
use crate::ctx::Ctx;
use crate::feed::Loader;
use crate::grid::VideoGrid;
use crate::icons;
use crate::images;
use crate::model::{compact, Author};
use crate::profile;

const TAB_KEYS: [&str; 3] = ["top", "videos", "users"];

// ------------------------------------------------------------------ Pane
//
// A scrolled result area with a centred status overlay (loading, error, login
// prompt, "No results"). The grid/user list keeps its own pagination state.

struct Pane {
    root: gtk::Overlay,
    status: gtk::Box,
    spinner: adw::Spinner,
    label: gtk::Label,
    login: gtk::Button,
}

impl Pane {
    fn new(ctx: &Rc<Ctx>, sw: &gtk::ScrolledWindow) -> Pane {
        let root = gtk::Overlay::new();
        root.add_css_class("ttu-s-pane");
        root.set_child(Some(sw));

        let status = gtk::Box::new(gtk::Orientation::Vertical, 14);
        status.set_halign(gtk::Align::Center);
        status.set_valign(gtk::Align::Center);
        status.set_margin_start(28);
        status.set_margin_end(28);
        status.set_visible(false);

        let spinner = adw::Spinner::new();
        spinner.set_size_request(34, 34);
        spinner.set_halign(gtk::Align::Center);

        let label = gtk::Label::new(None);
        label.set_wrap(true);
        label.set_justify(gtk::Justification::Center);
        label.add_css_class("ttu-status");

        let login = gtk::Button::with_label("Log in");
        login.add_css_class("pill");
        login.add_css_class("suggested-action");
        login.set_halign(gtk::Align::Center);
        login.set_visible(false);
        let c = ctx.clone();
        login.connect_clicked(move |_| c.start_login());

        status.append(&spinner);
        status.append(&label);
        status.append(&login);
        root.add_overlay(&status);

        Pane { root, status, spinner, label, login }
    }

    fn show_loading(&self) {
        self.spinner.set_visible(true);
        self.label.set_visible(false);
        self.login.set_visible(false);
        self.status.set_visible(true);
    }

    fn message(&self, text: &str, login: bool) {
        self.spinner.set_visible(false);
        self.label.set_text(text);
        self.label.set_visible(true);
        self.login.set_visible(login);
        self.status.set_visible(true);
    }

    fn hide_status(&self) {
        self.status.set_visible(false);
    }
}

fn scrolled() -> gtk::ScrolledWindow {
    let sw = gtk::ScrolledWindow::new();
    sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    sw.set_vexpand(true);
    sw.set_hexpand(true);
    sw
}

// -------------------------------------------------------------- grid tabs

struct GridTab {
    pane: Pane,
    grid: VideoGrid,
    /// Offset/cursor for the next page.
    offset: Rc<RefCell<String>>,
    /// `log_pb.impr_id` from the previous response.
    search_id: Rc<RefCell<String>>,
    /// Set once TikTok says there is nothing more.
    done: Rc<Cell<bool>>,
    loaded: Cell<bool>,
}

fn grid_tab(ctx: &Rc<Ctx>, title: &str) -> GridTab {
    let sw = scrolled();
    let grid = VideoGrid::new(ctx, title);
    // The pane draws its own "No results" message, so the grid stays quiet
    // when it is empty.
    grid.set_empty_text("");
    grid.widget().set_margin_bottom(16);
    sw.set_child(Some(grid.widget()));
    grid.attach_scroll(&sw);
    GridTab {
        pane: Pane::new(ctx, &sw),
        grid,
        offset: Rc::new(RefCell::new(String::new())),
        search_id: Rc::new(RefCell::new(String::new())),
        done: Rc::new(Cell::new(false)),
        loaded: Cell::new(false),
    }
}

// -------------------------------------------------------------- users tab

struct UserTab {
    pane: Pane,
    sw: gtk::ScrolledWindow,
    list: gtk::Box,
    spinner: adw::Spinner,
    cursor: Rc<RefCell<String>>,
    search_id: Rc<RefCell<String>>,
    seen: RefCell<HashSet<String>>,
    rows: Cell<usize>,
    started: Cell<bool>,
    loading: Cell<bool>,
    exhausted: Cell<bool>,
}

fn user_tab(ctx: &Rc<Ctx>) -> UserTab {
    let sw = scrolled();
    let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list.add_css_class("ttu-s-users");
    list.set_valign(gtk::Align::Start);

    let spinner = adw::Spinner::new();
    spinner.set_size_request(24, 24);
    spinner.set_halign(gtk::Align::Center);
    spinner.set_margin_top(14);
    spinner.set_margin_bottom(14);
    spinner.set_visible(false);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&list);
    content.append(&spinner);
    content.set_valign(gtk::Align::Start);
    sw.set_child(Some(&content));

    UserTab {
        pane: Pane::new(ctx, &sw),
        sw,
        list,
        spinner,
        cursor: Rc::new(RefCell::new(String::new())),
        search_id: Rc::new(RefCell::new(String::new())),
        seen: RefCell::new(HashSet::new()),
        rows: Cell::new(0),
        started: Cell::new(false),
        loading: Cell::new(false),
        exhausted: Cell::new(false),
    }
}

fn user_row(ctx: &Rc<Ctx>, author: &Author, followers: i64) -> gtk::Widget {
    let name = if author.nickname.is_empty() { author.unique_id.clone() } else { author.nickname.clone() };
    let row = gtk::Button::new();
    row.add_css_class("ttu-s-user");
    row.set_focus_on_click(false);

    let hb = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    hb.set_margin_start(14);
    hb.set_margin_end(14);
    hb.set_margin_top(8);
    hb.set_margin_bottom(8);
    hb.append(&images::avatar(&author.avatar, 48, &name));

    let vb = gtk::Box::new(gtk::Orientation::Vertical, 2);
    vb.set_valign(gtk::Align::Center);
    vb.set_hexpand(true);

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    top.set_hexpand(true);
    let nick = gtk::Label::new(Some(&name));
    nick.add_css_class("ttu-s-user-name");
    nick.set_xalign(0.0);
    nick.set_ellipsize(pango::EllipsizeMode::End);
    nick.set_hexpand(true);
    top.append(&nick);
    if author.verified {
        top.append(&icons::image("verified", "#20d5ec", 14));
    }
    vb.append(&top);

    let sub_text = if author.unique_id.is_empty() {
        format!("{} followers", compact(followers))
    } else {
        format!("@{} · {} followers", author.unique_id, compact(followers))
    };
    let sub = gtk::Label::new(Some(&sub_text));
    sub.add_css_class("ttu-s-user-sub");
    sub.set_xalign(0.0);
    sub.set_ellipsize(pango::EllipsizeMode::End);
    vb.append(&sub);

    hb.append(&vb);
    row.set_child(Some(&hb));

    let c = ctx.clone();
    let a = author.clone();
    row.connect_clicked(move |_| profile::open(&c, &a));
    row.upcast()
}

// ------------------------------------------------------------------ Inner
//
// One search's results; rebuilt from scratch for every new query so a slow
// response for an old query can never leak into the current one.

#[derive(Clone, Copy, PartialEq, Eq)]
enum Which {
    Top,
    Videos,
    Users,
}

struct Inner {
    ctx: Rc<Ctx>,
    query: String,
    top: GridTab,
    videos: GridTab,
    users: UserTab,
}

impl Inner {
    fn new(ctx: &Rc<Ctx>, query: &str) -> Rc<Inner> {
        let inner = Rc::new(Inner {
            ctx: ctx.clone(),
            query: query.to_string(),
            top: grid_tab(ctx, "Search"),
            videos: grid_tab(ctx, "Search"),
            users: user_tab(ctx),
        });
        let w = Rc::downgrade(&inner);
        inner.users.sw.vadjustment().connect_value_changed(move |a| {
            if a.value() + a.page_size() >= a.upper() - 400.0 {
                if let Some(i) = w.upgrade() {
                    Inner::fetch_users(&i);
                }
            }
        });
        inner
    }

    /// Fetch a tab's first page, once per query.
    fn ensure(self_rc: &Rc<Inner>, which: Which) {
        match which {
            Which::Top | Which::Videos => {
                let tab = if which == Which::Top { &self_rc.top } else { &self_rc.videos };
                if tab.loaded.replace(true) {
                    return;
                }
                Inner::load_grid(self_rc, which);
            }
            Which::Users => {
                if self_rc.users.started.replace(true) {
                    return;
                }
                self_rc.users.pane.show_loading();
                Inner::fetch_users(self_rc);
            }
        }
    }

    fn load_grid(self_rc: &Rc<Inner>, which: Which) {
        let tab = if which == Which::Top { &self_rc.top } else { &self_rc.videos };
        let grid = tab.grid.clone();
        let offset = tab.offset.clone();
        let search_id = tab.search_id.clone();
        let done = tab.done.clone();
        let bridge = self_rc.ctx.bridge.clone();
        let keyword = self_rc.query.clone();
        let w = Rc::downgrade(self_rc);

        let loader: Loader = Rc::new(move || {
            let bridge = bridge.clone();
            let keyword = keyword.clone();
            let (offset, search_id, done, w) = (offset.clone(), search_id.clone(), done.clone(), w.clone());
            Box::pin(async move {
                if done.get() {
                    return Ok(Vec::new());
                }
                let (off, sid) = (offset.borrow().clone(), search_id.borrow().clone());
                let r = match which {
                    Which::Top => api_search::top(&bridge, &keyword, &off, &sid).await,
                    _ => api_search::videos(&bridge, &keyword, &off, &sid).await,
                };
                let Some(inner) = w.upgrade() else { return Ok(Vec::new()) };
                let (grid, pane) = match which {
                    Which::Top => (&inner.top.grid, &inner.top.pane),
                    _ => (&inner.videos.grid, &inner.videos.pane),
                };
                match r {
                    Ok(page) => {
                        if !page.search_id.is_empty() {
                            *search_id.borrow_mut() = page.search_id;
                        }
                        if !page.cursor.is_empty() {
                            *offset.borrow_mut() = page.cursor;
                        }
                        if !page.has_more {
                            done.set(true);
                        }
                        if page.items.is_empty() && grid.len() == 0 {
                            pane.message("No results", false);
                        } else {
                            pane.hide_status();
                        }
                        Ok(page.items)
                    }
                    Err(e) => {
                        done.set(true);
                        if !inner.ctx.logged_in() {
                            pane.message("Log in to search", true);
                        } else if grid.len() == 0 {
                            pane.message(&e, false);
                        } else {
                            inner.ctx.toast(&e);
                        }
                        Ok(Vec::new())
                    }
                }
            })
        });
        grid.set_loader(loader);
    }

    fn fetch_users(self_rc: &Rc<Inner>) {
        let u = &self_rc.users;
        if !u.started.get() || u.loading.get() || u.exhausted.get() {
            return;
        }
        u.loading.set(true);
        // The footer spinner would be the only content of an empty list; the
        // centred pane spinner already covers the first page.
        u.spinner.set_visible(u.rows.get() > 0);

        let bridge = self_rc.ctx.bridge.clone();
        let keyword = self_rc.query.clone();
        let cursor = u.cursor.clone();
        let search_id = u.search_id.clone();
        let w = Rc::downgrade(self_rc);

        glib::spawn_future_local(async move {
            let (cur, sid) = (cursor.borrow().clone(), search_id.borrow().clone());
            let r = api_search::users(&bridge, &keyword, &cur, &sid).await;
            let Some(inner) = w.upgrade() else { return };
            let u = &inner.users;
            u.loading.set(false);
            u.spinner.set_visible(false);
            match r {
                Ok(page) => {
                    if !page.search_id.is_empty() {
                        *search_id.borrow_mut() = page.search_id;
                    }
                    if !page.cursor.is_empty() {
                        *cursor.borrow_mut() = page.cursor;
                    }
                    if !page.has_more || page.users.is_empty() {
                        u.exhausted.set(true);
                    }
                    inner.append_users(page.users);
                    if u.rows.get() == 0 {
                        u.pane.message("No results", false);
                    } else {
                        u.pane.hide_status();
                    }
                }
                Err(e) => {
                    u.exhausted.set(true);
                    if !inner.ctx.logged_in() {
                        u.pane.message("Log in to search", true);
                    } else if u.rows.get() == 0 {
                        u.pane.message(&e, false);
                    } else {
                        inner.ctx.toast(&e);
                    }
                }
            }
        });
    }

    fn append_users(&self, users: Vec<(Author, i64)>) {
        for (author, followers) in users {
            let key = if author.id.is_empty() { author.sec_uid.clone() } else { author.id.clone() };
            if key.is_empty() || !self.users.seen.borrow_mut().insert(key) {
                continue;
            }
            self.users.rows.set(self.users.rows.get() + 1);
            self.users.list.append(&user_row(&self.ctx, &author, followers));
        }
    }
}

// ------------------------------------------------------------- Discover tab

/// Content of the bottom-bar "Discover" tab.
pub fn tab(ctx: &Rc<Ctx>) -> gtk::Widget {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.add_css_class("ttu-s-page");

    let header = gtk::Box::new(gtk::Orientation::Vertical, 0);
    header.set_margin_start(12);
    header.set_margin_end(12);
    header.set_margin_top(10);
    header.set_margin_bottom(4);

    // A button dressed up as the search field; the real (focusable) entry
    // lives on the search page.
    let fake = gtk::Button::new();
    fake.add_css_class("ttu-s-discover-entry");
    fake.set_focus_on_click(false);
    let hb = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    hb.set_margin_start(12);
    hb.set_margin_end(12);
    hb.set_margin_top(2);
    hb.set_margin_bottom(2);
    hb.append(&icons::image("search", "rgba(255,255,255,0.55)", 18));
    let ph = gtk::Label::new(Some("Search TikTok"));
    ph.add_css_class("ttu-s-placeholder");
    ph.set_xalign(0.0);
    ph.set_hexpand(true);
    hb.append(&ph);
    fake.set_child(Some(&hb));
    header.append(&fake);
    page.append(&header);

    let sw = scrolled();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let heading = gtk::Label::new(Some("Trending"));
    heading.add_css_class("ttu-s-heading");
    heading.set_xalign(0.0);
    heading.set_margin_start(14);
    heading.set_margin_end(14);
    heading.set_margin_top(10);
    heading.set_margin_bottom(10);
    content.append(&heading);
    let grid = VideoGrid::new(ctx, "Trending");
    grid.set_empty_text("Couldn't load trending videos");
    content.append(grid.widget());
    content.set_margin_bottom(16);
    sw.set_child(Some(&content));
    grid.attach_scroll(&sw);
    page.append(&sw);

    let loaded = Rc::new(Cell::new(false));
    let c = ctx.clone();
    let g = grid.clone();
    page.connect_map(move |_| {
        if loaded.replace(true) {
            return;
        }
        let b = c.bridge.clone();
        let loader: Loader = Rc::new(move || {
            let b = b.clone();
            Box::pin(async move { crate::api::explore(&b, 120).await })
        });
        g.set_loader(loader);
    });

    let c = ctx.clone();
    fake.connect_clicked(move |_| open(&c, None));

    page.upcast()
}

// ------------------------------------------------------------ search page

/// Push a search page; with `query` it starts with those results.
pub fn open(ctx: &Rc<Ctx>, query: Option<&str>) {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("ttu-s-page");

    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    bar.add_css_class("ttu-s-topbar");
    let back = icons::button("back", "#ffffff", 24, "Back");
    let c = ctx.clone();
    back.connect_clicked(move |_| c.pop());
    let entry = gtk::SearchEntry::new();
    entry.set_placeholder_text(Some("Search TikTok"));
    entry.set_hexpand(true);
    entry.add_css_class("ttu-s-entry");
    entry.set_text(query.unwrap_or(""));
    bar.append(&back);
    bar.append(&entry);
    root.append(&bar);

    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    stack.set_transition_duration(120);
    stack.set_vexpand(true);

    let hint = adw::StatusPage::new();
    hint.set_title("Search TikTok");
    hint.set_description(Some("Find videos, people and hashtags."));
    hint.add_css_class("ttu-s-hint");
    stack.add_named(&hint, Some("hint"));
    stack.set_visible_child_name("hint");

    let seg = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    seg.add_css_class("ttu-s-seg");
    seg.set_homogeneous(true);
    seg.set_visible(false);
    let b_top = seg_button("Top");
    let b_videos = seg_button("Videos");
    let b_users = seg_button("Users");
    let buttons = [b_top.clone(), b_videos.clone(), b_users.clone()];
    for b in &buttons {
        seg.append(b);
    }
    root.append(&seg);
    root.append(&stack);

    let current: Rc<RefCell<Option<Rc<Inner>>>> = Rc::new(RefCell::new(None));
    // Result tab that is selected, so the suggestion list knows which page to
    // go back to once it is dismissed.
    let active: Rc<Cell<usize>> = Rc::new(Cell::new(0));

    // Weak back-references to the segment buttons: their click handlers must
    // not keep the buttons (and so the whole page) alive.
    let weaks: Vec<glib::WeakRef<gtk::Button>> = buttons.iter().map(|b| b.downgrade()).collect();
    for (i, b) in buttons.iter().enumerate() {
        let (st, cur) = (stack.clone(), current.clone());
        let weaks = weaks.clone();
        let act = active.clone();
        b.connect_clicked(move |_| {
            seg_set_active(&weaks, i);
            st.set_visible_child_name(TAB_KEYS[i]);
            act.set(i);
            let inner = cur.borrow().clone();
            if let Some(inner) = inner {
                Inner::ensure(&inner, which_of(i));
            }
        });
    }

    {
        let (c, st, cur) = (ctx.clone(), stack.clone(), current.clone());
        let (buttons, seg) = (buttons.clone(), seg.clone());
        let act = active.clone();
        entry.connect_activate(move |e| {
            let q = e.text().trim().to_string();
            if !q.is_empty() {
                run(&c, &st, &cur, &seg, &buttons, &act, &q);
            }
        });
    }
    // Suggestions while typing: a list that replaces the results until a
    // suggestion is picked or Enter is pressed.
    {
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("ttu-list");
        let sw = gtk::ScrolledWindow::new();
        sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        sw.set_child(Some(&list));
        stack.add_named(&sw, Some("sug"));

        // Bumped whenever the typed text changes or a search starts, so a
        // slow answer for older text is dropped.
        let seq = Rc::new(std::cell::Cell::new(0u64));
        // The query whose results are showing; typing it again (or the delayed
        // change signal after picking it) must not reopen the list.
        let shown: Rc<RefCell<String>> = Rc::new(RefCell::new(query.unwrap_or("").trim().to_string()));
        let words: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        entry.set_search_delay(220);
        {
            let (c, st, seg, list) = (ctx.clone(), stack.clone(), seg.clone(), list.clone());
            let (seq, shown, words) = (seq.clone(), shown.clone(), words.clone());
            let (cur, act) = (current.clone(), active.clone());
            entry.connect_search_changed(move |e| {
                let n = seq.get() + 1;
                seq.set(n);
                let q = e.text().trim().to_string();
                if q.is_empty() || q == *shown.borrow() {
                    // Clearing the entry (or retyping the query whose results
                    // are showing) must not leave an older suggestion list on
                    // screen.
                    restore_view(&st, &seg, &cur, act.get());
                    return;
                }
                let (bridge, st, seg, list) = (c.bridge.clone(), st.clone(), seg.clone(), list.clone());
                let (seq, words) = (seq.clone(), words.clone());
                let (cur, act) = (cur.clone(), act.clone());
                glib::spawn_future_local(async move {
                    let found = match api_search::suggest(&bridge, &q).await {
                        Ok(found) => found,
                        Err(_) => {
                            // A failed/slow answer for this text leaves no
                            // suggestions at all, so drop the previous list.
                            if seq.get() == n {
                                restore_view(&st, &seg, &cur, act.get());
                            }
                            return;
                        }
                    };
                    if seq.get() != n {
                        return;
                    }
                    if found.is_empty() {
                        restore_view(&st, &seg, &cur, act.get());
                        return;
                    }
                    list.remove_all();
                    for w in &found {
                        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                        row.set_margin_top(11);
                        row.set_margin_bottom(11);
                        row.set_margin_start(16);
                        row.set_margin_end(16);
                        let ic = icons::image("search", "#ffffff", 18);
                        ic.set_opacity(0.6);
                        row.append(&ic);
                        let l = gtk::Label::new(Some(w));
                        l.set_xalign(0.0);
                        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
                        row.append(&l);
                        list.append(&row);
                    }
                    *words.borrow_mut() = found;
                    seg.set_visible(false);
                    st.set_visible_child_name("sug");
                });
            });
        }
        {
            // Enter: whatever is still in flight must not cover the results.
            let (seq, shown) = (seq.clone(), shown.clone());
            entry.connect_activate(move |e| {
                seq.set(seq.get() + 1);
                *shown.borrow_mut() = e.text().trim().to_string();
            });
        }
        {
            let (c, st, cur) = (ctx.clone(), stack.clone(), current.clone());
            let (buttons, seg, entry) = (buttons.clone(), seg.clone(), entry.downgrade());
            let act = active.clone();
            list.connect_row_activated(move |_, row| {
                let Some(q) = words.borrow().get(row.index().max(0) as usize).cloned() else { return };
                seq.set(seq.get() + 1);
                *shown.borrow_mut() = q.clone();
                if let Some(e) = entry.upgrade() {
                    e.set_text(&q);
                    e.set_position(-1);
                }
                run(&c, &st, &cur, &seg, &buttons, &act, &q);
            });
        }
    }
    {
        // The window's key handler ignores Escape while an entry has focus;
        // GtkSearchEntry still reports it as "stop search".
        let c = ctx.clone();
        entry.connect_stop_search(move |_| c.pop());
    }

    let page = ctx.push("Search", &root);
    let e = entry.clone();
    page.connect_shown(move |_| {
        let e = e.clone();
        glib::idle_add_local_once(move || {
            e.grab_focus();
        });
    });

    if let Some(q) = query {
        let q = q.trim();
        if !q.is_empty() {
            run(ctx, &stack, &current, &seg, &buttons, &active, q);
        }
    }
}

fn seg_button(label: &str) -> gtk::Button {
    let b = gtk::Button::with_label(label);
    b.add_css_class("ttu-s-segbtn");
    b.set_focus_on_click(false);
    b
}

fn which_of(i: usize) -> Which {
    match i {
        1 => Which::Videos,
        2 => Which::Users,
        _ => Which::Top,
    }
}

fn seg_set_active(weaks: &[glib::WeakRef<gtk::Button>], active: usize) {
    for (i, w) in weaks.iter().enumerate() {
        if let Some(b) = w.upgrade() {
            if i == active {
                b.add_css_class("active");
            } else {
                b.remove_css_class("active");
            }
        }
    }
}

/// Leave the suggestion list (if it is what is on screen) and show the
/// results page that was visible before suggestions started, or the hint page
/// when no search has run yet.
fn restore_view(
    stack: &gtk::Stack,
    seg: &gtk::Box,
    current: &Rc<RefCell<Option<Rc<Inner>>>>,
    active: usize,
) {
    if stack.visible_child_name().as_deref() != Some("sug") {
        return;
    }
    let has_results = current.borrow().is_some();
    seg.set_visible(has_results);
    if !has_results {
        if stack.child_by_name("hint").is_some() {
            stack.set_visible_child_name("hint");
        }
        return;
    }
    let name = TAB_KEYS[active.min(TAB_KEYS.len() - 1)];
    if stack.child_by_name(name).is_some() {
        stack.set_visible_child_name(name);
    }
}

fn run(
    ctx: &Rc<Ctx>,
    stack: &gtk::Stack,
    current: &Rc<RefCell<Option<Rc<Inner>>>>,
    seg: &gtk::Box,
    buttons: &[gtk::Button; 3],
    active: &Rc<Cell<usize>>,
    query: &str,
) {
    for name in ["hint", "top", "videos", "users"] {
        if let Some(child) = stack.child_by_name(name) {
            stack.remove(&child);
        }
    }
    let inner = Inner::new(ctx, query);
    stack.add_named(&inner.top.pane.root, Some("top"));
    stack.add_named(&inner.videos.pane.root, Some("videos"));
    stack.add_named(&inner.users.pane.root, Some("users"));
    *current.borrow_mut() = Some(inner.clone());

    seg.set_visible(true);
    active.set(0);
    for (i, b) in buttons.iter().enumerate() {
        if i == 0 {
            b.add_css_class("active");
        } else {
            b.remove_css_class("active");
        }
    }
    stack.set_visible_child_name("top");
    Inner::ensure(&inner, Which::Top);
}
