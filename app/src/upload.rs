//! Upload a video, posted through TikTok Studio's own upload page.
//!
//! The upload protocol (chunked VOD upload + signed publish) isn't practical
//! to reimplement, so like `share_card` this drives
//! tiktok.com/tiktokstudio/upload in a hidden bridge tab: hand the file to
//! its file input, wait for TikTok to upload it, fill the caption, set who can
//! watch and the comment/duet/stitch permissions with the page's own
//! controls, then press its Post button. Elements are found by TikTok's
//! `data-e2e` ids (from its upload form) and verified after every step;
//! failures log what the page showed.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{json, Value};

use crate::ctx::Ctx;
use crate::icons;

const TAB: &str = "upload";
const URL: &str = "https://www.tiktok.com/tiktokstudio/upload";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    Everyone,
    Friends,
    OnlyYou,
}

impl Visibility {
    const ALL: [Visibility; 3] = [Visibility::Everyone, Visibility::Friends, Visibility::OnlyYou];
    fn label(self) -> &'static str {
        match self {
            Visibility::Everyone => "Everyone",
            Visibility::Friends => "Friends",
            Visibility::OnlyYou => "Only you",
        }
    }
    /// How the option may read on TikTok's page (private accounts say
    /// "Followers" instead of "Everyone").
    fn page_pattern(self) -> &'static str {
        match self {
            Visibility::Everyone => "^(everyone|public|followers)",
            Visibility::Friends => "^friends",
            Visibility::OnlyYou => "^(only you|private)",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Post {
    pub path: PathBuf,
    pub caption: String,
    pub visibility: Visibility,
    pub comments: bool,
    pub duet: bool,
    pub stitch: bool,
}

/// Why posting failed. `posted_maybe`: Post was pressed, so never retry.
#[derive(Debug)]
pub struct PostError {
    pub msg: String,
    pub posted_maybe: bool,
}

fn err(msg: impl Into<String>) -> PostError {
    PostError { msg: msg.into(), posted_maybe: false }
}

// ------------------------------------------------------------ page driving

async fn pause(ms: u64) {
    glib::timeout_future(Duration::from_millis(ms)).await;
}

async fn exec(ctx: &Ctx, js: &str) -> Value {
    match ctx.bridge.aux(json!({"op": "exec", "tab": TAB, "js": js})).await {
        Ok(out) => serde_json::from_str(&out).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    }
}

async fn click(ctx: &Ctx, at: &Value) -> Result<(), PostError> {
    let (Some(x), Some(y)) = (at.get("x").and_then(Value::as_f64), at.get("y").and_then(Value::as_f64)) else {
        return Err(err("element not found"));
    };
    ctx.bridge.aux(json!({"op": "click", "tab": TAB, "x": x, "y": y})).await.map(|_| ()).map_err(err)
}

/// Run `js` until it returns an object with x/y.
async fn wait_for(ctx: &Ctx, js: &str, tries: u32, every: u64) -> Option<Value> {
    for _ in 0..tries {
        let v = exec(ctx, js).await;
        if v.get("x").is_some() {
            return Some(v);
        }
        pause(every).await;
    }
    None
}

const PRELUDE: &str = r#"
const vis = e => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
const at = e => { e.scrollIntoView({block: 'center', inline: 'nearest'}); const r = e.getBoundingClientRect();
  return JSON.stringify({x: r.left + r.width / 2, y: r.top + r.height / 2}); };
const txt = e => (e?.innerText || '').trim();
const q = id => document.querySelector(`[data-e2e="${id}"]`);
const editor = () => q('caption_container')?.querySelector('[contenteditable="true"]');
const postBtn = () => { const c = q('post_video_button'); return c && (c.tagName === 'BUTTON' ? c : c.querySelector('button')) || c; };
const enabled = b => b && !b.disabled && b.getAttribute('aria-disabled') !== 'true'
  && !/disabled/i.test(b.className.toString()) && b.getAttribute('data-disabled') !== 'true';
const modals = () => [...document.querySelectorAll('.TUXModal,[role=dialog],[role=alertdialog]')].filter(vis);
"#;

fn js(body: &str) -> String {
    format!("(() => {{ {PRELUDE}\n{body} }})()")
}

/// Everything relevant on the page, for the log when a step fails.
const DESCRIBE: &str = r#"
  const b = postBtn();
  return JSON.stringify({
    url: location.pathname,
    status: txt(q('upload_status_container')).slice(0, 160),
    caption: editor() ? txt(editor()).slice(0, 80) : null,
    visibility: txt(q('video_visibility_container')).slice(0, 80),
    perms: txt(q('user_perm_container')).slice(0, 120),
    post: b ? txt(b) + (enabled(b) ? '' : ' (disabled)') : null,
    modals: modals().map(m => txt(m).slice(0, 160)),
  });"#;

async fn describe(ctx: &Ctx) -> String {
    exec(ctx, &js(DESCRIBE)).await.to_string()
}

async fn leave(ctx: &Ctx) {
    // Closing the target skips any "leave site?" prompt.
    let _ = ctx.bridge.aux(json!({"op": "close", "tab": TAB})).await;
}

/// Post `post`, reporting progress text and an optional 0..1 fraction.
pub async fn publish(ctx: &Ctx, post: &Post, progress: &dyn Fn(&str, Option<f64>)) -> Result<(), PostError> {
    tlog!("upload: posting {} ({:?})", post.path.display(), post.visibility);
    let r = publish_inner(ctx, post, progress).await;
    match &r {
        Ok(()) => tlog!("upload: posted"),
        Err(e) => {
            tlog!("upload: failed (pressed Post: {}): {} — page: {}", e.posted_maybe, e.msg, describe(ctx).await);
        }
    }
    // Keep the tab only when Post may have gone through (to inspect).
    if !matches!(&r, Err(e) if e.posted_maybe) {
        leave(ctx).await;
    }
    r
}

async fn publish_inner(ctx: &Ctx, post: &Post, progress: &dyn Fn(&str, Option<f64>)) -> Result<(), PostError> {
    progress("Opening TikTok Studio…", None);
    // A fresh tab each time: no leftovers from an earlier attempt.
    leave(ctx).await;
    ctx.bridge
        .aux(json!({"op": "open", "tab": TAB, "url": URL}))
        .await
        .map_err(|e| err(format!("couldn't open TikTok Studio: {e}")))?;

    // 1. The page's file input.
    let input = js(r#"
      if (/\/login/.test(location.pathname)) return JSON.stringify({login: true});
      const i = document.querySelector('input[type=file][accept*="video"]') || document.querySelector('input[type=file]');
      return i ? JSON.stringify({x: 0, y: 0}) : '';"#);
    let mut found = false;
    for _ in 0..60 {
        let v = exec(ctx, &input).await;
        if v.get("login").is_some() {
            return Err(err("TikTok wants you to log in again"));
        }
        if v.get("x").is_some() {
            found = true;
            break;
        }
        pause(300).await;
    }
    if !found {
        return Err(err("TikTok Studio's upload page didn't load"));
    }
    let path = post.path.to_string_lossy().to_string();
    ctx.bridge
        .aux(json!({"op": "file", "tab": TAB, "selector": "input[type=file][accept*=\"video\"]", "path": path}))
        .await
        .map_err(|e| err(format!("couldn't hand the file to TikTok: {e}")))?;

    // 2. The post form appears while the video uploads.
    progress("Uploading…", Some(0.0));
    let form = js(r#"return editor() && postBtn() ? JSON.stringify({x: 0, y: 0}) : '';"#);
    if wait_for(ctx, &form, 120, 500).await.is_none() {
        return Err(err("TikTok didn't accept the video"));
    }

    // 3. Caption: replace TikTok's pre-filled file name.
    set_caption(ctx, &post.caption).await?;

    // 4. Who can watch.
    set_visibility(ctx, post.visibility).await?;

    // 5. Comment / Duet / Stitch.
    set_permissions(ctx, post).await?;

    // 6. Wait for the upload to finish (Post becomes clickable).
    let state = js(r#"
      const s = txt(q('upload_status_container'));
      const m = s.match(/(\d{1,3}(?:\.\d+)?)\s?%/);
      const failed = /failed|couldn.t upload|error|try again/i.test(s);
      const done = enabled(postBtn()) && !/uploading|processing/i.test(s) ;
      return JSON.stringify({pct: m ? parseFloat(m[1]) : null, done, failed, status: s.slice(0, 120)});"#);
    let mut ready = false;
    // Large files: allow up to ~30 minutes.
    for _ in 0..3600 {
        let v = exec(ctx, &state).await;
        if v["failed"] == true {
            return Err(err(format!("TikTok couldn't upload the video: {}", v["status"].as_str().unwrap_or(""))));
        }
        if v["done"] == true {
            ready = true;
            break;
        }
        let pct = v["pct"].as_f64();
        progress(
            &match pct {
                Some(p) => format!("Uploading… {p:.0}%"),
                None => "Uploading…".into(),
            },
            pct.map(|p| (p / 100.0).clamp(0.0, 1.0)),
        );
        pause(500).await;
    }
    if !ready {
        return Err(err("the upload didn't finish"));
    }
    // Re-check the settings: TikTok can reset them when processing ends.
    set_visibility(ctx, post.visibility).await?;

    // 7. Post.
    progress("Posting…", Some(1.0));
    let Some(b) = wait_for(ctx, &js("const b = postBtn(); return enabled(b) ? at(b) : '';"), 20, 250).await else {
        return Err(err("TikTok's Post button isn't available"));
    };
    click(ctx, &b).await?;
    let pressed = |msg: &str| PostError { msg: msg.into(), posted_maybe: true };

    // 8. Success = TikTok moves on to "Manage your posts" or says it's
    // published. A confirmation dialog ("Post now" etc.) is accepted once.
    let outcome = js(r#"
      if (/\/tiktokstudio\/content/.test(location.pathname)) return JSON.stringify({ok: true});
      const body = document.body.innerText.slice(-6000);
      if (/video(s)? published|your video (is being|has been) (uploaded|posted)|posted successfully/i.test(body)) return JSON.stringify({ok: true});
      for (const m of modals()) {
        const b = [...m.querySelectorAll('button')].filter(vis).find(b => /^(post now|post|continue|confirm|ok)$/i.test(txt(b)));
        if (b) return JSON.stringify({confirm: JSON.parse(at(b)), text: txt(m).slice(0, 160)});
      }
      if (/something went wrong|couldn.t post|failed to post/i.test(body)) return JSON.stringify({failed: true});
      return '';"#);
    let mut confirmed = false;
    for _ in 0..120 {
        let v = exec(ctx, &outcome).await;
        if v.get("ok").is_some() {
            return Ok(());
        }
        if v.get("failed").is_some() {
            return Err(pressed("TikTok said something went wrong while posting"));
        }
        if let Some(c) = v.get("confirm") {
            if confirmed {
                return Err(pressed(&format!("TikTok is asking: {}", v["text"].as_str().unwrap_or(""))));
            }
            tlog!("upload: confirming TikTok dialog: {}", v["text"].as_str().unwrap_or(""));
            confirmed = true;
            click(ctx, c).await.map_err(|e| pressed(&e.msg))?;
        }
        pause(500).await;
    }
    Err(pressed("pressed Post but couldn't confirm it went through"))
}

async fn set_caption(ctx: &Ctx, caption: &str) -> Result<(), PostError> {
    let Some(at) = wait_for(ctx, &js("const e = editor(); return e ? at(e) : '';"), 20, 250).await else {
        return Err(err("TikTok's caption box didn't appear"));
    };
    click(ctx, &at).await?;
    pause(150).await;
    // Select the whole pre-filled caption so typing replaces it.
    let select_all = js(r#"
      const e = editor(); if (!e) return '';
      e.focus(); const r = document.createRange(); r.selectNodeContents(e);
      const s = getSelection(); s.removeAllRanges(); s.addRange(r);
      return JSON.stringify({x: 0, y: 0});"#);
    exec(ctx, &select_all).await;
    pause(100).await;
    if caption.trim().is_empty() {
        let _ = ctx.bridge.aux(json!({"op": "key", "tab": TAB, "key": "Backspace"})).await;
    } else {
        for (i, line) in caption.trim().lines().enumerate() {
            if i > 0 {
                let _ = ctx.bridge.aux(json!({"op": "key", "tab": TAB, "key": "Enter"})).await;
            }
            if !line.is_empty() {
                let _ = ctx.bridge.aux(json!({"op": "type", "tab": TAB, "text": line})).await;
            }
            pause(80).await;
        }
    }
    pause(300).await;
    // Close a #hashtag / @mention suggestion list without picking from it.
    let _ = ctx.bridge.aux(json!({"op": "key", "tab": TAB, "key": "Escape"})).await;
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let now = exec(ctx, &js("return JSON.stringify(editor() ? txt(editor()) : null);")).await;
    let now = now.as_str().unwrap_or("");
    if norm(now) != norm(caption) {
        return Err(err(format!("the caption didn't stick (TikTok shows {now:?})")));
    }
    Ok(())
}

async fn set_visibility(ctx: &Ctx, v: Visibility) -> Result<(), PostError> {
    let pat = serde_json::to_string(v.page_pattern()).unwrap_or_default();
    // Already set? Otherwise open the dropdown.
    let check = js(&format!(
        r#"const c = q('video_visibility_container'); if (!c) return JSON.stringify({{missing: true}});
        const re = new RegExp({pat}, 'i');
        const shown = txt(c).split('\n').map(l => l.trim()).filter(Boolean);
        if (shown.slice(1).some(l => re.test(l))) return JSON.stringify({{ok: true}});
        const t = c.querySelector('[role=combobox],button,[aria-haspopup],[class*="Select"]') || c;
        return at(t);"#
    ));
    let v0 = exec(ctx, &check).await;
    if v0.get("ok").is_some() {
        return Ok(());
    }
    if v0.get("missing").is_some() {
        if v == Visibility::Everyone {
            return Ok(()); // the default
        }
        return Err(err("TikTok's \"Who can watch\" setting isn't on the page"));
    }
    click(ctx, &v0).await?;
    let option = js(&format!(
        r#"const re = new RegExp({pat}, 'i');
        const o = [...document.querySelectorAll('[role=option],[role=menuitem],[role=menuitemradio],li')].filter(vis)
          .find(o => re.test(txt(o)));
        return o ? at(o) : '';"#
    ));
    let Some(o) = wait_for(ctx, &option, 12, 200).await else {
        return Err(err(format!("couldn't find \"{}\" in TikTok's visibility menu", v.label())));
    };
    click(ctx, &o).await?;
    pause(300).await;
    if exec(ctx, &check).await.get("ok").is_none() {
        return Err(err(format!("TikTok didn't take the \"{}\" visibility", v.label())));
    }
    Ok(())
}

async fn set_permissions(ctx: &Ctx, post: &Post) -> Result<(), PostError> {
    // The checkboxes can sit behind "Show more" / advanced settings.
    let perms = js(r#"
      const c = q('user_perm_container');
      if (!c) {
        const a = q('advanced_settings_container');
        const more = a && [...a.querySelectorAll('button,[role=button],div,span')].filter(vis)
          .find(e => /^(show more|more options|advanced settings)$/i.test(txt(e)));
        return more ? JSON.stringify({expand: JSON.parse(at(more))}) : JSON.stringify({missing: true});
      }
      const boxes = [...c.querySelectorAll('input[type=checkbox]')].map(cb => {
        let r = cb; while (r && r !== c && !txt(r)) r = r.parentElement;
        return { name: txt(r).toLowerCase(), checked: cb.checked, disabled: cb.disabled,
                 at: JSON.parse(at(cb.closest('label,[class*="Checkbox"]') || cb.parentElement || cb)) };
      });
      return JSON.stringify({boxes});"#);
    let mut v = exec(ctx, &perms).await;
    if let Some(e) = v.get("expand") {
        click(ctx, e).await?;
        pause(400).await;
        v = exec(ctx, &perms).await;
    }
    let want = [("comment", post.comments), ("duet", post.duet), ("stitch", post.stitch)];
    let Some(boxes) = v["boxes"].as_array().cloned() else {
        // Defaults are all allowed; only a change needs the controls.
        if want.iter().all(|(_, on)| *on) {
            return Ok(());
        }
        return Err(err("TikTok's comment/duet/stitch settings aren't on the page"));
    };
    for (name, on) in want {
        let Some(b) = boxes.iter().find(|b| b["name"].as_str().unwrap_or("").contains(name)) else {
            if on {
                continue;
            }
            return Err(err(format!("TikTok has no \"{name}\" setting for this video")));
        };
        if b["checked"].as_bool() == Some(on) {
            continue;
        }
        if b["disabled"] == true {
            return Err(err(format!("TikTok doesn't let you change \"{name}\" here")));
        }
        click(ctx, &b["at"]).await?;
        pause(250).await;
    }
    // Verify.
    let v = exec(ctx, &perms).await;
    for (name, on) in want {
        if let Some(b) = v["boxes"].as_array().and_then(|bs| bs.iter().find(|b| b["name"].as_str().unwrap_or("").contains(name)).cloned()) {
            if b["checked"].as_bool() != Some(on) {
                return Err(err(format!("couldn't set \"{name}\" on TikTok's page")));
            }
        }
    }
    Ok(())
}

// --------------------------------------------------------------------- UI

fn human_size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.0} KB", b / 1e3)
    }
}

/// The Create screen: pick a video, caption it, choose who can watch, post.
pub fn open(ctx: &Rc<Ctx>) {
    if !ctx.require_login() {
        return;
    }
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("ttu-page");

    let header = adw::HeaderBar::new();
    let title = gtk::Label::new(Some("Post video"));
    title.add_css_class("heading");
    header.set_title_widget(Some(&title));
    root.append(&header);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 18);
    body.set_margin_top(12);
    body.set_margin_bottom(18);
    body.set_margin_start(16);
    body.set_margin_end(16);
    scroll.set_child(Some(&body));
    root.append(&scroll);

    // Video: picker + preview.
    let preview = gtk::Video::new();
    preview.set_autoplay(true);
    preview.set_loop(true);
    preview.set_size_request(-1, 300);
    preview.set_visible(false);
    preview.add_css_class("ttu-upload-preview");
    let pick = gtk::Button::new();
    let pick_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    pick_box.set_margin_top(24);
    pick_box.set_margin_bottom(24);
    pick_box.append(&icons::image("add", "#ffffff", 32));
    let pick_label = gtk::Label::new(Some("Select video"));
    pick_label.add_css_class("heading");
    pick_box.append(&pick_label);
    let pick_hint = gtk::Label::new(Some("MP4 recommended · up to 60 minutes"));
    pick_hint.add_css_class("dim-label");
    pick_hint.set_wrap(true);
    pick_box.append(&pick_hint);
    pick.set_child(Some(&pick_box));
    pick.add_css_class("card");
    body.append(&preview);
    body.append(&pick);

    // Caption.
    let cap_title = gtk::Label::new(Some("Caption"));
    cap_title.set_xalign(0.0);
    cap_title.add_css_class("heading");
    let caption = gtk::TextView::new();
    caption.set_wrap_mode(gtk::WrapMode::WordChar);
    caption.set_top_margin(10);
    caption.set_bottom_margin(10);
    caption.set_left_margin(10);
    caption.set_right_margin(10);
    caption.set_size_request(-1, 96);
    caption.add_css_class("card");
    let count = gtk::Label::new(Some("0/4000"));
    count.set_xalign(1.0);
    count.add_css_class("dim-label");
    count.add_css_class("caption");
    let cap_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    cap_box.append(&cap_title);
    cap_box.append(&caption);
    cap_box.append(&count);
    body.append(&cap_box);

    // Settings.
    let group = adw::PreferencesGroup::new();
    let who = adw::ComboRow::new();
    who.set_title("Who can watch this video");
    who.set_model(Some(&gtk::StringList::new(&Visibility::ALL.map(|v| v.label()))));
    let comments = adw::SwitchRow::new();
    comments.set_title("Allow comments");
    comments.set_active(true);
    let duet = adw::SwitchRow::new();
    duet.set_title("Allow Duet");
    duet.set_active(true);
    let stitch = adw::SwitchRow::new();
    stitch.set_title("Allow Stitch");
    stitch.set_active(true);
    group.add(&who);
    group.add(&comments);
    group.add(&duet);
    group.add(&stitch);
    body.append(&group);

    // Progress + Post.
    let status = gtk::Label::new(None);
    status.set_wrap(true);
    status.set_xalign(0.0);
    status.set_visible(false);
    let bar = gtk::ProgressBar::new();
    bar.set_visible(false);
    let post_btn = gtk::Button::with_label("Post");
    post_btn.add_css_class("suggested-action");
    post_btn.add_css_class("pill");
    post_btn.set_sensitive(false);
    let fallback = gtk::Button::with_label("Open TikTok Studio");
    fallback.add_css_class("pill");
    fallback.set_visible(false);
    body.append(&status);
    body.append(&bar);
    body.append(&post_btn);
    body.append(&fallback);

    let file: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));
    let busy = Rc::new(Cell::new(false));

    // Caption counter.
    {
        let count = count.clone();
        caption.buffer().connect_changed(move |b| {
            let n = b.text(&b.start_iter(), &b.end_iter(), false).chars().count();
            count.set_text(&format!("{n}/4000"));
            if n > 4000 {
                count.add_css_class("error");
            } else {
                count.remove_css_class("error");
            }
        });
    }

    // Pick a file.
    {
        let (ctx, file, preview, pick_label, pick_hint, post_btn, caption, busy) = (
            ctx.clone(),
            file.clone(),
            preview.clone(),
            pick_label.clone(),
            pick_hint.clone(),
            post_btn.clone(),
            caption.clone(),
            busy.clone(),
        );
        pick.connect_clicked(move |_| {
            if busy.get() {
                return;
            }
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Videos"));
            filter.add_mime_type("video/*");
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            let dialog = gtk::FileDialog::builder().title("Select a video").modal(true).filters(&filters).build();
            if let Some(dir) = glib::user_special_dir(glib::UserDirectory::Videos) {
                dialog.set_initial_folder(Some(&gio::File::for_path(dir)));
            }
            let (file, preview, pick_label, pick_hint, post_btn, caption) =
                (file.clone(), preview.clone(), pick_label.clone(), pick_hint.clone(), post_btn.clone(), caption.clone());
            dialog.open(Some(&ctx.window), gio::Cancellable::NONE, move |r| {
                let Ok(f) = r else { return };
                let Some(path) = f.path() else { return };
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                pick_label.set_text(&name);
                pick_hint.set_text(&format!("{} · tap to change", human_size(size)));
                let media = gtk::MediaFile::for_file(&f);
                media.set_muted(true);
                preview.set_media_stream(Some(&media));
                preview.set_visible(true);
                post_btn.set_sensitive(true);
                // Start the caption from the file name, like TikTok does.
                let b = caption.buffer();
                if b.char_count() == 0 {
                    let stem = Path::new(&name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    b.set_text(&stem);
                }
                *file.borrow_mut() = Some(path);
            });
        });
    }

    // Post.
    {
        let ctx2 = ctx.clone();
        let (file, caption, who, comments, duet, stitch, status, bar, fallback, busy, pick) = (
            file.clone(),
            caption.clone(),
            who.clone(),
            comments.clone(),
            duet.clone(),
            stitch.clone(),
            status.downgrade(),
            bar.downgrade(),
            fallback.downgrade(),
            busy.clone(),
            pick.clone(),
        );
        let root_w = root.downgrade();
        post_btn.connect_clicked(move |btn| {
            let Some(path) = file.borrow().clone() else { return };
            if busy.replace(true) {
                return;
            }
            let b = caption.buffer();
            let text = b.text(&b.start_iter(), &b.end_iter(), false).to_string();
            if text.chars().count() > 4000 {
                ctx2.toast("Captions can be up to 4000 characters");
                busy.set(false);
                return;
            }
            let post = Post {
                path,
                caption: text,
                visibility: Visibility::ALL[(who.selected() as usize).min(2)],
                comments: comments.is_active(),
                duet: duet.is_active(),
                stitch: stitch.is_active(),
            };
            btn.set_sensitive(false);
            btn.set_label("Posting…");
            pick.set_sensitive(false);
            for w in [caption.upcast_ref::<gtk::Widget>(), who.upcast_ref(), comments.upcast_ref(), duet.upcast_ref(), stitch.upcast_ref()] {
                w.set_sensitive(false);
            }
            if let Some(f) = fallback.upgrade() {
                f.set_visible(false);
            }
            let (ctx, status, bar, fallback, busy, btn, pick, caption, root_w) =
                (ctx2.clone(), status.clone(), bar.clone(), fallback.clone(), busy.clone(), btn.clone(), pick.clone(), caption.clone(), root_w.clone());
            let (who, comments, duet, stitch) = (who.clone(), comments.clone(), duet.clone(), stitch.clone());
            glib::spawn_future_local(async move {
                let progress = {
                    let (status, bar) = (status.clone(), bar.clone());
                    move |text: &str, frac: Option<f64>| {
                        if let Some(s) = status.upgrade() {
                            s.set_visible(true);
                            s.remove_css_class("error");
                            s.set_text(text);
                        }
                        if let Some(b) = bar.upgrade() {
                            match frac {
                                Some(f) => {
                                    b.set_visible(true);
                                    b.set_fraction(f);
                                }
                                None => {
                                    b.set_visible(true);
                                    b.pulse();
                                }
                            }
                        }
                    }
                };
                let result = publish(&ctx, &post, &progress).await;
                busy.set(false);
                match result {
                    Ok(()) => {
                        ctx.toast("Posted");
                        // Leave the screen if it's still the one showing.
                        if let Some(r) = root_w.upgrade() {
                            if r.is_mapped() {
                                ctx.pop();
                            }
                        }
                    }
                    Err(e) => {
                        if let Some(s) = status.upgrade() {
                            s.set_text(&if e.posted_maybe {
                                format!("{}\nIt may have been posted anyway — check your profile before trying again.", e.msg)
                            } else {
                                format!("Couldn't post: {}", e.msg)
                            });
                            s.add_css_class("error");
                        }
                        if let Some(b) = bar.upgrade() {
                            b.set_visible(false);
                        }
                        if let Some(f) = fallback.upgrade() {
                            f.set_visible(true);
                        }
                        if !e.posted_maybe {
                            btn.set_label("Try again");
                            btn.set_sensitive(true);
                        } else {
                            btn.set_label("Post");
                        }
                        pick.set_sensitive(true);
                        for w in [caption.upcast_ref::<gtk::Widget>(), who.upcast_ref(), comments.upcast_ref(), duet.upcast_ref(), stitch.upcast_ref()] {
                            w.set_sensitive(true);
                        }
                        ctx.toast(if e.posted_maybe { "Posting status unknown" } else { "Couldn't post" });
                    }
                }
            });
        });
    }

    {
        let ctx = ctx.clone();
        fallback.connect_clicked(move |_| ctx.bridge.show(Some(URL)));
    }

    // Stop the preview when leaving.
    {
        let preview = preview.downgrade();
        root.connect_unmap(move |_| {
            if let Some(p) = preview.upgrade() {
                if let Some(m) = p.media_stream() {
                    m.pause();
                }
            }
        });
    }

    ctx.push("Post video", &root);
}
