//! Share sheet: copy link, download, open in browser.

use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::ctx::Ctx;
use crate::icons;
use crate::model::Item;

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
    // (candidate urls, file name) per file to save.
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

pub fn open(ctx: &Rc<Ctx>, item: &Item) {
    let dialog = adw::Dialog::new();
    dialog.set_title("Share");
    dialog.set_presentation_mode(adw::DialogPresentationMode::BottomSheet);
    dialog.set_content_width(420);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    list.set_margin_top(12);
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
    list.append(&copy);
    list.append(&dl);
    list.append(&web);
    let tt = row("browser", "Open in TikTok web window", "TikTok's own page, signed in as you");
    list.append(&tt);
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

    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&adw::HeaderBar::new());
    tv.set_content(Some(&list));
    dialog.set_child(Some(&tv));
    dialog.present(Some(&ctx.window));
}
