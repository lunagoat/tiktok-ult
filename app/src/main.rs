//! tiktok-ult: a native, phone-style TikTok client.
//!
//!   tiktok-ult                       run the app
//!   tiktok-ult --api PATH [JSON]     debug: signed GET, print the response
//!   tiktok-ult --post PATH [JSON]    debug: signed POST (params in query)
//!   tiktok-ult --page PATH           debug: print a page's hydration JSON

#![allow(dead_code)]

mod api;
mod api_comments;
mod api_profile;
mod api_search;
mod bridge;
mod comments;
mod control;
mod ctx;
mod dm;
mod feed;
mod grid;
mod icons;
mod images;
mod inbox;
mod live;
mod model;
mod pager;
mod pb;
mod phone_frame;
mod player;
mod profile;
mod search;
mod share;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};

use bridge::{Bridge, Event};
use ctx::Ctx;
use feed::{FeedView, Loader};

const APP_ID: &str = "io.github.tiktok_ult";

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && ["--api", "--post", "--page", "--exec"].contains(&args[1].as_str()) {
        return debug_call(&args);
    }
    detach_from_terminal();
    install_crash_log();
    player::init();
    let mut flags = gtk::gio::ApplicationFlags::empty();
    if std::env::var_os("TTU_TEST").is_some() {
        // Test runs must not hand off to an already running instance.
        flags |= gtk::gio::ApplicationFlags::NON_UNIQUE;
    }
    let app = adw::Application::builder().application_id(APP_ID).flags(flags).build();
    app.connect_activate(|app| {
        if let Some(w) = app.active_window() {
            w.present();
            return;
        }
        build_ui(app);
    });
    app.run_with_args::<&str>(&[])
}

fn data_dir() -> std::path::PathBuf {
    dirs::data_dir().unwrap_or_else(|| ".".into()).join("tiktok-ult")
}

/// stderr of the detached process: ~/.local/share/tiktok-ult/tiktok-ult.log
/// (truncated each launch).
fn log_file() -> Option<std::fs::File> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::File::create(dir.join("tiktok-ult.log")).ok()
}

/// Append panics (with a backtrace) to ~/.local/share/tiktok-ult/crash.log,
/// since a detached instance has no terminal to print them to.
fn install_crash_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        let dir = data_dir();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let bt = std::backtrace::Backtrace::force_capture();
            let _ = writeln!(f, "--- panic at unix {now}: {info}\n{bt}\n");
        }
        default(info);
    }));
}

/// When started from a terminal, relaunch in a new session with no ties to
/// it and return the prompt immediately. Set TTU_FOREGROUND (or TTU_DEBUG /
/// TTU_TEST) to stay attached.
fn detach_from_terminal() {
    use std::io::IsTerminal;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    if ["TTU_FOREGROUND", "TTU_DEBUG", "TTU_TEST"].iter().any(|k| std::env::var_os(k).is_some()) {
        return;
    }
    if !(std::io::stdin().is_terminal() || std::io::stdout().is_terminal() || std::io::stderr().is_terminal()) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut cmd = Command::new(exe);
    cmd.args(std::env::args_os().skip(1))
        .env("TTU_FOREGROUND", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log_file().map(Stdio::from).unwrap_or_else(Stdio::null));
    // SAFETY: setsid is async-signal-safe and touches no shared state.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    if cmd.spawn().is_ok() {
        std::process::exit(0);
    }
}

fn debug_call(args: &[String]) -> glib::ExitCode {
    // If the app is already running, go through it (a second bridge on the
    // same browser profile would clash with it).
    {
        let params: serde_json::Value = args
            .get(3)
            .map(|s| serde_json::from_str(s).expect("params must be JSON"))
            .unwrap_or_else(|| serde_json::json!({}));
        let req = match args[1].as_str() {
            "--page" => serde_json::json!({"kind": "page", "path": args[2]}),
            "--exec" => serde_json::json!({"kind": "exec", "js": args[2]}),
            "--post" => serde_json::json!({"kind": "post", "path": args[2], "params": params}),
            _ => serde_json::json!({"kind": "get", "path": args[2], "params": params}),
        };
        if let Some(result) = control::request(&req) {
            return match result {
                Ok(serde_json::Value::String(s)) => {
                    println!("{s}");
                    glib::ExitCode::SUCCESS
                }
                Ok(v) => {
                    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                    glib::ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    glib::ExitCode::FAILURE
                }
            };
        }
    }
    let main_loop = glib::MainLoop::new(None, false);
    let bridge = match Bridge::spawn() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return glib::ExitCode::FAILURE;
        }
    };
    let params: serde_json::Value = args
        .get(3)
        .map(|s| serde_json::from_str(s).expect("params must be JSON"))
        .unwrap_or_else(|| serde_json::json!({}));
    let (mode, path) = (args[1].clone(), args[2].clone());
    let ml = main_loop.clone();
    let b = bridge.clone();
    glib::spawn_future_local(async move {
        let r = match mode.as_str() {
            "--page" => b.page_data(&path).await,
            "--exec" => b.exec(&path).await.map(serde_json::Value::String),
            "--post" => b.post(&path, params, serde_json::Value::Null).await,
            _ => b.get(&path, params).await,
        };
        match r {
            Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
            Err(e) => eprintln!("error: {e}"),
        }
        b.shutdown();
        ml.quit();
    });
    // Never hang (e.g. when the bridge cannot open a display).
    let ml = main_loop.clone();
    let b = bridge.clone();
    glib::timeout_add_local_once(std::time::Duration::from_secs(45), move || {
        eprintln!("error: timed out waiting for the bridge");
        b.shutdown();
        ml.quit();
    });
    main_loop.run();
    glib::ExitCode::SUCCESS
}

fn top_tab(label: &str) -> gtk::Button {
    let b = gtk::Button::with_label(label);
    b.add_css_class("ttu-toptab");
    b.set_focus_on_click(false);
    b
}

fn bottom_tab(icon: &str, label: &str) -> gtk::Button {
    let b = gtk::Button::new();
    let bx = gtk::Box::new(gtk::Orientation::Vertical, 1);
    bx.append(&icons::image(icon, "#ffffff", 24));
    bx.append(&gtk::Label::new(Some(label)));
    b.set_child(Some(&bx));
    b.add_css_class("ttu-tab");
    b.set_hexpand(true);
    b.set_focus_on_click(false);
    b
}

fn build_ui(app: &adw::Application) {
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("style.css"));
    gtk::style_context_add_provider_for_display(
        &gdk::Display::default().expect("display"),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    let bridge = match Bridge::spawn() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("tiktok-ult: {e}");
            std::process::exit(1);
        }
    };

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("TikTok")
        .default_width(432)
        .default_height(900)
        .width_request(320)
        .height_request(480)
        .build();
    window.add_css_class("ttu");

    let nav = adw::NavigationView::new();
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&nav));
    window.set_content(Some(&phone_frame::PhoneFrame::new(&toasts)));

    let (saved_volume, saved_muted) = Ctx::load_audio();
    let ctx = Rc::new(Ctx {
        bridge: bridge.clone(),
        window: window.clone(),
        nav: nav.clone(),
        toasts,
        muted: Cell::new(saved_muted),
        volume: Cell::new(saved_volume),
        active_feed: RefCell::new(None),
        active_pager: RefCell::new(None),
        self_ref: RefCell::new(std::rc::Weak::new()),
    });
    *ctx.self_ref.borrow_mut() = Rc::downgrade(&ctx);

    // ------------------------------------------------------------ home tab
    let for_you = FeedView::new(&ctx);
    let following = FeedView::new(&ctx);
    following.set_empty_text("Videos from accounts you follow show up here");
    let explore = FeedView::new(&ctx);

    let feeds = gtk::Stack::new();
    feeds.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    feeds.set_transition_duration(180);
    feeds.add_named(explore.widget(), Some("explore"));
    feeds.add_named(following.widget(), Some("following"));
    feeds.add_named(for_you.widget(), Some("foryou"));
    feeds.set_visible_child_name("foryou");

    let topbar = gtk::CenterBox::new();
    topbar.add_css_class("ttu-topbar");
    topbar.set_valign(gtk::Align::Start);
    let live_btn = icons::button("live", "#ffffff", 24, "LIVE");
    let mute_btn = icons::button(if ctx.muted.get() { "mute" } else { "volume" }, "#ffffff", 22, "Mute (M)");
    let left = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    left.append(&live_btn);
    left.append(&mute_btn);
    topbar.set_start_widget(Some(&left));
    let tabs = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    let t_explore = top_tab("Explore");
    let t_following = top_tab("Following");
    let t_foryou = top_tab("For You");
    t_foryou.add_css_class("active");
    tabs.append(&t_explore);
    tabs.append(&t_following);
    tabs.append(&t_foryou);
    topbar.set_center_widget(Some(&tabs));
    let search_btn = icons::button("search", "#ffffff", 24, "Search (/)");
    topbar.set_end_widget(Some(&search_btn));
    for w in [live_btn.upcast_ref::<gtk::Widget>(), mute_btn.upcast_ref(), search_btn.upcast_ref()] {
        w.add_css_class("ttu-shadow");
    }

    let home = gtk::Overlay::new();
    home.set_child(Some(&feeds));
    home.add_overlay(&topbar);

    // Loaders are installed lazily, the first time a feed is shown.
    let explore_loaded = Rc::new(Cell::new(false));
    let following_loaded = Rc::new(Cell::new(false));
    let select_feed: Rc<dyn Fn(&str)> = {
        let (ctx, feeds, explore, following) = (ctx.clone(), feeds.clone(), explore.clone(), following.clone());
        let (t_explore, t_following, t_foryou) = (t_explore.clone(), t_following.clone(), t_foryou.clone());
        let (explore_loaded, following_loaded) = (explore_loaded.clone(), following_loaded.clone());
        Rc::new(move |name: &str| {
            if name == "following" && !ctx.require_login() {
                return;
            }
            for (n, b) in [("explore", &t_explore), ("following", &t_following), ("foryou", &t_foryou)] {
                if n == name {
                    b.add_css_class("active");
                } else {
                    b.remove_css_class("active");
                }
            }
            feeds.set_visible_child_name(name);
            if name == "explore" && !explore_loaded.replace(true) {
                let b = ctx.bridge.clone();
                let loader: Loader = Rc::new(move || {
                    let b = b.clone();
                    Box::pin(async move { api::explore(&b, 120).await })
                });
                explore.set_loader(loader);
            }
            if name == "following" && !following_loaded.replace(true) {
                let b = ctx.bridge.clone();
                let cursor = Rc::new(RefCell::new(String::from("0")));
                let loader: Loader = Rc::new(move || {
                    let (b, cursor) = (b.clone(), cursor.clone());
                    Box::pin(async move {
                        let c = cursor.borrow().clone();
                        let (items, next, more) = api::following(&b, &c).await?;
                        *cursor.borrow_mut() = if next.is_empty() { c } else { next };
                        Ok(if more || !items.is_empty() { items } else { Vec::new() })
                    })
                });
                following.set_loader(loader);
            }
        })
    };
    for (name, b) in [("explore", &t_explore), ("following", &t_following), ("foryou", &t_foryou)] {
        let s = select_feed.clone();
        b.connect_clicked(move |_| s(name));
    }

    let c = ctx.clone();
    search_btn.connect_clicked(move |_| search::open(&c, None));
    let c = ctx.clone();
    live_btn.connect_clicked(move |_| live::open(&c));
    let toggle_mute: Rc<dyn Fn()> = {
        let (ctx, mute_btn) = (ctx.clone(), mute_btn.clone());
        Rc::new(move || {
            let m = !ctx.muted.get();
            ctx.store_audio(ctx.volume.get(), m);
            mute_btn.set_child(Some(&icons::image(if m { "mute" } else { "volume" }, "#ffffff", 22)));
            if let Some(f) = ctx.active_feed.borrow().as_ref() {
                f.apply_audio();
            }
        })
    };
    let tm = toggle_mute.clone();
    mute_btn.connect_clicked(move |_| tm());

    // ---------------------------------------------------------- bottom tabs
    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.add_named(&home, Some("home"));
    stack.add_named(&search::tab(&ctx), Some("discover"));
    stack.add_named(&inbox::tab(&ctx), Some("inbox"));
    stack.add_named(&profile::me_tab(&ctx), Some("me"));

    let tabbar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    tabbar.add_css_class("ttu-tabbar");
    tabbar.set_homogeneous(true);
    let tab_defs = [
        ("home", "home", "Home"),
        ("discover", "search", "Discover"),
        ("inbox", "inbox", "Inbox"),
        ("me", "person", "Profile"),
    ];
    let tab_buttons: Vec<(String, gtk::Button)> = tab_defs
        .iter()
        .map(|(name, icon, label)| {
            let b = bottom_tab(icon, label);
            tabbar.append(&b);
            (name.to_string(), b)
        })
        .collect();
    tab_buttons[0].1.add_css_class("active");
    for (name, b) in &tab_buttons {
        let (stack, all, name, for_you) = (stack.clone(), tab_buttons.clone(), name.clone(), for_you.clone());
        b.connect_clicked(move |_| {
            // Tapping Home while already there refreshes For You, like the app.
            if name == "home" && stack.visible_child_name().as_deref() == Some("home") {
                for_you.reload();
            }
            stack.set_visible_child_name(&name);
            for (n, b) in &all {
                if *n == name {
                    b.add_css_class("active");
                } else {
                    b.remove_css_class("active");
                }
            }
        });
    }

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&stack);
    root.append(&tabbar);
    let root_page = adw::NavigationPage::with_tag(&root, "TikTok", "root");
    nav.add(&root_page);

    // ------------------------------------------------------------ keyboard
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let (ctx, window, toggle_mute) = (ctx.clone(), window.clone(), toggle_mute.clone());
        keys.connect_key_pressed(move |_, key, _, mods| {
            if mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) {
                return glib::Propagation::Proceed;
            }
            // Never steal typing.
            if let Some(f) = gtk::prelude::RootExt::focus(&window) {
                if f.is::<gtk::Text>() || f.is::<gtk::TextView>() || f.is::<gtk::Entry>() || f.is::<gtk::SearchEntry>() {
                    return glib::Propagation::Proceed;
                }
            }
            if key == gdk::Key::Escape {
                if ctx.nav.visible_page().and_then(|p| p.tag()).as_deref() != Some("root") {
                    ctx.nav.pop();
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }
            if key == gdk::Key::m {
                toggle_mute();
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::slash {
                search::open(&ctx, None);
                return glib::Propagation::Stop;
            }
            let Some(feed) = ctx.active_feed.borrow().clone() else {
                let Some(pager) = ctx.active_pager.borrow().clone() else { return glib::Propagation::Proceed };
                match key {
                    gdk::Key::Down | gdk::Key::j | gdk::Key::Page_Down => pager.next(),
                    gdk::Key::Up | gdk::Key::k | gdk::Key::Page_Up => pager.prev(),
                    _ => return glib::Propagation::Proceed,
                }
                return glib::Propagation::Stop;
            };
            let page = feed.current_page();
            match key {
                gdk::Key::Down | gdk::Key::j | gdk::Key::Page_Down => feed.next(),
                gdk::Key::Up | gdk::Key::k | gdk::Key::Page_Up => feed.prev(),
                gdk::Key::space => {
                    if let Some(p) = page {
                        p.toggle_pause()
                    }
                }
                gdk::Key::l => {
                    if let Some(p) = page {
                        p.toggle_like()
                    }
                }
                gdk::Key::f => {
                    if let Some(p) = page {
                        p.toggle_save()
                    }
                }
                gdk::Key::c => {
                    if let Some(p) = page {
                        p.open_comments()
                    }
                }
                gdk::Key::s => {
                    if let Some(p) = page {
                        p.open_share()
                    }
                }
                gdk::Key::Left => {
                    if let Some(p) = page {
                        p.seek_relative(-5.0)
                    }
                }
                gdk::Key::Right => {
                    if let Some(p) = page {
                        p.seek_relative(5.0)
                    }
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
    }
    window.add_controller(keys);

    // ------------------------------------------------------- session wiring
    {
        let (ctx, for_you) = (ctx.clone(), for_you.clone());
        let known_login: Cell<Option<bool>> = Cell::new(None);
        bridge.subscribe(move |ev| match ev {
            Event::Login(now) => {
                let before = known_login.replace(Some(*now));
                if before == Some(false) && *now {
                    // Just signed in: put the browser away and start over with
                    // the personalised session.
                    ctx.bridge.hide();
                    ctx.bridge.navigate("https://www.tiktok.com/foryou");
                    ctx.toast("Logged in");
                    let (ctx, for_you) = (ctx.clone(), for_you.clone());
                    glib::spawn_future_local(async move {
                        player::set_headers(ctx.bridge.media_headers().await);
                        for_you.reload();
                    });
                }
            }
            Event::Ready => {
                let ctx = ctx.clone();
                glib::spawn_future_local(async move {
                    player::set_headers(ctx.bridge.media_headers().await);
                });
            }
            _ => {}
        });
    }

    {
        let (ctx, for_you) = (ctx.clone(), for_you.clone());
        glib::spawn_future_local(async move {
            player::set_headers(ctx.bridge.media_headers().await);
            let b = ctx.bridge.clone();
            let loader: Loader = Rc::new(move || {
                let b = b.clone();
                Box::pin(async move { api::for_you(&b).await })
            });
            for_you.set_loader(loader);
        });
    }

    // Debug hook: TTU_TEST=live | profile:NAME | search:QUERY | discover |
    // inbox | me | comments | share opens that screen a few seconds after start.
    if let Ok(test) = std::env::var("TTU_TEST") {
        let (ctx, stack) = (ctx.clone(), stack.clone());
        glib::timeout_add_local_once(std::time::Duration::from_secs(9), move || {
            let (kind, arg) = test.split_once(':').unwrap_or((test.as_str(), ""));
            match kind {
                "swipe" => {
                    let ctx = ctx.clone();
                    glib::timeout_add_local(std::time::Duration::from_millis(2500), move || {
                        if let Some(f) = ctx.active_feed.borrow().as_ref() {
                            f.next();
                        }
                        glib::ControlFlow::Continue
                    });
                }
                "live" => live::open(&ctx),
                "profile" => profile::open_by_name(&ctx, arg),
                "search" => search::open(&ctx, Some(arg)),
                "discover" | "inbox" | "me" => stack.set_visible_child_name(kind),
                "comments" | "share" => {
                    let page = ctx.active_feed.borrow().as_ref().and_then(|f| f.current_page());
                    if let Some(p) = page {
                        if kind == "comments" { p.open_comments() } else { p.open_share() }
                    }
                }
                _ => {}
            }
        });
    }

    control::serve(&bridge);

    let b = bridge.clone();
    window.connect_close_request(move |_| {
        b.shutdown();
        glib::Propagation::Proceed
    });
    window.present();
}
