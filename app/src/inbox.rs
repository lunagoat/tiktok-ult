//! Inbox: notifications and messages.

use std::rc::Rc;

use adw::prelude::*;

use crate::ctx::Ctx;

/// Content of the bottom-bar "Inbox" tab.
pub fn tab(ctx: &Rc<Ctx>) -> gtk::Widget {
    let _ = ctx;
    let page = adw::StatusPage::new();
    page.set_title("Inbox");
    page.set_description(Some("Not implemented yet"));
    page.upcast()
}
