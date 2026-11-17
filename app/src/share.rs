//! Share sheet: send to friends, copy link, download, open in browser.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{glib, pango};

use crate::ctx::Ctx;
use crate::icons;
use crate::images;
use crate::model::Item;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recipient {
    pub id: String,
    pub name: String,
    pub username: Option<String>,
    pub avatar: String,
    pub conversation_index: Option<i64>,
}

impl Recipient {
    pub fn matches(&self, other: &Recipient) -> bool {
        if self.id == other.id {
            return true;
        }
        if let (Some(u1), Some(u2)) = (&self.username, &other.username) {
            return u1.eq_ignore_ascii_case(u2);
        }
        if self.name.eq_ignore_ascii_case(&other.name) {
            return true;
        }
        if let Some(ref u) = self.username {
            if u.eq_ignore_ascii_case(&other.name) {
                return true;
            }
        }
        if let Some(ref u) = other.username {
            if u.eq_ignore_ascii_case(&self.name) {
                return true;
            }
        }
        false
    }
}

type RefreshFn = Rc<dyn Fn()>;
type RefreshSlot = Rc<RefCell<Option<RefreshFn>>>;

fn install_css() {
    thread_local! {
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if INSTALLED.with(|i| i.replace(true)) {
        return;
    }
    let provider = gtk::CssProvider::new();
    provider.load_from_string(
        r#"
        .ttu-share-title {
            font-size: 14.5px;
            font-weight: 700;
            color: #ffffff;
        }
        .ttu-share-check {
            background-color: #fe2c55;
            border-radius: 999px;
            border: 2px solid #000000;
            min-width: 18px;
            min-height: 18px;
        }
        .ttu-share-name {
            font-size: 11.5px;
            color: rgba(255, 255, 255, 0.75);
        }
        .ttu-share-chip {
            padding: 4px;
            border-radius: 12px;
            background: transparent;
        }
        .ttu-share-chip:hover {
            background: rgba(255, 255, 255, 0.08);
        }
        .ttu-share-more-circle {
            background: rgba(255, 255, 255, 0.10);
            border-radius: 999px;
        }
        .ttu-share-more-circle:hover {
            background: rgba(255, 255, 255, 0.16);
        }
        .ttu-share-search-row {
            padding: 6px 10px;
            border-radius: 10px;
        }
        .ttu-share-search-row:hover {
            background-color: rgba(255, 255, 255, 0.08);
        }
        "#,
    );
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn row(icon: &str, title: &str, subtitle: &str) -> adw::ActionRow {
    let r = adw::ActionRow::new();
    r.set_title(title);
    if !subtitle.is_empty() {
        r.set_subtitle(subtitle);
    }
    r.add_prefix(&icons::image(icon, "#ffffff", 22));
    r.set_activatable(true);
    r
}

pub fn download_dir() -> PathBuf {
    glib::user_special_dir(glib::UserDirectory::Videos)
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| ".".into())
        .join("TikTok")
}

/// Download the post's media into ~/Videos/TikTok (runs in the background).
pub fn download(ctx: &Rc<Ctx>, item: &Item) {
    let dir = download_dir();
    let base = format!("{}_{}", item.author.unique_id, item.id);
    let mut jobs: Vec<(Vec<String>, String)> = Vec::new();
    if item.is_photo() {
        for (i, p) in item.photos.iter().enumerate() {
            jobs.push((vec![p.url.clone()], format!("{base}_{:02}.jpg", i + 1)));
        }
    } else {
        jobs.push((item.video.play_urls(0), format!("{base}.mp4")));
    }
    ctx.toast("Downloading…");
    let (tx, rx) = async_channel::bounded::<Result<PathBuf, String>>(1);
    std::thread::spawn(move || {
        let run = || -> Result<PathBuf, String> {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let mut last = dir.clone();
            for (urls, name) in &jobs {
                let bytes = urls
                    .iter()
                    .find_map(|u| crate::images::fetch_bytes(u).filter(|b| b.len() > 1024))
                    .ok_or("download failed")?;
                last = dir.join(name);
                std::fs::write(&last, bytes).map_err(|e| e.to_string())?;
            }
            Ok(if jobs.len() > 1 { dir.clone() } else { last })
        };
        let _ = tx.send_blocking(run());
    });
    let ctx = ctx.clone();
    glib::spawn_future_local(async move {
        match rx.recv().await {
            Ok(Ok(path)) => {
                let t = adw::Toast::new(&format!("Saved to {}", path.display()));
                t.set_button_label(Some("Show"));
                let c = ctx.clone();
                t.connect_button_clicked(move |_| {
                    let f = gtk::gio::File::for_path(&path);
                    gtk::FileLauncher::new(Some(&f)).open_containing_folder(
                        Some(&c.window),
                        gtk::gio::Cancellable::NONE,
                        |_| {},
                    );
                });
                ctx.toasts.add_toast(t);
            }
            Ok(Err(e)) => ctx.toast(&format!("Download failed: {e}")),
            Err(_) => {}
        }
    });
}

fn recipient_chip(
    recipient: &Recipient,
    selected: bool,
    on_toggle: impl Fn() + 'static,
) -> gtk::Button {
    let btn = gtk::Button::new();
    btn.add_css_class("flat");
    btn.add_css_class("ttu-share-chip");
    btn.set_focus_on_click(false);
    btn.set_tooltip_text(Some(&recipient.name));

    let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    col.set_halign(gtk::Align::Center);
    col.set_valign(gtk::Align::Center);
    col.set_size_request(62, 74);

    let overlay = gtk::Overlay::new();
    let av = images::avatar(&recipient.avatar, 48, &recipient.name);
    av.set_halign(gtk::Align::Center);
    overlay.set_child(Some(&av));

    let check_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    check_box.set_size_request(18, 18);
    check_box.set_halign(gtk::Align::End);
    check_box.set_valign(gtk::Align::End);
    check_box.add_css_class("ttu-share-check");
    let check_icon = icons::image("check", "#ffffff", 14);
    check_icon.set_halign(gtk::Align::Center);
    check_icon.set_valign(gtk::Align::Center);
    check_box.append(&check_icon);
    check_box.set_visible(selected);
    overlay.add_overlay(&check_box);

    col.append(&overlay);

    let lbl = gtk::Label::new(Some(&recipient.name));
    lbl.set_ellipsize(pango::EllipsizeMode::End);
    lbl.set_max_width_chars(8);
    lbl.set_single_line_mode(true);
    lbl.set_xalign(0.5);
    lbl.add_css_class("ttu-share-name");
    col.append(&lbl);

    btn.set_child(Some(&col));
    btn.connect_clicked(move |_| on_toggle());
    btn
}

fn more_chip(on_click: impl Fn() + 'static) -> gtk::Button {
    let btn = gtk::Button::new();
    btn.add_css_class("flat");
    btn.add_css_class("ttu-share-chip");
    btn.set_focus_on_click(false);
    btn.set_tooltip_text(Some("Search for more friends"));

    let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    col.set_halign(gtk::Align::Center);
    col.set_valign(gtk::Align::Center);
    col.set_size_request(62, 74);

    let circle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    circle.set_size_request(48, 48);
    circle.set_halign(gtk::Align::Center);
    circle.set_valign(gtk::Align::Center);
    circle.add_css_class("ttu-share-more-circle");
    let ic = icons::image("search", "#ffffff", 20);
    ic.set_halign(gtk::Align::Center);
    ic.set_valign(gtk::Align::Center);
    circle.append(&ic);
    col.append(&circle);

    let lbl = gtk::Label::new(Some("More"));
    lbl.set_xalign(0.5);
    lbl.add_css_class("ttu-share-name");
    col.append(&lbl);

    btn.set_child(Some(&col));
    btn.connect_clicked(move |_| on_click());
    btn
}

pub fn open(ctx: &Rc<Ctx>, item: &Item) {
    tlog!("share: open sheet for item {}", item.id);
    install_css();

    let dialog = adw::Dialog::new();
    dialog.set_title("Share");
    dialog.set_presentation_mode(adw::DialogPresentationMode::BottomSheet);
    dialog.set_content_width(420);

    let main_box = gtk::Box::new(gtk::Orientation::Vertical, 0);

    // Header label: Send to
    let send_title = gtk::Label::new(Some("Send to"));
    send_title.add_css_class("ttu-share-title");
    send_title.set_xalign(0.0);
    send_title.set_margin_start(16);
    send_title.set_margin_top(12);
    send_title.set_margin_bottom(6);
    main_box.append(&send_title);

    // Horizontal strip for recent conversation recipients
    let strip_sw = gtk::ScrolledWindow::new();
    strip_sw.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    strip_sw.set_margin_start(10);
    strip_sw.set_margin_end(10);
    let strip_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    strip_sw.set_child(Some(&strip_box));
    main_box.append(&strip_sw);

    // Search entry (friends & chats)
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Search friends or chats…"));
    search_entry.set_margin_start(14);
    search_entry.set_margin_end(14);
    search_entry.set_margin_top(8);
    search_entry.set_margin_bottom(4);
    main_box.append(&search_entry);

    // Search results container (scrollable list)
    let search_results_sw = gtk::ScrolledWindow::new();
    search_results_sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    search_results_sw.set_max_content_height(160);
    search_results_sw.set_propagate_natural_height(true);
    search_results_sw.set_margin_start(14);
    search_results_sw.set_margin_end(14);
    search_results_sw.set_margin_bottom(6);
    search_results_sw.set_visible(false);

    let search_list = gtk::ListBox::new();
    search_list.set_selection_mode(gtk::SelectionMode::None);
    search_list.add_css_class("boxed-list");
    search_results_sw.set_child(Some(&search_list));
    main_box.append(&search_results_sw);

    // Note input and Send button row
    let action_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    action_box.set_margin_start(14);
    action_box.set_margin_end(14);
    action_box.set_margin_top(4);
    action_box.set_margin_bottom(6);
    action_box.set_visible(false);

    let note_entry = gtk::Entry::new();
    note_entry.set_placeholder_text(Some("Add a note…"));
    note_entry.set_hexpand(true);
    action_box.append(&note_entry);

    let send_btn = gtk::Button::with_label("Send");
    send_btn.add_css_class("suggested-action");
    send_btn.add_css_class("pill");
    send_btn.set_sensitive(false);
    action_box.append(&send_btn);
    main_box.append(&action_box);

    // Separator between Send-to section and general actions
    let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
    sep.set_margin_top(8);
    sep.set_margin_bottom(8);
    sep.set_margin_start(14);
    sep.set_margin_end(14);
    main_box.append(&sep);

    // Existing action rows
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    list.set_margin_bottom(18);
    list.set_margin_start(14);
    list.set_margin_end(14);

    let copy = row("link", "Copy link", &item.share_url());
    let dl = row(
        "download",
        if item.is_photo() { "Save photos" } else { "Save video" },
        &format!("To {}", download_dir().display()),
    );
    let web = row("browser", "Open in browser", "");
    let tt = row("browser", "Open in TikTok web window", "TikTok's own page, signed in as you");
    list.append(&copy);
    list.append(&dl);
    list.append(&web);
    list.append(&tt);
    let speed = row("play", "Playback speed", &format!("{}x", ctx.playback_speed.get()));
    list.append(&speed);
    let (c, d) = (ctx.clone(), dialog.clone());
    speed.connect_activated(move |_| {
        d.close();
        let chooser = adw::Dialog::new();
        chooser.set_title("Playback speed");
        chooser.set_content_width(280);
        let choices = gtk::ListBox::new();
        choices.set_selection_mode(gtk::SelectionMode::None);
        choices.add_css_class("boxed-list");
        choices.set_margin_start(16);
        choices.set_margin_end(16);
        choices.set_margin_bottom(16);
        for rate in crate::feed::PLAYBACK_SPEEDS {
            let choice = adw::ActionRow::new();
            choice.set_title(&format!("{rate}x"));
            choice.set_activatable(true);
            if rate == c.playback_speed.get() { choice.set_subtitle("Selected"); }
            let (c, chooser) = (c.clone(), chooser.clone());
            choice.connect_activated(move |_| {
                let page = c.active_feed.borrow().as_ref().and_then(|f| f.current_page());
                if let Some(page) = page { page.set_speed(rate); }
                else { c.playback_speed.set(rate); }
                chooser.close();
            });
            choices.append(&choice);
        }
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&choices));
        chooser.set_child(Some(&view));
        chooser.present(Some(&c.window));
    });
    main_box.append(&list);

    let (c, d, it) = (ctx.clone(), dialog.clone(), item.clone());
    tt.connect_activated(move |_| {
        c.bridge.show(Some(&it.share_url()));
        d.close();
    });

    let (c, d, it) = (ctx.clone(), dialog.clone(), item.clone());
    copy.connect_activated(move |_| {
        c.copy_text(&it.share_url());
        c.toast("Link copied");
        d.close();
    });
    let (c, d, it) = (ctx.clone(), dialog.clone(), item.clone());
    dl.connect_activated(move |_| {
        download(&c, &it);
        d.close();
    });
    let (c, d, it) = (ctx.clone(), dialog.clone(), item.clone());
    web.connect_activated(move |_| {
        c.open_uri(&it.share_url());
        d.close();
    });

    // Recipient list and selection state
    let known_recipients: Rc<RefCell<Vec<Recipient>>> = Rc::new(RefCell::new(Vec::new()));
    let selected_ids: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(HashSet::new()));
    let selected_recipients: Rc<RefCell<Vec<Recipient>>> = Rc::new(RefCell::new(Vec::new()));

    // Populate initial list from caches
    // (TikTok's share-dialog friends, then DM conversations — never the
    // notification users, who may not be people you can message).
    {
        let mut list = known_recipients.borrow_mut();
        for f in crate::share_card::cached_friends() {
            list.push(Recipient {
                id: format!("user:{}", f.unique_id),
                name: if f.name.is_empty() { f.unique_id.clone() } else { f.name },
                username: Some(f.unique_id),
                avatar: f.avatar,
                conversation_index: None,
            });
        }
        for cv in crate::dm::cached_conversations() {
            if !list.iter().any(|r| r.name == cv.name) {
                list.push(Recipient {
                    id: format!("dm:{}", cv.index),
                    name: cv.name,
                    username: None,
                    avatar: cv.avatar,
                    conversation_index: Some(cv.index),
                });
            }
        }
    }

    // Track whether the share dialog has closed
    let closed = Rc::new(std::cell::Cell::new(false));

    let update_send_state: Rc<dyn Fn()> = {
        let action_box = action_box.clone();
        let send_btn = send_btn.clone();
        let selected_recipients = selected_recipients.clone();
        Rc::new(move || {
            let count = selected_recipients.borrow().len();
            action_box.set_visible(count > 0);
            send_btn.set_sensitive(count > 0);
            let label = if count <= 1 { "Send".to_string() } else { format!("Send ({count})") };
            send_btn.set_label(&label);
        })
    };

    // Function to re-render the strip
    let refresh_slot: RefreshSlot = Rc::new(RefCell::new(None));
    let refresh_strip: Rc<dyn Fn()> = {
        let strip_box = strip_box.clone();
        let known_recipients = known_recipients.clone();
        let selected_ids = selected_ids.clone();
        let search_entry = search_entry.clone();
        let selected_recipients = selected_recipients.clone();
        let update_send_state = update_send_state.clone();
        let is_logged_in = ctx.logged_in();
        let ctx = ctx.clone();
        let slot = Rc::downgrade(&refresh_slot);

        Rc::new(move || {
            while let Some(c) = strip_box.first_child() {
                strip_box.remove(&c);
            }

            if !is_logged_in {
                let log_in_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                log_in_box.set_margin_start(6);
                log_in_box.set_margin_top(8);
                log_in_box.set_margin_bottom(8);
                let lbl = gtk::Label::new(Some("Log in to send videos to friends"));
                lbl.add_css_class("dim-label");
                let b = gtk::Button::with_label("Log in");
                b.add_css_class("suggested-action");
                b.add_css_class("pill");
                let c = ctx.clone();
                b.connect_clicked(move |_| c.start_login());
                log_in_box.append(&lbl);
                log_in_box.append(&b);
                strip_box.append(&log_in_box);
                return;
            }

            let recipients = known_recipients.borrow().clone();
            if recipients.is_empty() {
                let loading = gtk::Label::new(Some("Loading friends…"));
                loading.add_css_class("dim-label");
                loading.set_margin_start(12);
                strip_box.append(&loading);
            } else {
                for r in &recipients {
                    let is_sel = selected_ids.borrow().contains(&r.id)
                        || selected_recipients.borrow().iter().any(|x| x.matches(r));
                    let r_clone = r.clone();
                    let selected_ids2 = selected_ids.clone();
                    let selected_recipients2 = selected_recipients.clone();
                    let update_send2 = update_send_state.clone();
                    let slot2 = slot.clone();

                    let chip = recipient_chip(r, is_sel, move || {
                        {
                            let mut ids = selected_ids2.borrow_mut();
                            let mut sels = selected_recipients2.borrow_mut();
                            if let Some(pos) = sels.iter().position(|x| x.matches(&r_clone)) {
                                let old = sels.remove(pos);
                                ids.remove(&old.id);
                                ids.remove(&r_clone.id);
                            } else {
                                ids.insert(r_clone.id.clone());
                                sels.push(r_clone.clone());
                            }
                        }
                        update_send2();
                        if let Some(slot) = slot2.upgrade() {
                            let refresh = slot.borrow().clone();
                            if let Some(refresh) = refresh {
                                refresh();
                            }
                        }
                    });
                    strip_box.append(&chip);
                }
            }

            let se = search_entry.clone();
            let more = more_chip(move || {
                se.grab_focus();
            });
            strip_box.append(&more);
        })
    };
    *refresh_slot.borrow_mut() = Some(refresh_strip.clone());

    refresh_strip();

    // TikTok's own "Share to" friends first: these are the people a video
    // card can be sent to.
    if ctx.logged_in() {
        let (c, known, refresh, url, closed, s_ids, s_recips, update_send) = (
            ctx.clone(),
            known_recipients.clone(),
            refresh_strip.clone(),
            item.share_url(),
            closed.clone(),
            selected_ids.clone(),
            selected_recipients.clone(),
            update_send_state.clone(),
        );
        glib::spawn_future_local(async move {
            match crate::share_card::friends(&c, &url).await {
                Ok(friends) if !friends.is_empty() => {
                    if closed.get() {
                        return;
                    }
                    {
                        let mut list = known.borrow_mut();
                        let mut fresh: Vec<Recipient> = friends
                            .into_iter()
                            .map(|f| Recipient {
                                id: format!("user:{}", f.unique_id),
                                name: if f.name.is_empty() { f.unique_id.clone() } else { f.name },
                                username: Some(f.unique_id),
                                avatar: f.avatar,
                                conversation_index: None,
                            })
                            .collect();

                        // Preserve conversation_index and update selected_ids and selected_recipients
                        {
                            let mut ids = s_ids.borrow_mut();
                            let mut sels = s_recips.borrow_mut();
                            for f in &mut fresh {
                                if let Some(old_k) = list.iter().find(|x| x.matches(f)) {
                                    if f.conversation_index.is_none() {
                                        f.conversation_index = old_k.conversation_index;
                                    }
                                }
                                if let Some(pos) = sels.iter().position(|x| x.matches(f)) {
                                    let old = &sels[pos];
                                    if f.conversation_index.is_none() {
                                        f.conversation_index = old.conversation_index;
                                    }
                                    ids.remove(&old.id);
                                    ids.insert(f.id.clone());
                                    sels[pos] = f.clone();
                                }
                            }
                        }

                        // Drop entries the share list now covers by match
                        list.retain(|r| !fresh.iter().any(|f| f.matches(r)));
                        let rest = std::mem::take(&mut *list);
                        *list = fresh;
                        list.extend(rest);
                    }
                    update_send();
                    refresh();
                }
                Ok(_) => {}
                Err(e) => tlog!("share: TikTok friend list unavailable: {e}"),
            }
        });
    }

    // Background fetch if recent list is empty and user is logged in
    if ctx.logged_in() {
        let (c, known, refresh, closed, s_recips) = (
            ctx.clone(),
            known_recipients.clone(),
            refresh_strip.clone(),
            closed.clone(),
            selected_recipients.clone(),
        );
        glib::spawn_future_local(async move {
            let mut changed = false;
            if let Ok(convs) = crate::dm::fetch_conversations(&c).await {
                if closed.get() {
                    return;
                }
                if !convs.is_empty() {
                    let mut list = known.borrow_mut();
                    let mut sels = s_recips.borrow_mut();
                    for cv in convs {
                        let id = format!("dm:{}", cv.index);
                        if let Some(r) = list.iter_mut().find(|x| {
                            x.name.eq_ignore_ascii_case(&cv.name)
                                || x.username.as_deref().map(|u| u.eq_ignore_ascii_case(&cv.name)).unwrap_or(false)
                        }) {
                            if r.conversation_index.is_none() {
                                r.conversation_index = Some(cv.index);
                            }
                            if let Some(sel) = sels.iter_mut().find(|x| x.matches(r)) {
                                if sel.conversation_index.is_none() {
                                    sel.conversation_index = Some(cv.index);
                                }
                            }
                        } else if !list.iter().any(|x| x.id == id) {
                            list.push(Recipient {
                                id,
                                name: cv.name,
                                username: None,
                                avatar: cv.avatar,
                                conversation_index: Some(cv.index),
                            });
                            changed = true;
                        }
                    }
                }
            }
            if changed && !closed.get() {
                refresh();
            }
        });
    }

    // Helper to render a search result row
    let add_search_row = {
        let search_list = search_list.clone();
        let selected_ids = selected_ids.clone();
        let selected_recipients = selected_recipients.clone();
        let known_recipients = known_recipients.clone();
        let update_send_state = update_send_state.clone();
        let refresh_strip = refresh_strip.clone();

        Rc::new(move |r: Recipient| {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.add_css_class("ttu-share-search-row");

            let av = images::avatar(&r.avatar, 38, &r.name);
            av.set_valign(gtk::Align::Center);
            row.append(&av);

            let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
            col.set_hexpand(true);
            col.set_valign(gtk::Align::Center);
            let name_lbl = gtk::Label::new(Some(&r.name));
            name_lbl.set_xalign(0.0);
            name_lbl.set_ellipsize(pango::EllipsizeMode::End);
            name_lbl.add_css_class("ttu-dm-name");
            col.append(&name_lbl);

            if let Some(ref un) = r.username {
                let un_lbl = gtk::Label::new(Some(&format!("@{un}")));
                un_lbl.set_xalign(0.0);
                un_lbl.set_ellipsize(pango::EllipsizeMode::End);
                un_lbl.add_css_class("dim-label");
                col.append(&un_lbl);
            }
            row.append(&col);

            let check = icons::image("check", "#fe2c55", 20);
            check.set_valign(gtk::Align::Center);
            let is_sel = selected_recipients.borrow().iter().any(|x| x.matches(&r));
            check.set_visible(is_sel);
            row.append(&check);

            let lr = gtk::ListBoxRow::new();
            lr.set_child(Some(&row));

            let (r_clone, s_ids, s_recips, k_recips, update_send, ref_strip) = (
                r.clone(),
                selected_ids.clone(),
                selected_recipients.clone(),
                known_recipients.clone(),
                update_send_state.clone(),
                refresh_strip.clone(),
            );

            let click = gtk::GestureClick::new();
            click.connect_released(move |_, _, _, _| {
                {
                    let mut ids = s_ids.borrow_mut();
                    let mut sels = s_recips.borrow_mut();
                    if let Some(pos) = sels.iter().position(|x| x.matches(&r_clone)) {
                        let old = sels.remove(pos);
                        ids.remove(&old.id);
                        ids.remove(&r_clone.id);
                        check.set_visible(false);
                    } else {
                        ids.insert(r_clone.id.clone());
                        sels.push(r_clone.clone());
                        check.set_visible(true);
                        let mut known = k_recips.borrow_mut();
                        if let Some(k) = known.iter_mut().find(|x| x.matches(&r_clone)) {
                            if k.username.is_none() && r_clone.username.is_some() {
                                k.username = r_clone.username.clone();
                            }
                        } else {
                            known.push(r_clone.clone());
                        }
                    }
                }
                update_send();
                ref_strip();
            });
            lr.add_controller(click);

            search_list.append(&lr);
        })
    };

    // Search query input handler
    let search_token = Rc::new(std::cell::Cell::new(0u64));
    {
        let search_results_sw = search_results_sw.clone();
        let search_list = search_list.clone();
        let known_recipients = known_recipients.clone();
        let add_search_row = add_search_row.clone();
        let ctx = ctx.clone();
        let search_token = search_token.clone();
        let closed = closed.clone();

        search_entry.connect_search_changed(move |entry| {
            if closed.get() {
                return;
            }
            let q = entry.text().trim().to_string();
            let token = search_token.get() + 1;
            search_token.set(token);

            while let Some(c) = search_list.first_child() {
                search_list.remove(&c);
            }

            if q.is_empty() {
                search_results_sw.set_visible(false);
                return;
            }

            search_results_sw.set_visible(true);
            let q_lower = q.to_lowercase();

            // 1. Show immediate matches from known contacts
            let mut seen_keys = HashSet::new();
            for r in known_recipients.borrow().iter() {
                let match_name = r.name.to_lowercase().contains(&q_lower);
                let match_user = r.username.as_deref().unwrap_or("").to_lowercase().contains(&q_lower);
                if match_name || match_user {
                    seen_keys.insert(r.id.to_lowercase());
                    seen_keys.insert(r.name.to_lowercase());
                    if let Some(ref u) = r.username {
                        seen_keys.insert(u.to_lowercase());
                        seen_keys.insert(format!("user:{}", u.to_lowercase()));
                    }
                    add_search_row(r.clone());
                }
            }

            // 2. If >= 2 characters, search TikTok users via API
            if q.len() >= 2 {
                let (c, q, search_token, add_search_row, closed) =
                    (ctx.clone(), q.clone(), search_token.clone(), add_search_row.clone(), closed.clone());
                glib::spawn_future_local(async move {
                    glib::timeout_future(Duration::from_millis(250)).await;
                    if closed.get() || search_token.get() != token {
                        return;
                    }
                    if let Ok(page) = crate::api_search::users(&c.bridge, &q, "0", "").await {
                        if closed.get() || search_token.get() != token {
                            return;
                        }
                        for (author, _) in page.users {
                            let id = format!("user:{}", author.unique_id);
                            let id_key = id.to_lowercase();
                            let user_key = author.unique_id.to_lowercase();
                            let name_key = author.nickname.to_lowercase();
                            if !seen_keys.contains(&id_key)
                                && !seen_keys.contains(&user_key)
                                && (name_key.is_empty() || !seen_keys.contains(&name_key))
                            {
                                seen_keys.insert(id_key);
                                seen_keys.insert(user_key);
                                if !name_key.is_empty() {
                                    seen_keys.insert(name_key);
                                }
                                add_search_row(Recipient {
                                    id,
                                    name: if author.nickname.is_empty() { author.unique_id.clone() } else { author.nickname },
                                    username: Some(author.unique_id),
                                    avatar: author.avatar,
                                    conversation_index: None,
                                });
                            }
                        }
                    }
                });
            }
        });
    }

    // Send action handler
    let do_send: Rc<dyn Fn()> = {
        let ctx = ctx.clone();
        let dialog = dialog.clone();
        let selected_recipients = selected_recipients.clone();
        let note_entry = note_entry.clone();
        let send_btn = send_btn.clone();
        let item = item.clone();
        let closed = closed.clone();

        Rc::new(move || {
            let targets = selected_recipients.borrow().clone();
            if targets.is_empty() {
                return;
            }
            if !ctx.logged_in() {
                ctx.toast("Log in to send videos");
                return;
            }
            let note = note_entry.text().trim().to_string();
            let note_opt = if note.is_empty() { None } else { Some(note) };
            send_btn.set_sensitive(false);
            send_btn.set_label("Sending…");
            note_entry.set_sensitive(false);

            let (c, d, it, closed) = (ctx.clone(), dialog.clone(), item.clone(), closed.clone());
            let (send_btn_c, note_entry_c) = (send_btn.clone(), note_entry.clone());
            glib::spawn_future_local(async move {
                let mut errors = Vec::new();
                let mut sent_count = 0;
                let share_url = it.share_url();

                // Native video card through TikTok's own Share dialog.
                let card_targets: Vec<(String, String)> = targets
                    .iter()
                    .map(|r| (r.username.clone().unwrap_or_default(), r.name.clone()))
                    .collect();
                let fallback = match crate::share_card::send(&c, &share_url, &card_targets, note_opt.as_deref()).await {
                    Ok(()) => {
                        sent_count = targets.len();
                        false
                    }
                    // Send may have been pressed: never send a second copy.
                    Err(e) if e.sent_maybe => {
                        errors.push(e.msg);
                        false
                    }
                    Err(e) => {
                        tlog!("share: video card unavailable ({}), sending link instead", e.msg);
                        true
                    }
                };

                for r in targets.iter().filter(|_| fallback) {
                    match crate::dm::send_video_message(
                        &c,
                        r.conversation_index,
                        &r.name,
                        &share_url,
                        note_opt.as_deref(),
                    )
                    .await
                    {
                        Ok(()) => {
                            tlog!("share: sent {} to {}", it.id, r.name);
                            sent_count += 1;
                        }
                        Err(e) => {
                            tlog!("share: send {} to {} failed: {e}", it.id, r.name);
                            errors.push(format!("{}: {e}", r.name));
                        }
                    }
                    glib::timeout_future(Duration::from_millis(250)).await;
                }

                if errors.is_empty() {
                    if sent_count == 1 {
                        if let Some(target) = targets.first() {
                            c.toast(&format!("Sent to {}", target.name));
                        }
                    } else {
                        c.toast(&format!("Sent to {sent_count} friends"));
                    }
                    d.close();
                } else if sent_count > 0 {
                    c.toast(&format!("Sent to {sent_count}, failed: {}", errors.join("; ")));
                    d.close();
                } else {
                    c.toast(&format!("Couldn't send: {}", errors.join("; ")));
                    if !closed.get() {
                        send_btn_c.set_sensitive(true);
                        let count = targets.len();
                        let label = if count <= 1 { "Send".to_string() } else { format!("Send ({count})") };
                        send_btn_c.set_label(&label);
                        note_entry_c.set_sensitive(true);
                    }
                }
            });
        })
    };

    let send_action = do_send.clone();
    send_btn.connect_clicked(move |_| (send_action)());
    let send_action2 = do_send.clone();
    note_entry.connect_activate(move |_| (send_action2)());

    let slot_closed = refresh_slot.clone();
    let closed_d = closed.clone();
    dialog.connect_closed(move |_| {
        closed_d.set(true);
        slot_closed.borrow_mut().take();
    });

    // Layout in dialog
    let sw = gtk::ScrolledWindow::new();
    sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    // Without this the bottom sheet sizes to the scroller's minimum and
    // shows only a sliver of the content.
    sw.set_propagate_natural_height(true);
    sw.set_max_content_height(640);
    sw.set_child(Some(&main_box));

    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&adw::HeaderBar::new());
    tv.set_content(Some(&sw));
    dialog.set_child(Some(&tv));
    dialog.present(Some(&ctx.window));
}
