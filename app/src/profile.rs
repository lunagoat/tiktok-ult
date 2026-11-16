//! Creator profile pages and the "Profile" (me) tab.

use std::rc::Rc;

use adw::prelude::*;

use crate::ctx::Ctx;
use crate::model::Author;

/// Push the profile page of `author` onto `ctx.nav`.
pub fn open(ctx: &Rc<Ctx>, author: &Author) {
    open_by_name(ctx, &author.unique_id);
}

/// Push the profile page of `@unique_id`.
pub fn open_by_name(ctx: &Rc<Ctx>, unique_id: &str) {
    ctx.toast(&format!("Profile of @{unique_id}: not implemented yet"));
}

/// Content of the bottom-bar "Profile" tab (own profile, or a login prompt).
pub fn me_tab(ctx: &Rc<Ctx>) -> gtk::Widget {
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
