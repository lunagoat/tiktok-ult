//! Favourite collections: picker sheet and own-profile collection browser.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::ctx::Ctx;
use crate::model::{Collection, Item};

pub fn saved_toast(ctx: &Rc<Ctx>, manage: impl Fn() + 'static) {
    let toast = adw::Toast::new("Added to Favorites");
    toast.set_button_label(Some("Manage"));
    toast.set_timeout(6);
    toast.connect_button_clicked(move |_| manage());
    ctx.toasts.add_toast(toast);
}

fn notify(overlay: &adw::ToastOverlay, text: &str) {
    let toast = adw::Toast::new(text);
    toast.set_timeout(5);
    overlay.add_toast(toast);
}

fn collection_row(collection: &Collection) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("flat");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let cover = gtk::Picture::new();
    cover.set_size_request(56, 64);
    cover.set_content_fit(gtk::ContentFit::Cover);
    cover.set_can_shrink(true);
    crate::images::into_picture(&cover, &collection.cover, 128);
    row.append(&cover);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 4);
    text.set_hexpand(true);
    let name = gtk::Label::new(Some(&collection.name));
    name.set_halign(gtk::Align::Start);
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    name.add_css_class("heading");
    text.append(&name);
    let count = gtk::Label::new(Some(&format!("{} videos", collection.count)));
    count.set_halign(gtk::Align::Start);
    count.add_css_class("dim-label");
    text.append(&count);
    row.append(&text);
    button.set_child(Some(&row));
    button
}

/// Reload on each mapping so collections created in the picker appear here.
pub fn profile_section(ctx: &Rc<Ctx>) -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
    root.set_margin_start(12);
    root.set_margin_end(12);
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    let heading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title = gtk::Label::new(Some("Collections"));
    title.add_css_class("heading");
    title.set_hexpand(true);
    title.set_halign(gtk::Align::Start);
    heading.append(&title);
    let refresh = gtk::Button::with_label("Refresh");
    refresh.add_css_class("flat");
    heading.append(&refresh);
    root.append(&heading);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
    root.append(&list);
    let loading = Rc::new(Cell::new(false));
    let reload: Rc<dyn Fn()> = {
        let c = ctx.clone();
        let list = list.downgrade();
        Rc::new(move || {
            if loading.replace(true) {
                return;
            }
            let (c, list, loading) = (c.clone(), list.clone(), loading.clone());
            glib::spawn_future_local(async move {
                let result = crate::api_profile::collections(&c.bridge).await;
                loading.set(false);
                let Some(list) = list.upgrade() else { return };
                while let Some(child) = list.first_child() {
                    list.remove(&child);
                }
                match result {
                    Ok(collections) => {
                        if collections.is_empty() {
                            list.append(&gtk::Label::new(Some("No collections yet")));
                        }
                        for collection in collections {
                            let row = collection_row(&collection);
                            let c = c.clone();
                            row.connect_clicked(move |_| open_collection(&c, &collection));
                            list.append(&row);
                        }
                    }
                    Err(e) => {
                        tlog!("collections: list failed: {e}");
                        let label =
                            gtk::Label::new(Some(&format!("Could not load collections: {e}")));
                        label.set_wrap(true);
                        list.append(&label);
                    }
                }
            });
        })
    };
    let r = reload.clone();
    root.connect_map(move |_| r());
    refresh.connect_clicked(move |_| reload());
    root
}

pub fn open_picker(ctx: &Rc<Ctx>, item: &Item, on_added: Rc<dyn Fn(&str)>) {
    if !ctx.require_login() {
        return;
    }
    let dialog = adw::Dialog::new();
    dialog.set_title("Add to collection");
    dialog.set_presentation_mode(adw::DialogPresentationMode::BottomSheet);
    dialog.set_content_width(420);
    dialog.set_content_height(520);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let header = adw::HeaderBar::new();
    content.append(&header);
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_propagate_natural_height(true);
    scroll.set_vexpand(true);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 6);
    list.set_margin_start(16);
    list.set_margin_end(16);
    list.set_margin_bottom(16);
    let new = gtk::Button::with_label("New collection");
    new.add_css_class("suggested-action");
    list.append(&new);
    let status = gtk::Label::new(Some("Loading collections…"));
    status.set_wrap(true);
    list.append(&status);
    scroll.set_child(Some(&list));
    content.append(&scroll);
    let overlay = adw::ToastOverlay::new();
    overlay.set_child(Some(&content));
    dialog.set_child(Some(&overlay));
    let c = ctx.clone();
    let id = item.id.clone();
    let d = dialog.downgrade();
    let added = on_added.clone();
    let source = item.collection_id.clone();
    new.connect_clicked(move |_| {
        if let Some(d) = d.upgrade() {
            new_collection(&c, &id, &source, &d, added.clone());
        }
    });
    dialog.present(Some(&ctx.window));
    let c = ctx.clone();
    let id = item.id.clone();
    let from = item.collection_id.clone();
    let weak = dialog.downgrade();
    glib::spawn_future_local(async move {
        let result = crate::api_profile::collections(&c.bridge).await;
        let Some(dialog) = weak.upgrade() else { return };
        match result {
            Ok(collections) => {
                status.set_text(if collections.is_empty() {
                    "Create your first collection"
                } else {
                    "Choose a collection"
                });
                let busy = Rc::new(Cell::new(false));
                for collection in collections {
                    let row = collection_row(&collection);
                    let (c, id, d, overlay, busy) = (
                        c.clone(),
                        id.clone(),
                        dialog.downgrade(),
                        overlay.downgrade(),
                        busy.clone(),
                    );
                    let from = from.clone();
                    let added = on_added.clone();
                    row.connect_clicked(move |_| {
                        if busy.replace(true) {
                            return;
                        }
                        let (c, id, d, overlay, busy, collection) = (
                            c.clone(),
                            id.clone(),
                            d.clone(),
                            overlay.clone(),
                            busy.clone(),
                            collection.clone(),
                        );
                        let from = from.clone();
                        let added = added.clone();
                        glib::spawn_future_local(async move {
                            let result = crate::api::move_to_collection(
                                &c.bridge,
                                &from,
                                &collection.id,
                                &id,
                            )
                            .await;
                            busy.set(false);
                            match result {
                                Ok(()) => {
                                    added(&collection.id);
                                    if let Some(d) = d.upgrade() {
                                        d.close();
                                    }
                                    c.toast(&format!("Added to {}", collection.name));
                                }
                                Err(e) => {
                                    tlog!("collections: add failed: {e}");
                                    if let Some(overlay) = overlay.upgrade() {
                                        notify(&overlay, &e);
                                    }
                                }
                            }
                        });
                    });
                    list.append(&row);
                }
            }
            Err(e) => {
                tlog!("collections: picker list failed: {e}");
                status.set_text(&format!("Could not load collections: {e}"));
                notify(&overlay, &e);
            }
        }
    });
}

fn new_collection(
    ctx: &Rc<Ctx>,
    item_id: &str,
    from: &str,
    picker: &adw::Dialog,
    on_added: Rc<dyn Fn(&str)>,
) {
    let dialog = adw::Dialog::new();
    dialog.set_title("New collection");
    dialog.set_content_width(360);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(&adw::HeaderBar::new());
    let entry = adw::EntryRow::new();
    entry.set_title("Collection name (1–30 characters)");
    content.append(&entry);
    let private = adw::SwitchRow::new();
    private.set_title("Private collection");
    private.set_active(true);
    content.append(&private);
    let create = gtk::Button::with_label("Create and add video");
    create.add_css_class("suggested-action");
    create.set_sensitive(false);
    create.set_margin_bottom(16);
    content.append(&create);
    let b = create.downgrade();
    entry.connect_changed(move |e| {
        if let Some(b) = b.upgrade() {
            b.set_sensitive(!e.text().trim().is_empty() && e.text().trim().chars().count() <= 30);
        }
    });
    let overlay = adw::ToastOverlay::new();
    overlay.set_child(Some(&content));
    dialog.set_child(Some(&overlay));
    let (c, id, d, picker) = (
        ctx.clone(),
        item_id.to_string(),
        dialog.downgrade(),
        picker.downgrade(),
    );
    let created = Rc::new(RefCell::new(None::<String>));
    let overlay = overlay.downgrade();
    let from = from.to_string();
    create.connect_clicked(move |button| {
        button.set_sensitive(false);
        let (c, id, d, picker, overlay, button) = (
            c.clone(),
            id.clone(),
            d.clone(),
            picker.clone(),
            overlay.clone(),
            button.clone(),
        );
        let created = created.clone();
        let from = from.clone();
        let added = on_added.clone();
        let entry = entry.clone();
        let privacy_row = private.clone();
        let name = entry.text().trim().to_string();
        let private = private.is_active();
        entry.set_sensitive(false);
        privacy_row.set_sensitive(false);
        glib::spawn_future_local(async move {
            let existing = created.borrow().clone();
            let collection_id = match existing {
                Some(id) => Ok(id),
                None => crate::api::create_collection(&c.bridge, &name, private).await,
            };
            let result = match collection_id {
                Ok(collection_id) => {
                    *created.borrow_mut() = Some(collection_id.clone());
                    entry.set_sensitive(false);
                    privacy_row.set_sensitive(false);
                    button.set_label("Retry adding video");
                    crate::api::move_to_collection(&c.bridge, &from, &collection_id, &id)
                        .await
                        .map_err(|e| format!("Collection created; video was not added: {e}"))
                }
                Err(e) => Err(e),
            };
            match result {
                Ok(()) => {
                    if let Some(id) = created.borrow().as_ref() {
                        added(id);
                    }
                    if let Some(d) = d.upgrade() {
                        d.close();
                    }
                    if let Some(d) = picker.upgrade() {
                        d.close();
                    }
                    c.toast(&format!("Created {name} and added video"));
                }
                Err(e) => {
                    tlog!("collections: create failed: {e}");
                    if let Some(overlay) = overlay.upgrade() {
                        notify(&overlay, &e);
                    }
                    if created.borrow().is_none() {
                        entry.set_sensitive(true);
                        privacy_row.set_sensitive(true);
                    }
                    button.set_sensitive(true);
                }
            }
        });
    });
    dialog.present(Some(&ctx.window));
}

fn open_collection(ctx: &Rc<Ctx>, collection: &Collection) {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let header = adw::HeaderBar::new();
    content.append(&header);
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    let grid = crate::grid::VideoGrid::new(ctx, &collection.name);
    grid.set_empty_text("This collection is empty");
    grid.attach_scroll(&scroll);
    scroll.set_child(Some(grid.widget()));
    content.append(&scroll);
    let cursor = Rc::new(RefCell::new(String::from("0")));
    let exhausted = Rc::new(Cell::new(false));
    let b = ctx.bridge.clone();
    let id = collection.id.clone();
    grid.set_loader(Rc::new(move || {
        let (b, id, cursor, exhausted) = (b.clone(), id.clone(), cursor.clone(), exhausted.clone());
        Box::pin(async move {
            if exhausted.get() {
                return Ok(Vec::new());
            }
            let current = cursor.borrow().clone();
            let (items, next, more) =
                crate::api_profile::collection_items(&b, &id, &current).await?;
            exhausted.set(!more || next == current || next.is_empty());
            *cursor.borrow_mut() = next;
            Ok(items)
        })
    }));
    ctx.push(&collection.name, &content);
}
