//! Centred column: 9:16 for ordinary screens, wider for the active feed video.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use adw::prelude::*;

/// Baseline width/height ratio for ordinary screens and portrait videos.
const BASE_ASPECT: f64 = 9.0 / 16.0;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct PhoneFrame {
        pub child: std::cell::RefCell<Option<gtk::Widget>>,
        pub aspect: std::cell::Cell<f64>,
        pub target_aspect: std::cell::Cell<f64>,
        pub animation: std::cell::RefCell<Option<adw::TimedAnimation>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PhoneFrame {
        const NAME: &'static str = "TtuPhoneFrame";
        type Type = super::PhoneFrame;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for PhoneFrame {
        fn dispose(&self) {
            if let Some(a) = self.animation.borrow_mut().take() {
                a.pause();
            }
            if let Some(c) = self.child.borrow_mut().take() {
                c.unparent();
            }
        }
    }

    impl WidgetImpl for PhoneFrame {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            match self.child.borrow().as_ref() {
                Some(c) => {
                    let (min, nat, _, _) = c.measure(orientation, for_size);
                    (min, nat, -1, -1)
                }
                None => (0, 0, -1, -1),
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let Some(c) = self.child.borrow().clone() else { return };
            let (min_w, _, _, _) = c.measure(gtk::Orientation::Horizontal, -1);
            let aspect = self.aspect.get().max(BASE_ASPECT);
            let w = ((height as f64 * aspect).round() as i32).max(min_w).min(width);
            let x = (width - w) / 2;
            let t = gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(x as f32, 0.0));
            c.allocate(w, height, -1, Some(t));
        }
    }
}

glib::wrapper! {
    pub struct PhoneFrame(ObjectSubclass<imp::PhoneFrame>) @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl PhoneFrame {
    pub fn set_media_aspect(&self, aspect: f64) {
        let aspect = if aspect.is_finite() { aspect.max(BASE_ASPECT) } else { BASE_ASPECT };
        let imp = self.imp();
        if (imp.target_aspect.replace(aspect) - aspect).abs() < 0.001 {
            return;
        }
        if let Some(a) = imp.animation.borrow_mut().take() {
            a.pause();
        }
        let weak = self.downgrade();
        let target = adw::CallbackAnimationTarget::new(move |value| {
            if let Some(frame) = weak.upgrade() {
                frame.imp().aspect.set(value);
                frame.queue_allocate();
            }
        });
        let animation = adw::TimedAnimation::new(self, imp.aspect.get().max(BASE_ASPECT), aspect, 180, target);
        animation.set_easing(adw::Easing::EaseOutCubic);
        animation.play();
        *imp.animation.borrow_mut() = Some(animation);
    }

    pub fn new(child: &impl IsA<gtk::Widget>) -> PhoneFrame {
        let f: PhoneFrame = glib::Object::new();
        child.set_parent(&f);
        *f.imp().child.borrow_mut() = Some(child.clone().upcast());
        f.set_overflow(gtk::Overflow::Hidden);
        f
    }
}
