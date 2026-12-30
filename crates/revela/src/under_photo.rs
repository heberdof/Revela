//! The line under the photo: the tip at the left and what is said of the photo at the right, on one row while both fit, and
//! else the second under the first. It is chosen when the line is measured, so nothing is moved between containers.

use gtk::{glib, prelude::*, subclass::prelude::*};
use gtk4 as gtk;

/// Between the two (our own design).
pub const GAP: i32 = 12;

pub fn new(tip: &impl IsA<gtk::Widget>, photo: &impl IsA<gtk::Widget>) -> gtk::Box {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    line.append(tip);
    line.append(photo);
    line.set_layout_manager(Some(glib::Object::new::<TipAndPhoto>()));
    line
}

glib::wrapper! {
    pub struct TipAndPhoto(ObjectSubclass<TipAndPhotoOf>) @extends gtk::LayoutManager;
}

#[derive(Default)]
pub struct TipAndPhotoOf;

#[glib::object_subclass]
impl ObjectSubclass for TipAndPhotoOf {
    const NAME: &'static str = "RevelaTipAndPhoto";
    type Type = TipAndPhoto;
    type ParentType = gtk::LayoutManager;
}

impl ObjectImpl for TipAndPhotoOf {}

impl LayoutManagerImpl for TipAndPhotoOf {
    fn request_mode(&self, _line: &gtk::Widget) -> gtk::SizeRequestMode {
        gtk::SizeRequestMode::HeightForWidth
    }

    fn measure(&self, line: &gtk::Widget, of: gtk::Orientation, width: i32) -> (i32, i32, i32, i32) {
        let (tip, photo) = parts(line);
        if of == gtk::Orientation::Horizontal {
            let (tip, photo) = (wide(&tip), wide(&photo));
            return (tip.0.max(photo.0), tip.1 + GAP + photo.1, -1, -1);
        }
        let height = match beside(&tip, &photo, width) {
            Some(left) => tall(&tip, left).max(tall(&photo, -1)),
            None => tall(&tip, width) + tall(&photo, width),
        };
        (height, height, -1, -1)
    }

    fn allocate(&self, line: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
        let (tip, photo) = parts(line);
        let put = |w: &gtk::Widget, x: i32, y: i32, wide: i32, tall: i32| {
            w.size_allocate(&gtk::Allocation::new(x, y, wide, tall), -1)
        };
        match beside(&tip, &photo, width) {
            Some(left) => {
                put(&tip, 0, 0, left, height);
                put(&photo, left + GAP, 0, width - left - GAP, height);
            }
            None => {
                let first = tall(&tip, width);
                put(&tip, 0, 0, width, first);
                put(&photo, 0, first, width, height - first);
            }
        }
    }
}

fn parts(line: &gtk::Widget) -> (gtk::Widget, gtk::Widget) {
    let tip = line.first_child().expect("the tip");
    let photo = tip.next_sibling().expect("what is said of the photo");
    (tip, photo)
}

/// What is left for the tip with the other whole at its side, when both fit; with no width given they do.
fn beside(tip: &gtk::Widget, photo: &gtk::Widget, width: i32) -> Option<i32> {
    let (tip, photo) = (wide(tip).1, wide(photo).1);
    let left = if width < 0 { tip } else { width - GAP - photo };
    (left >= tip).then_some(left)
}

fn wide(w: &gtk::Widget) -> (i32, i32) {
    let (least, natural, ..) = w.measure(gtk::Orientation::Horizontal, -1);
    (least, natural)
}

fn tall(w: &gtk::Widget, width: i32) -> i32 {
    w.measure(gtk::Orientation::Vertical, width).1
}
