//! Shared application context handed to every screen.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;

use crate::bridge::Bridge;
use crate::feed::FeedView;

pub struct Ctx {
    pub bridge: Bridge,
    pub window: adw::ApplicationWindow,
    /// Push full-screen pages (profiles, search, nested feeds) here.
    pub nav: adw::NavigationView,
    pub toasts: adw::ToastOverlay,
    pub muted: Cell<bool>,
    pub volume: Cell<f64>,
    /// The feed currently on screen, if any (target of keyboard shortcuts).
    pub active_feed: RefCell<Option<FeedView>>,
    /// A non-feed pager on screen (LIVE) that should get next/previous keys.
    pub active_pager: RefCell<Option<crate::pager::Pager>>,
    pub self_ref: RefCell<Weak<Ctx>>,
}

impl Ctx {
    pub fn rc(&self) -> Rc<Ctx> {
        self.self_ref.borrow().upgrade().expect("ctx alive")
    }

    pub fn toast(&self, msg: &str) {
        let t = adw::Toast::new(msg);
        t.set_timeout(2);
        self.toasts.add_toast(t);
    }

    pub fn logged_in(&self) -> bool {
        self.bridge.logged_in()
    }

    /// Returns true when logged in; otherwise offers the login window.
    pub fn require_login(&self) -> bool {
        if self.logged_in() {
            return true;
        }
        let d = adw::AlertDialog::new(
            Some("Log in to TikTok"),
            Some("This needs your TikTok account. A browser window will open on TikTok's own login page; it closes by itself once you are signed in."),
        );
        d.add_responses(&[("cancel", "Not now"), ("login", "Log in")]);
        d.set_response_appearance("login", adw::ResponseAppearance::Suggested);
        d.set_default_response(Some("login"));
        d.set_close_response("cancel");
        let ctx = self.rc();
        d.connect_response(None, move |_, r| {
            if r == "login" {
                ctx.start_login();
            }
        });
        d.present(Some(&self.window));
        false
    }

    pub fn start_login(&self) {
        // Start from a clean slate: leftovers of an expired session make
        // TikTok's login page bounce ("already logged in").
        if !self.logged_in() {
            self.bridge.reset_session();
        }
        self.bridge.show(Some("https://www.tiktok.com/login"));
    }

    pub fn log_out(&self) {
        self.bridge.reset_session();
        self.toast("Logged out");
    }

    /// Push a page onto the navigation stack.
    pub fn push(&self, title: &str, child: &impl IsA<gtk::Widget>) -> adw::NavigationPage {
        let page = adw::NavigationPage::new(child, title);
        self.nav.push(&page);
        page
    }

    pub fn pop(&self) {
        self.nav.pop();
    }

    pub fn copy_text(&self, text: &str) {
        self.window.clipboard().set_text(text);
    }

    pub fn open_uri(&self, uri: &str) {
        gtk::UriLauncher::new(uri).launch(Some(&self.window), gtk::gio::Cancellable::NONE, |_| {});
    }
}

/// Tie `value` (typically the Rust state behind a screen) to the lifetime of
/// `widget`: it is kept alive until the widget has been removed from the
/// window for good. Lets callers drop their handle right after building UI.
pub fn keep_alive<T: 'static>(widget: &impl IsA<gtk::Widget>, value: T) {
    let holder = Rc::new(RefCell::new(Some(value)));
    widget.connect_unrealize(move |w| {
        let (holder, w) = (holder.clone(), w.downgrade());
        // Unrealize also happens on reparenting; only let go if the widget
        // is still detached once the main loop is idle again.
        gtk::glib::idle_add_local_once(move || {
            if w.upgrade().map(|w| w.root().is_none()).unwrap_or(true) {
                holder.borrow_mut().take();
            }
        });
    });
}
