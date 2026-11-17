//! Creator profile pages and the "Profile" (me) tab.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::ctx::Ctx;
use crate::model::{compact, Author};

/// Push the profile page of `author` onto `ctx.nav`.
pub fn open(ctx: &Rc<Ctx>, author: &Author) {
    let clean = author.unique_id.trim_start_matches('@').to_string();
    let mut initial = author.clone();
    if initial.unique_id.is_empty() {
        initial.unique_id = clean.clone();
    }
    if initial.nickname.is_empty() {
        initial.nickname = if clean.is_empty() { "Profile".into() } else { clean.clone() };
    }
    let title = initial.nickname.clone();
    let widget = build_profile_page(ctx, &initial, false);
    ctx.push(&title, &widget);
}

/// Push the profile page of `@unique_id`.
pub fn open_by_name(ctx: &Rc<Ctx>, unique_id: &str) {
    let clean = unique_id.trim_start_matches('@').to_string();
    let initial = Author {
        unique_id: clean.clone(),
        nickname: clean.clone(),
        ..Author::default()
    };
    let widget = build_profile_page(ctx, &initial, false);
    ctx.push(&clean, &widget);
}

/// Content of the bottom-bar "Profile" tab (own profile, or a login prompt).
pub fn me_tab(ctx: &Rc<Ctx>) -> gtk::Widget {
    let bin = adw::Bin::new();
    bin.add_css_class("ttu-page");
    let refresh_generation = Rc::new(Cell::new(0u64));
    refresh_me_tab(ctx, &bin, &refresh_generation);

    let w_bin = bin.downgrade();
    let c = ctx.clone();
    let refresh_generation_for_event = refresh_generation.clone();
    ctx.bridge.subscribe(move |ev| {
        if let crate::bridge::Event::Login(_) = ev {
            if let Some(b) = w_bin.upgrade() {
                refresh_me_tab(&c, &b, &refresh_generation_for_event);
            }
        }
    });

    bin.upcast()
}

fn login_prompt(ctx: &Rc<Ctx>) -> gtk::Widget {
    let page = adw::StatusPage::new();
    page.set_title("Profile");
    page.set_description(Some("Log in to see your profile, likes and favourites."));
    let b = gtk::Button::with_label("Log in");
    b.add_css_class("pill");
    b.add_css_class("suggested-action");
    b.set_halign(gtk::Align::Center);
    let c = ctx.clone();
    b.connect_clicked(move |_| c.start_login());
    page.set_child(Some(&b));
    page.upcast()
}

fn refresh_me_tab(ctx: &Rc<Ctx>, bin: &adw::Bin, generation: &Rc<Cell<u64>>) {
    let request_generation = generation.get().wrapping_add(1);
    tlog!("profile: refresh own profile (#{request_generation})");
    generation.set(request_generation);

    if !ctx.logged_in() {
        bin.set_child(Some(&login_prompt(ctx)));
        return;
    }

    let spinner = adw::Spinner::new();
    spinner.set_size_request(32, 32);
    spinner.set_halign(gtk::Align::Center);
    spinner.set_valign(gtk::Align::Center);
    bin.set_child(Some(&spinner));

    let c = ctx.clone();
    let w_bin = bin.downgrade();
    let generation = generation.clone();
    glib::spawn_future_local(async move {
        match crate::api_profile::own_user(&c.bridge).await {
            Ok(author) => {
                if generation.get() == request_generation {
                    if let Some(b) = w_bin.upgrade() {
                        let widget = build_profile_page(&c, &author, true);
                        b.set_child(Some(&widget));
                    }
                }
            }
            Err(e) => {
                if generation.get() == request_generation {
                    if let Some(b) = w_bin.upgrade() {
                        let page = adw::StatusPage::new();
                        page.set_title("Profile");
                        page.set_description(Some(&format!("Could not load profile: {e}")));
                        let btn = gtk::Button::with_label("Try again");
                        btn.add_css_class("pill");
                        btn.set_halign(gtk::Align::Center);
                        let c2 = c.clone();
                        let w_bin2 = b.downgrade();
                        let generation2 = generation.clone();
                        btn.connect_clicked(move |_| {
                            if let Some(b2) = w_bin2.upgrade() {
                                refresh_me_tab(&c2, &b2, &generation2);
                            }
                        });
                        page.set_child(Some(&btn));
                        b.set_child(Some(&page));
                    }
                }
            }
        }
    });
}

fn build_profile_page(ctx: &Rc<Ctx>, initial_author: &Author, is_me: bool) -> gtk::Widget {
    let author_state = Rc::new(RefCell::new(initial_author.clone()));
    let uid = initial_author.unique_id.trim_start_matches('@').to_string();

    // ---------------------------------------------------------------- top bar
    let topbar = gtk::CenterBox::new();
    topbar.add_css_class("ttu-p-topbar");

    let title_label = gtk::Label::new(Some(&initial_author.nickname));
    title_label.add_css_class("ttu-p-topbar-title");
    title_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    topbar.set_center_widget(Some(&title_label));

    if !is_me {
        let back_btn = crate::icons::button("back", "#ffffff", 22, "Back (Esc)");
        let c = ctx.clone();
        back_btn.connect_clicked(move |_| c.pop());
        topbar.set_start_widget(Some(&back_btn));
    } else {
        let dummy = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dummy.set_size_request(38, 38);
        topbar.set_start_widget(Some(&dummy));
    }

    let more_btn = gtk::MenuButton::new();
    more_btn.set_child(Some(&crate::icons::image("more", "#ffffff", 22)));
    more_btn.add_css_class("flat");
    more_btn.add_css_class("circular");
    more_btn.add_css_class("ttu-iconbtn");
    more_btn.set_tooltip_text(Some("More"));
    setup_more_menu(&more_btn, ctx, &author_state, is_me);
    topbar.set_end_widget(Some(&more_btn));

    // ------------------------------------------------------------- scroll box
    let sw = gtk::ScrolledWindow::new();
    sw.set_vexpand(true);
    sw.set_hexpand(true);
    sw.set_hscrollbar_policy(gtk::PolicyType::Never);
    sw.set_vscrollbar_policy(gtk::PolicyType::Automatic);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("ttu-p-content");

    // Avatar
    let avatar_url = if !initial_author.avatar_large.is_empty() {
        &initial_author.avatar_large
    } else {
        &initial_author.avatar
    };
    let avatar = crate::images::avatar(avatar_url, 96, &initial_author.nickname);
    avatar.set_halign(gtk::Align::Center);
    avatar.set_margin_top(14);
    avatar.set_margin_bottom(8);
    avatar.add_css_class("ttu-p-avatar");
    content.append(&avatar);

    // @uniqueId with verified icon
    let user_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    user_row.set_halign(gtk::Align::Center);
    user_row.set_margin_bottom(12);

    let username_label = gtk::Label::new(Some(&format!("@{uid}")));
    username_label.add_css_class("ttu-p-username");
    user_row.append(&username_label);

    let verified_icon = crate::icons::image("verified", "#20d5ec", 16);
    verified_icon.set_visible(initial_author.verified);
    user_row.append(&verified_icon);
    content.append(&user_row);

    // Stats row: Following | Followers | Likes
    let stats_box = gtk::Box::new(gtk::Orientation::Horizontal, 28);
    stats_box.set_halign(gtk::Align::Center);
    stats_box.set_margin_bottom(14);

    let (col_following, lbl_following) = stat_column("0", "Following");
    let (col_followers, lbl_followers) = stat_column("0", "Followers");
    let (col_likes, lbl_likes) = stat_column("0", "Likes");

    stats_box.append(&col_following);
    stats_box.append(&col_followers);
    stats_box.append(&col_likes);
    content.append(&stats_box);

    // Action buttons row (Follow/Following, LIVE)
    let action_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    action_box.set_halign(gtk::Align::Center);
    action_box.set_margin_bottom(12);

    let is_following = Rc::new(Cell::new(initial_author.relation == 1 || initial_author.relation == 2));
    let follow_btn = gtk::Button::new();
    follow_btn.add_css_class("pill");
    follow_btn.add_css_class("ttu-p-follow-btn");
    apply_follow_style(&follow_btn, is_following.get());

    if !is_me {
        let c = ctx.clone();
        let is_f = is_following.clone();
        let f_btn_w = follow_btn.downgrade();
        let a_state = author_state.clone();
        follow_btn.connect_clicked(move |_| {
            if !c.require_login() {
                return;
            }
            let prev = is_f.get();
            let next = !prev;
            is_f.set(next);
            if let Some(b) = f_btn_w.upgrade() {
                apply_follow_style(&b, next);
            }

            let bridge = c.bridge.clone();
            let author_copy = a_state.borrow().clone();
            let c2 = c.clone();
            let is_f2 = is_f.clone();
            let f_btn_w2 = f_btn_w.clone();
            glib::spawn_future_local(async move {
                if let Err(e) = crate::api::follow(&bridge, &author_copy, next).await {
                    is_f2.set(prev);
                    if let Some(b) = f_btn_w2.upgrade() {
                        apply_follow_style(&b, prev);
                    }
                    c2.toast(&format!("Follow error: {e}"));
                }
            });
        });
        action_box.append(&follow_btn);
    }

    let live_btn = gtk::Button::new();
    let live_content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    live_content.append(&crate::icons::image("live", "#ffffff", 16));
    live_content.append(&gtk::Label::new(Some("LIVE")));
    live_btn.set_child(Some(&live_content));
    live_btn.add_css_class("pill");
    live_btn.add_css_class("ttu-p-live-btn");
    live_btn.set_visible(!initial_author.room_id.is_empty());

    let c = ctx.clone();
    let a_state_live = author_state.clone();
    live_btn.connect_clicked(move |_| {
        let room = a_state_live.borrow().room_id.clone();
        if !room.is_empty() {
            crate::live::open_room(&c, &room);
        }
    });
    action_box.append(&live_btn);

    if !is_me || !initial_author.room_id.is_empty() {
        content.append(&action_box);
    }

    // Bio
    let bio_label = gtk::Label::new(Some(&initial_author.signature));
    bio_label.set_wrap(true);
    bio_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    bio_label.set_justify(gtk::Justification::Center);
    bio_label.set_halign(gtk::Align::Center);
    bio_label.set_margin_start(24);
    bio_label.set_margin_end(24);
    bio_label.set_margin_bottom(12);
    bio_label.add_css_class("ttu-p-bio");
    bio_label.set_visible(!initial_author.signature.trim().is_empty());
    content.append(&bio_label);

    // -------------------------------------------------------------- tab grids
    let tab_stack = gtk::Stack::new();
    tab_stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    tab_stack.set_transition_duration(180);

    let grid_videos = crate::grid::VideoGrid::new(ctx, "Videos");
    grid_videos.attach_scroll(&sw);
    tab_stack.add_named(grid_videos.widget(), Some("videos"));

    let grid_reposts = crate::grid::VideoGrid::new(ctx, "Reposts");
    grid_reposts.attach_scroll(&sw);
    grid_reposts.set_empty_text("No public reposts available");
    tab_stack.add_named(grid_reposts.widget(), Some("reposts"));

    let grid_liked = crate::grid::VideoGrid::new(ctx, "Liked");
    grid_liked.attach_scroll(&sw);
    tab_stack.add_named(grid_liked.widget(), Some("liked"));

    let grid_fav = if is_me {
        let g = crate::grid::VideoGrid::new(ctx, "Favourites");
        g.attach_scroll(&sw);
        tab_stack.add_named(g.widget(), Some("favourites"));
        tab_stack.add_named(&crate::collections::profile_section(ctx), Some("collections"));
        Some(g)
    } else {
        None
    };

    let set_empty_texts = |is_private: bool, logged_in: bool| {
        if is_private {
            grid_videos.set_empty_text("This account is private");
            grid_liked.set_empty_text("This account is private");
        } else if !logged_in {
            grid_videos.set_empty_text("Log in to see this account's videos");
            grid_liked.set_empty_text("Log in to see this account's videos");
        } else {
            grid_videos.set_empty_text("No videos yet");
            grid_liked.set_empty_text("Liked videos are private");
        }
        if let Some(ref gf) = grid_fav {
            gf.set_empty_text("No favourites yet");
        }
    };
    set_empty_texts(initial_author.private, ctx.logged_in());

    // Tab buttons
    let tabbar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    tabbar.add_css_class("ttu-p-tabbar");
    tabbar.set_homogeneous(true);

    let btn_videos = make_tab_button("Videos");
    btn_videos.add_css_class("active");
    tabbar.append(&btn_videos);

    let btn_reposts = make_tab_button("Reposts");
    tabbar.append(&btn_reposts);
    let mut tab_buttons = vec![
        ("videos".to_string(), btn_videos),
        ("reposts".to_string(), btn_reposts),
    ];
    if is_me {
        for (name, label) in [("favourites", "Favourites"), ("collections", "Collections")] {
            let button = make_tab_button(label);
            tabbar.append(&button);
            tab_buttons.push((name.to_string(), button));
        }
    }
    let btn_liked = make_tab_button("Liked");
    tabbar.append(&btn_liked);
    tab_buttons.push(("liked".to_string(), btn_liked));

    content.append(&tabbar);
    content.append(&tab_stack);
    sw.set_child(Some(&content));

    // Loader builders
    let make_videos_loader = {
        let b = ctx.bridge.clone();
        let a_state = author_state.clone();
        let uid = uid.clone();
        let cursor = Rc::new(RefCell::new(String::from("0")));
        let exhausted = Rc::new(Cell::new(false));
        move || -> crate::feed::Loader {
            let (b, a_state, uid, cursor, exhausted) =
                (b.clone(), a_state.clone(), uid.clone(), cursor.clone(), exhausted.clone());
            Rc::new(move || {
                let (b, a_state, uid, cursor, exhausted) =
                    (b.clone(), a_state.clone(), uid.clone(), cursor.clone(), exhausted.clone());
                Box::pin(async move {
                    if exhausted.get() {
                        return Ok(Vec::new());
                    }
                    let mut sec = a_state.borrow().sec_uid.clone();
                    if sec.is_empty() {
                        let (fresh, _) = crate::api_profile::profile_header(&b, &uid)
                            .await
                            .map_err(|e| format!("Could not load profile videos: {e}"))?;
                        sec = fresh.sec_uid.clone();
                        *a_state.borrow_mut() = fresh;
                    }
                    if sec.is_empty() {
                        return Err("Profile has no secUid".into());
                    }
                    let c = cursor.borrow().clone();
                    let (items, next, more) = crate::api_profile::user_videos(&b, &sec, &c)
                        .await
                        .map_err(|e| format!("Could not load profile videos: {e}"))?;
                    exhausted.set(!more || next.is_empty() || next == c);
                    if !next.is_empty() && next != c {
                        *cursor.borrow_mut() = next;
                    }
                    Ok(items)
                })
            })
        }
    };

    let make_liked_loader = {
        let b = ctx.bridge.clone();
        let a_state = author_state.clone();
        let uid = uid.clone();
        let cursor = Rc::new(RefCell::new(String::from("0")));
        let exhausted = Rc::new(Cell::new(false));
        move || -> crate::feed::Loader {
            let (b, a_state, uid, cursor, exhausted) =
                (b.clone(), a_state.clone(), uid.clone(), cursor.clone(), exhausted.clone());
            Rc::new(move || {
                let (b, a_state, uid, cursor, exhausted) =
                    (b.clone(), a_state.clone(), uid.clone(), cursor.clone(), exhausted.clone());
                Box::pin(async move {
                    if exhausted.get() {
                        return Ok(Vec::new());
                    }
                    let mut sec = a_state.borrow().sec_uid.clone();
                    if sec.is_empty() {
                        let (fresh, _) = crate::api_profile::profile_header(&b, &uid)
                            .await
                            .map_err(|e| format!("Could not load liked videos: {e}"))?;
                        sec = fresh.sec_uid.clone();
                        *a_state.borrow_mut() = fresh;
                    }
                    if sec.is_empty() {
                        return Err("Profile has no secUid".into());
                    }
                    let c = cursor.borrow().clone();
                    let (items, next, more) = crate::api_profile::user_liked(&b, &sec, &c)
                        .await
                        .map_err(|e| format!("Could not load liked videos: {e}"))?;
                    exhausted.set(!more || next.is_empty() || next == c);
                    if !next.is_empty() && next != c {
                        *cursor.borrow_mut() = next;
                    }
                    Ok(items)
                })
            })
        }
    };

    let make_fav_loader = {
        let b = ctx.bridge.clone();
        let a_state = author_state.clone();
        let uid = uid.clone();
        let cursor = Rc::new(RefCell::new(String::from("0")));
        let exhausted = Rc::new(Cell::new(false));
        move || -> crate::feed::Loader {
            let (b, a_state, uid, cursor, exhausted) =
                (b.clone(), a_state.clone(), uid.clone(), cursor.clone(), exhausted.clone());
            Rc::new(move || {
                let (b, a_state, uid, cursor, exhausted) =
                    (b.clone(), a_state.clone(), uid.clone(), cursor.clone(), exhausted.clone());
                Box::pin(async move {
                    if exhausted.get() {
                        return Ok(Vec::new());
                    }
                    let mut sec = a_state.borrow().sec_uid.clone();
                    if sec.is_empty() {
                        let (fresh, _) = crate::api_profile::profile_header(&b, &uid)
                            .await
                            .map_err(|e| format!("Could not load favourite videos: {e}"))?;
                        sec = fresh.sec_uid.clone();
                        *a_state.borrow_mut() = fresh;
                    }
                    if sec.is_empty() {
                        return Err("Profile has no secUid".into());
                    }
                    let c = cursor.borrow().clone();
                    let (items, next, more) = crate::api_profile::user_favourites(&b, &sec, &c)
                        .await
                        .map_err(|e| format!("Could not load favourite videos: {e}"))?;
                    exhausted.set(!more || next.is_empty() || next == c);
                    if !next.is_empty() && next != c {
                        *cursor.borrow_mut() = next;
                    }
                    Ok(items)
                })
            })
        }
    };

    let make_reposts_loader = {
        let b = ctx.bridge.clone();
        let a_state = author_state.clone();
        let uid = uid.clone();
        let cursor = Rc::new(RefCell::new(String::from("0")));
        let exhausted = Rc::new(Cell::new(false));
        move || -> crate::feed::Loader {
            let (b, a_state, uid, cursor, exhausted) =
                (b.clone(), a_state.clone(), uid.clone(), cursor.clone(), exhausted.clone());
            Rc::new(move || {
                let (b, a_state, uid, cursor, exhausted) =
                    (b.clone(), a_state.clone(), uid.clone(), cursor.clone(), exhausted.clone());
                Box::pin(async move {
                    if exhausted.get() { return Ok(Vec::new()); }
                    let mut sec = a_state.borrow().sec_uid.clone();
                    if sec.is_empty() {
                        let (fresh, _) = crate::api_profile::profile_header(&b, &uid).await?;
                        sec = fresh.sec_uid.clone();
                        *a_state.borrow_mut() = fresh;
                    }
                    let current = cursor.borrow().clone();
                    let result = crate::api_profile::user_reposts(&b, &sec, &current).await;
                    let (items, next, more) = result.map_err(|e| {
                        tlog!("profile: repost list failed: {e}");
                        format!("Could not load reposts: {e}")
                    })?;
                    exhausted.set(!more || next.is_empty() || next == current);
                    *cursor.borrow_mut() = next;
                    Ok(items)
                })
            })
        }
    };

    // Install initial "Videos" loader
    grid_videos.set_loader(make_videos_loader());

    // Lazy tab loading
    let reposts_loaded = Rc::new(Cell::new(false));
    let liked_loaded = Rc::new(Cell::new(false));
    let fav_loaded = Rc::new(Cell::new(false));

    let select_tab: Rc<dyn Fn(&str)> = {
        let tab_stack = tab_stack.clone();
        let all_btns = tab_buttons.clone();
        let grid_reposts = grid_reposts.clone();
        let reposts_loaded = reposts_loaded.clone();
        let make_reposts = make_reposts_loader.clone();
        let grid_liked = grid_liked.clone();
        let grid_fav = grid_fav.clone();
        let liked_loaded = liked_loaded.clone();
        let fav_loaded = fav_loaded.clone();
        let make_liked = make_liked_loader.clone();
        let make_fav = make_fav_loader.clone();

        Rc::new(move |name: &str| {
            tab_stack.set_visible_child_name(name);
            for (n, b) in &all_btns {
                if n == name {
                    b.add_css_class("active");
                } else {
                    b.remove_css_class("active");
                }
            }
            if name == "reposts" && !reposts_loaded.replace(true) {
                grid_reposts.set_loader(make_reposts());
            } else if name == "liked" && !liked_loaded.replace(true) {
                grid_liked.set_loader(make_liked());
            } else if name == "favourites" && !fav_loaded.replace(true) {
                if let Some(ref gf) = grid_fav {
                    gf.set_loader(make_fav());
                }
            }
        })
    };

    for (name, b) in &tab_buttons {
        let s = select_tab.clone();
        let n = name.clone();
        b.connect_clicked(move |_| s(&n));
    }

    // ------------------------------------------------------ network refresh
    {
        let c = ctx.clone();
        let a_state = author_state.clone();
        let uid = uid.clone();
        let av_weak = avatar.downgrade();
        let title_weak = title_label.downgrade();
        let user_weak = username_label.downgrade();
        let ver_weak = verified_icon.downgrade();
        let bio_weak = bio_label.downgrade();
        let live_weak = live_btn.downgrade();
        let fbtn_weak = follow_btn.downgrade();
        let is_f_cell = is_following.clone();
        let n_fol = lbl_following.downgrade();
        let n_fer = lbl_followers.downgrade();
        let n_lik = lbl_likes.downgrade();
        let grid_v = grid_videos.clone();
        let grid_l = grid_liked.clone();

        glib::spawn_future_local(async move {
            if uid.is_empty() {
                return;
            }
            match crate::api_profile::profile_header(&c.bridge, &uid).await {
                Ok((fresh_author, fresh_stats)) => {
                    *a_state.borrow_mut() = fresh_author.clone();

                    if let Some(t) = title_weak.upgrade() {
                        t.set_text(&fresh_author.nickname);
                    }
                    if let Some(u) = user_weak.upgrade() {
                        u.set_text(&format!("@{}", fresh_author.unique_id));
                    }
                    if let Some(v) = ver_weak.upgrade() {
                        v.set_visible(fresh_author.verified);
                    }
                    if let Some(av) = av_weak.upgrade() {
                        let av_w2 = av.downgrade();
                        let url = fresh_author.avatar_large.clone();
                        glib::spawn_future_local(async move {
                            if let Some(tex) = crate::images::load(&url, 192).await {
                                if let Some(a) = av_w2.upgrade() {
                                    a.set_custom_image(Some(&tex));
                                }
                            }
                        });
                    }
                    if let Some(bio) = bio_weak.upgrade() {
                        bio.set_text(&fresh_author.signature);
                        bio.set_visible(!fresh_author.signature.trim().is_empty());
                    }
                    if let Some(lbl) = n_fol.upgrade() {
                        lbl.set_text(&compact(fresh_stats.following));
                    }
                    if let Some(lbl) = n_fer.upgrade() {
                        lbl.set_text(&compact(fresh_stats.followers));
                    }
                    if let Some(lbl) = n_lik.upgrade() {
                        lbl.set_text(&compact(fresh_stats.hearts));
                    }
                    let following = fresh_author.relation == 1 || fresh_author.relation == 2;
                    is_f_cell.set(following);
                    if let Some(fb) = fbtn_weak.upgrade() {
                        apply_follow_style(&fb, following);
                    }
                    if let Some(lb) = live_weak.upgrade() {
                        lb.set_visible(!fresh_author.room_id.is_empty());
                    }
                    if fresh_author.private {
                        grid_v.set_empty_text("This account is private");
                        grid_l.set_empty_text("This account is private");
                    }
                }
                Err(e) => {
                    c.toast(&format!("Failed to load @{uid}: {e}"));
                }
            }
        });
    }

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("ttu-page");
    root.append(&topbar);
    root.append(&sw);
    root.upcast()
}

fn stat_column(num: &str, label: &str) -> (gtk::Box, gtk::Label) {
    let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    col.set_halign(gtk::Align::Center);
    let n = gtk::Label::new(Some(num));
    n.add_css_class("ttu-p-stat-num");
    let l = gtk::Label::new(Some(label));
    l.add_css_class("ttu-p-stat-label");
    col.append(&n);
    col.append(&l);
    (col, n)
}

fn make_tab_button(label: &str) -> gtk::Button {
    let b = gtk::Button::with_label(label);
    b.add_css_class("ttu-p-tab");
    b.set_focus_on_click(false);
    b
}

fn apply_follow_style(btn: &gtk::Button, following: bool) {
    if following {
        btn.set_label("Following");
        btn.remove_css_class("suggested-action");
        btn.add_css_class("ttu-p-following");
    } else {
        btn.set_label("Follow");
        btn.remove_css_class("ttu-p-following");
        btn.add_css_class("suggested-action");
    }
}

fn setup_more_menu(
    btn: &gtk::MenuButton,
    ctx: &Rc<Ctx>,
    author_state: &Rc<RefCell<Author>>,
    is_me: bool,
) {
    let pop = gtk::Popover::new();
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 4);
    vbox.set_margin_top(6);
    vbox.set_margin_bottom(6);
    vbox.set_margin_start(6);
    vbox.set_margin_end(6);

    let copy_btn = menu_action_btn(&pop, "link", "Copy profile link", {
        let c = ctx.clone();
        let a = author_state.clone();
        move || {
            let uid = a.borrow().unique_id.trim_start_matches('@').to_string();
            c.copy_text(&format!("https://www.tiktok.com/@{uid}"));
            c.toast("Link copied");
        }
    });
    vbox.append(&copy_btn);

    let open_btn = menu_action_btn(&pop, "browser", "Open in browser", {
        let c = ctx.clone();
        let a = author_state.clone();
        move || {
            let uid = a.borrow().unique_id.trim_start_matches('@').to_string();
            c.open_uri(&format!("https://www.tiktok.com/@{uid}"));
        }
    });
    vbox.append(&open_btn);

    if is_me {
        let logout_btn = menu_action_btn(&pop, "close", "Log out", {
            let c = ctx.clone();
            move || {
                c.log_out();
            }
        });
        vbox.append(&logout_btn);
    }

    pop.set_child(Some(&vbox));
    btn.set_popover(Some(&pop));
}

fn menu_action_btn(
    pop: &gtk::Popover,
    icon: &str,
    label: &str,
    on_click: impl Fn() + 'static,
) -> gtk::Button {
    let btn = gtk::Button::new();
    let bx = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bx.append(&crate::icons::image(icon, "#ffffff", 18));
    let lbl = gtk::Label::new(Some(label));
    lbl.set_halign(gtk::Align::Start);
    lbl.set_hexpand(true);
    bx.append(&lbl);
    btn.set_child(Some(&bx));
    btn.add_css_class("flat");
    btn.add_css_class("ttu-p-menu-item");

    let pop_weak = pop.downgrade();
    btn.connect_clicked(move |_| {
        if let Some(p) = pop_weak.upgrade() {
            p.popdown();
        }
        on_click();
    });
    btn
}
