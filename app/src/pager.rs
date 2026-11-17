//! Vertical snap pager: phone-style full-page swiping with mouse drag, wheel,
//! touchpad and programmatic navigation. Only the current page and its
//! neighbours exist as widgets; pages are created on demand by a factory.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

type PageFactory = Rc<dyn Fn(i32) -> gtk::Widget>;
type PageCallback = Rc<dyn Fn(i32)>;
type ResizeCallback = Rc<dyn Fn(i32, i32)>;

use adw::prelude::*;
use gtk::glib;
use gtk::subclass::prelude::*;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Pager {
        pub pages: RefCell<BTreeMap<i32, gtk::Widget>>,
        pub current: Cell<i32>,
        pub count: Cell<i32>,
        /// Pixel offset of the page strip; negative = moving to the next page.
        pub offset: Cell<f64>,
        pub anim: RefCell<Option<adw::TimedAnimation>>,
        pub animating: Cell<bool>,
        pub factory: RefCell<Option<PageFactory>>,
        pub on_change: RefCell<Option<PageCallback>>,
        pub on_remove: RefCell<Option<PageCallback>>,
        pub on_resize: RefCell<Option<ResizeCallback>>,
        pub last_size: Cell<(i32, i32)>,
        pub wheel_acc: Cell<f64>,
        pub wheel_lock: Cell<bool>,
        pub drag_claimed: Cell<bool>,
        pub drag_start_time: Cell<i64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Pager {
        const NAME: &'static str = "TtuPager";
        type Type = super::Pager;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Pager {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_overflow(gtk::Overflow::Hidden);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.setup_input();
        }

        fn dispose(&self) {
            let animation = self.anim.borrow_mut().take();
            if let Some(animation) = animation {
                animation.pause();
            }
            let pages = std::mem::take(&mut *self.pages.borrow_mut());
            for (_, w) in pages {
                w.unparent();
            }
        }
    }

    impl WidgetImpl for Pager {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32, ) -> (i32, i32, i32, i32) {
            // Children never dictate our size; still measure them so GTK is happy.
            for w in self.pages.borrow().values() {
                let _ = w.measure(orientation, for_size);
            }
            (0, 0, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let cur = self.current.get();
            let off = self.offset.get();
            for (i, w) in self.pages.borrow().iter() {
                let y = (*i - cur) as f64 * height as f64 + off;
                let t = gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(0.0, y as f32));
                w.allocate(width, height, -1, Some(t));
            }
            if self.last_size.replace((width, height)) != (width, height) {
                let callback = self.on_resize.borrow().clone();
                if let Some(cb) = callback {
                    cb(width, height);
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct Pager(ObjectSubclass<imp::Pager>) @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for Pager {
    fn default() -> Self {
        Self::new()
    }
}

impl Pager {
    pub fn new() -> Pager {
        glib::Object::new()
    }

    pub fn set_factory(&self, f: impl Fn(i32) -> gtk::Widget + 'static) {
        *self.imp().factory.borrow_mut() = Some(Rc::new(f));
    }

    /// Called after the current page changed (also for the initial page).
    pub fn connect_changed(&self, f: impl Fn(i32) + 'static) {
        *self.imp().on_change.borrow_mut() = Some(Rc::new(f));
    }

    /// Called when a page widget is dropped because it scrolled out of range.
    pub fn connect_removed(&self, f: impl Fn(i32) + 'static) {
        *self.imp().on_remove.borrow_mut() = Some(Rc::new(f));
    }

    pub fn connect_resized(&self, f: impl Fn(i32, i32) + 'static) {
        *self.imp().on_resize.borrow_mut() = Some(Rc::new(f));
    }

    pub fn current(&self) -> i32 {
        self.imp().current.get()
    }

    pub fn count(&self) -> i32 {
        self.imp().count.get()
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width(), self.height())
    }

    /// Set the number of pages. Existing pages are kept.
    pub fn set_count(&self, count: i32) {
        let imp = self.imp();
        let old_count = imp.count.get();
        let was_empty = old_count == 0;
        let count = count.max(0);
        let old_current = imp.current.get();
        imp.count.set(count);
        imp.current.set(old_current.clamp(0, (count - 1).max(0)));
        if count < old_count {
            self.cancel_anim();
            imp.offset.set(0.0);
        }
        self.sync_pages();
        if (was_empty && count > 0) || old_current != imp.current.get() {
            self.notify_changed();
        }
    }

    /// Drop every page and start over at `index`.
    pub fn reset(&self, count: i32, index: i32) {
        let imp = self.imp();
        let count = count.max(0);
        self.cancel_anim();
        imp.wheel_acc.set(0.0);
        imp.wheel_lock.set(false);
        imp.drag_claimed.set(false);
        let old: Vec<i32> = imp.pages.borrow().keys().copied().collect();
        for i in old {
            self.remove_page(i);
        }
        imp.count.set(count);
        imp.current.set(index.clamp(0, (count - 1).max(0)));
        imp.offset.set(0.0);
        self.sync_pages();
        if count > 0 {
            self.notify_changed();
        }
    }

    fn notify_changed(&self) {
        let cur = self.current();
        let callback = self.imp().on_change.borrow().clone();
        if let Some(cb) = callback {
            cb(cur);
        }
    }

    fn remove_page(&self, i: i32) {
        let w = self.imp().pages.borrow_mut().remove(&i);
        if let Some(w) = w {
            let callback = self.imp().on_remove.borrow().clone();
            if let Some(cb) = callback {
                cb(i);
            }
            w.unparent();
        }
    }

    fn sync_pages(&self) {
        let imp = self.imp();
        let cur = imp.current.get();
        let count = imp.count.get();
        let stale: Vec<i32> = imp
            .pages
            .borrow()
            .keys()
            .copied()
            .filter(|i| (*i - cur).abs() > 1 || *i >= count)
            .collect();
        for i in stale {
            self.remove_page(i);
        }
        for i in (cur - 1).max(0)..=(cur + 1).min(count - 1) {
            if imp.pages.borrow().contains_key(&i) {
                continue;
            }
            let factory = imp.factory.borrow().clone();
            let w = factory.map(|f| f(i));
            if let Some(w) = w {
                w.set_parent(self);
                imp.pages.borrow_mut().insert(i, w);
            }
        }
        self.queue_allocate();
    }

    fn cancel_anim(&self) {
        let imp = self.imp();
        let animation = imp.anim.borrow_mut().take();
        if let Some(a) = animation {
            a.pause();
        }
        imp.animating.set(false);
    }

    fn set_offset(&self, off: f64) {
        self.imp().offset.set(off);
        self.queue_allocate();
    }

    /// Animate to `current + dir` (dir in -1, 0, 1); 0 snaps back.
    fn settle(&self, dir: i32, duration_ms: u32) {
        let imp = self.imp();
        let h = self.height().max(1) as f64;
        let cur = imp.current.get();
        let dir = if cur + dir < 0 || cur + dir >= imp.count.get() { 0 } else { dir };
        let from = imp.offset.get();
        let to = -(dir as f64) * h;
        self.cancel_anim();
        if (from - to).abs() < 0.5 {
            self.finish(dir);
            return;
        }
        let this = self.downgrade();
        let target = adw::CallbackAnimationTarget::new(move |v| {
            if let Some(p) = this.upgrade() {
                p.set_offset(v);
            }
        });
        let anim = adw::TimedAnimation::new(self, from, to, duration_ms, target);
        anim.set_easing(adw::Easing::EaseOutCubic);
        let this = self.downgrade();
        anim.connect_done(move |_| {
            if let Some(p) = this.upgrade() {
                p.imp().animating.set(false);
                p.finish(dir);
            }
        });
        imp.animating.set(true);
        *imp.anim.borrow_mut() = Some(anim.clone());
        anim.play();
    }

    fn finish(&self, dir: i32) {
        let imp = self.imp();
        imp.offset.set(0.0);
        if dir != 0 {
            imp.current.set(imp.current.get() + dir);
            self.sync_pages();
            self.notify_changed();
        } else {
            self.queue_allocate();
        }
    }

    pub fn next(&self) {
        self.step(1);
    }

    pub fn prev(&self) {
        self.step(-1);
    }

    fn step(&self, dir: i32) {
        let imp = self.imp();
        if imp.animating.get() {
            return;
        }
        let cur = imp.current.get();
        if cur + dir < 0 || cur + dir >= imp.count.get() {
            // Rubber-band bump at the ends.
            imp.offset.set(-(dir as f64) * 36.0);
            self.settle(0, 220);
            return;
        }
        self.settle(dir, 280);
    }

    fn setup_input(&self) {
        // --- click-drag swiping ---
        let drag = gtk::GestureDrag::new();
        drag.set_button(gtk::gdk::BUTTON_PRIMARY);
        let this = self.downgrade();
        drag.connect_drag_begin(move |_, _, _| {
            if let Some(p) = this.upgrade() {
                p.imp().drag_claimed.set(false);
                p.imp().drag_start_time.set(glib::monotonic_time());
            }
        });
        let this = self.downgrade();
        drag.connect_drag_update(move |g, _, dy| {
            let Some(p) = this.upgrade() else { return };
            let imp = p.imp();
            if !imp.drag_claimed.get() {
                if dy.abs() < 10.0 || imp.animating.get() {
                    return;
                }
                imp.drag_claimed.set(true);
                g.set_state(gtk::EventSequenceState::Claimed);
            }
            let cur = imp.current.get();
            let at_edge = (dy > 0.0 && cur == 0) || (dy < 0.0 && cur >= imp.count.get() - 1);
            p.set_offset(if at_edge { dy * 0.25 } else { dy });
        });
        let this = self.downgrade();
        drag.connect_drag_end(move |_, _, dy| {
            let Some(p) = this.upgrade() else { return };
            let imp = p.imp();
            if !imp.drag_claimed.replace(false) {
                return;
            }
            let h = p.height().max(1) as f64;
            let dt = (glib::monotonic_time() - imp.drag_start_time.get()).max(1) as f64 / 1e6;
            let velocity = dy / dt; // px/s
            let flick = velocity.abs() > 700.0 && dy.abs() > 30.0;
            let dir = if dy.abs() > h * 0.22 || flick { if dy < 0.0 { 1 } else { -1 } } else { 0 };
            p.settle(dir, 240);
        });
        self.add_controller(drag);

        // --- wheel / touchpad ---
        let scroll = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::KINETIC,
        );
        let this = self.downgrade();
        scroll.connect_scroll(move |c, _, dy| {
            let Some(p) = this.upgrade() else { return glib::Propagation::Proceed };
            let imp = p.imp();
            let smooth = c.unit() == gtk::gdk::ScrollUnit::Surface;
            if smooth {
                // Touchpad: one page per gesture, re-armed on scroll-end.
                if imp.wheel_lock.get() {
                    return glib::Propagation::Stop;
                }
                let acc = imp.wheel_acc.get() + dy;
                imp.wheel_acc.set(acc);
                if acc.abs() > 60.0 {
                    imp.wheel_acc.set(0.0);
                    imp.wheel_lock.set(true);
                    p.step(if acc > 0.0 { 1 } else { -1 });
                }
            } else if dy != 0.0 {
                p.step(if dy > 0.0 { 1 } else { -1 });
            }
            glib::Propagation::Stop
        });
        let this = self.downgrade();
        scroll.connect_scroll_end(move |_| {
            if let Some(p) = this.upgrade() {
                p.imp().wheel_acc.set(0.0);
                p.imp().wheel_lock.set(false);
            }
        });
        let this = self.downgrade();
        scroll.connect_scroll_begin(move |_| {
            if let Some(p) = this.upgrade() {
                p.imp().wheel_acc.set(0.0);
                p.imp().wheel_lock.set(false);
            }
        });
        self.add_controller(scroll);
    }
}
