//! Three-column thumbnail grid of posts (profiles, search, discover).
//! Tapping a thumbnail opens a swipeable feed starting at that post.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::glib;

use crate::ctx::Ctx;
use crate::feed::{self, Loader};
use crate::icons;
use crate::images;
use crate::model::{compact, Item};

struct Inner {
    ctx: Rc<Ctx>,
    title: String,
    root: gtk::Box,
    flow: gtk::FlowBox,
    spinner: adw::Spinner,
    status: gtk::Label,
    items: RefCell<Vec<Item>>,
    loader: RefCell<Option<Loader>>,
    loading: Cell<bool>,
    exhausted: Cell<bool>,
    generation: Cell<u64>,
    empty_text: RefCell<String>,
}

#[derive(Clone)]
pub struct VideoGrid(Rc<Inner>);

impl VideoGrid {
    /// `title` names the feed page opened when a thumbnail is tapped.
    pub fn new(ctx: &Rc<Ctx>, title: &str) -> VideoGrid {
        let flow = gtk::FlowBox::new();
        flow.set_homogeneous(true);
        flow.set_min_children_per_line(3);
        flow.set_max_children_per_line(3);
        flow.set_selection_mode(gtk::SelectionMode::None);
        flow.set_row_spacing(2);
        flow.set_column_spacing(2);
        flow.set_valign(gtk::Align::Start);
        flow.add_css_class("ttu-grid");

        let spinner = adw::Spinner::new();
        spinner.set_size_request(28, 28);
        spinner.set_margin_top(18);
        spinner.set_margin_bottom(18);
        spinner.set_visible(false);
        let status = gtk::Label::new(None);
        status.add_css_class("ttu-status");
        status.set_wrap(true);
        status.set_justify(gtk::Justification::Center);
        status.set_margin_top(36);
        status.set_margin_bottom(36);
        status.set_margin_start(24);
        status.set_margin_end(24);
        status.set_visible(false);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&flow);
        root.append(&spinner);
        root.append(&status);

        let inner = Rc::new(Inner {
            ctx: ctx.clone(),
            title: title.to_string(),
            root,
            flow,
            spinner,
            status,
            items: RefCell::new(Vec::new()),
            loader: RefCell::new(None),
            loading: Cell::new(false),
            exhausted: Cell::new(false),
            generation: Cell::new(0),
            empty_text: RefCell::new("No videos yet".into()),
        });
        let w = Rc::downgrade(&inner);
        inner.flow.connect_child_activated(move |_, child| {
            let Some(i) = w.upgrade() else { return };
            let idx = child.index().max(0) as usize;
            let items = i.items.borrow().clone();
            if idx >= items.len() {
                return;
            }
            let loader = i.loader.borrow().clone();
            feed::push_feed(&i.ctx, &i.title, items, idx, loader);
        });
        let grid = VideoGrid(inner);
        crate::ctx::keep_alive(&grid.0.root, grid.clone());
        grid
    }

    fn weak(&self) -> Weak<Inner> {
        Rc::downgrade(&self.0)
    }

    /// The grid plus its loading/empty footer. Put it inside your own
    /// `gtk::ScrolledWindow` (see `attach_scroll`).
    pub fn widget(&self) -> &gtk::Box {
        &self.0.root
    }

    pub fn set_empty_text(&self, t: &str) {
        *self.0.empty_text.borrow_mut() = t.to_string();
    }

    pub fn len(&self) -> usize {
        self.0.items.borrow().len()
    }

    pub fn clear(&self) {
        let i = &self.0;
        i.items.borrow_mut().clear();
        i.flow.remove_all();
        i.generation.set(i.generation.get().wrapping_add(1));
        i.exhausted.set(false);
        i.loading.set(false);
        i.spinner.set_visible(false);
        i.status.set_visible(false);
    }

    /// Replace the contents with a fixed list (no pagination unless a loader
    /// is also set afterwards with `set_loader_keep`).
    pub fn set_items(&self, items: Vec<Item>) {
        self.clear();
        *self.0.loader.borrow_mut() = None;
        self.0.exhausted.set(true);
        self.append(items);
        self.update_status(None);
    }

    /// Install a batch loader (empty batch = end) and load the first page.
    pub fn set_loader(&self, loader: Loader) {
        self.clear();
        *self.0.loader.borrow_mut() = Some(loader);
        self.load_more();
    }

    pub fn append(&self, items: Vec<Item>) {
        let i = &self.0;
        for it in items {
            if i.items.borrow().iter().any(|x| x.id == it.id) {
                continue;
            }
            i.flow.append(&thumb(&it));
            i.items.borrow_mut().push(it);
        }
    }

    fn update_status(&self, error: Option<&str>) {
        let i = &self.0;
        let empty = i.items.borrow().is_empty();
        match error {
            Some(e) if empty => {
                i.status.set_text(e);
                i.status.set_visible(true);
            }
            _ if empty && !i.loading.get() => {
                i.status.set_text(&i.empty_text.borrow());
                i.status.set_visible(true);
            }
            _ => i.status.set_visible(false),
        }
    }

    pub fn load_more(&self) {
        let i = &self.0;
        if i.loading.get() || i.exhausted.get() {
            return;
        }
        let Some(loader) = i.loader.borrow().clone() else { return };
        i.loading.set(true);
        i.spinner.set_visible(true);
        i.status.set_visible(false);
        let w = self.weak();
        let generation = i.generation.get();
        glib::spawn_future_local(async move {
            let r = loader().await;
            let Some(inner) = w.upgrade() else { return };
            if inner.generation.get() != generation {
                return;
            }
            let g = VideoGrid(inner);
            g.0.loading.set(false);
            g.0.spinner.set_visible(false);
            match r {
                Ok(items) => {
                    if items.is_empty() {
                        g.0.exhausted.set(true);
                    }
                    g.append(items);
                    g.update_status(None);
                }
                Err(e) => {
                    g.0.exhausted.set(true);
                    g.update_status(Some(&e));
                }
            }
        });
    }

    /// Load the next page whenever `sw` is scrolled near its bottom.
    pub fn attach_scroll(&self, sw: &gtk::ScrolledWindow) {
        let w = self.weak();
        let adj = sw.vadjustment();
        adj.connect_value_changed(move |a| {
            if a.value() + a.page_size() >= a.upper() - 600.0 {
                if let Some(inner) = w.upgrade() {
                    VideoGrid(inner).load_more();
                }
            }
        });
    }
}

mod tile {
    use gtk::glib;
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;

    /// A 3:4 cell: as tall as 4/3 of whatever width it is given.
    #[derive(Default)]
    pub struct Tile {
        pub child: std::cell::RefCell<Option<gtk::Widget>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Tile {
        const NAME: &'static str = "TtuTile";
        type Type = super::Tile;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Tile {
        fn dispose(&self) {
            if let Some(c) = self.child.borrow_mut().take() {
                c.unparent();
            }
        }
    }

    impl WidgetImpl for Tile {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                (40, 120, -1, -1)
            } else {
                let w = if for_size > 0 { for_size } else { 120 };
                let h = w * 4 / 3;
                (h, h, -1, -1)
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            if let Some(c) = self.child.borrow().as_ref() {
                c.allocate(width, height, -1, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct Tile(ObjectSubclass<tile::Tile>) @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Tile {
    fn new(child: &impl IsA<gtk::Widget>) -> Tile {
        use gtk::subclass::prelude::*;
        let t: Tile = glib::Object::new();
        child.set_parent(&t);
        *t.imp().child.borrow_mut() = Some(child.clone().upcast());
        t.set_overflow(gtk::Overflow::Hidden);
        t
    }
}

fn thumb(item: &Item) -> gtk::Widget {
    let pic = gtk::Picture::new();
    pic.set_content_fit(gtk::ContentFit::Cover);
    pic.set_can_shrink(true);
    let cover = if item.is_photo() { item.photos[0].url.clone() } else { item.video.cover.clone() };
    images::into_picture(&pic, &cover, 480);

    let frame = Tile::new(&pic);
    frame.add_css_class("ttu-thumb");

    let ov = gtk::Overlay::new();
    ov.set_child(Some(&frame));
    let stat = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    stat.set_halign(gtk::Align::Start);
    stat.set_valign(gtk::Align::End);
    stat.set_margin_start(5);
    stat.set_margin_bottom(4);
    stat.set_can_target(false);
    let ic = icons::image("play", "#ffffff", 14);
    ic.add_css_class("ttu-shadow");
    stat.append(&ic);
    let l = gtk::Label::new(Some(&compact(item.stats.plays)));
    l.add_css_class("ttu-rail-count");
    stat.append(&l);
    ov.add_overlay(&stat);
    ov.upcast()
}
