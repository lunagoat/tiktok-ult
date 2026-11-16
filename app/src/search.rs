//! Search / Discover.

use std::rc::Rc;

use adw::prelude::*;

use crate::ctx::Ctx;

/// Push a search page; with `query` it starts with those results.
pub fn open(ctx: &Rc<Ctx>, query: Option<&str>) {
    ctx.toast(&format!("Search {}: not implemented yet", query.unwrap_or("")));
}

/// Content of the bottom-bar "Discover" tab.
pub fn tab(ctx: &Rc<Ctx>) -> gtk::Widget {
    let _ = ctx;
    let page = adw::StatusPage::new();
    page.set_title("Discover");
    page.set_description(Some("Not implemented yet"));
    page.upcast()
}
