//! The bar of the window: one row and, when the window is not as wide as that asks for, two. The second has what works on
//! the photo. Where each part goes is decided while the bar is laid out, from the width it is given: nothing listens to
//! the size of the window or of the text, and no button changes place in the tree, so the focus stays where it was. Tab
//! goes through each row as it is read.

use gtk::{glib, prelude::*, subclass::prelude::*};
use gtk4 as gtk;

/// Between two parts of the bar, and between the things in them: that of GTK's own header bar.
const GAP: i32 = 6;

/// The parts, in the order they are in one row.
struct Parts {
    /// Where the window is, and Open.
    start: gtk::Widget,
    /// The line before the tools, while they are in the same row.
    beside: gtk::Widget,
    tools: gtk::Widget,
    /// What is done to the photo, at the right.
    work: gtk::Widget,
    end: gtk::Widget,
    /// The line between the two rows.
    under: gtk::Widget,
}

impl Parts {
    fn of(bar: &gtk::Widget) -> Self {
        let mut next = bar.first_child();
        let mut part = || {
            let w = next.take().expect("the six parts of the bar");
            next = w.next_sibling();
            w
        };
        Parts {
            start: part(),
            beside: part(),
            tools: part(),
            work: part(),
            end: part(),
            under: part(),
        }
    }

    /// What one row asks for.
    fn in_one_row(&self) -> i32 {
        let tools = wide(&self.tools);
        let beside = if tools > 0 { wide(&self.beside) } else { 0 };
        beside + with_gaps([wide(&self.start), tools, wide(&self.work), wide(&self.end)])
    }

    /// What the wider of two asks for.
    fn in_two_rows(&self) -> i32 {
        with_gaps([wide(&self.start), wide(&self.end)]).max(with_gaps([wide(&self.tools), wide(&self.work)]))
    }
}

fn wide(w: &gtk::Widget) -> i32 {
    w.measure(gtk::Orientation::Horizontal, -1).1
}

fn tall(w: &gtk::Widget) -> i32 {
    w.measure(gtk::Orientation::Vertical, -1).1
}

/// The parts that have nothing in this view take no room.
fn with_gaps<const N: usize>(parts: [i32; N]) -> i32 {
    let there = parts.iter().filter(|w| **w > 0).count() as i32;
    parts.iter().sum::<i32>() + GAP * (there - 1).max(0)
}

fn in_a_row(widgets: &[&gtk::Widget]) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, GAP);
    widgets.iter().for_each(|w| row.append(*w));
    row
}

/// Fills `header` with the bar; the window's own buttons, laid out as `buttons` says, are at its ends.
pub fn fill(
    header: &gtk::HeaderBar,
    buttons: Option<&str>,
    start: &[&gtk::Widget],
    tools: &[&gtk::Widget],
    work: &[&gtk::Widget],
    end: &[&gtk::Widget],
) {
    let own = |side| {
        let own = gtk::WindowControls::new(side);
        own.set_decoration_layout(buttons);
        // GTK stretches them to the bar's height; centred, they keep the size of a control
        own.set_valign(gtk::Align::Center);
        own.bind_property("empty", &own, "visible")
            .invert_boolean()
            .sync_create()
            .build();
        own.upcast::<gtk::Widget>()
    };
    let (first, last) = (own(gtk::PackType::Start), own(gtk::PackType::End));
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bar.append(&in_a_row(&[&[&first], start].concat()));
    let beside = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    beside.add_css_class("grupo-barra");
    bar.append(&beside);
    bar.append(&in_a_row(tools));
    bar.append(&in_a_row(work));
    bar.append(&in_a_row(&[end, &[&last]].concat()));
    let under = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    under.add_css_class("linha-da-barra");
    bar.append(&under);
    bar.set_hexpand(true);
    bar.set_layout_manager(Some(glib::Object::new::<Rows>()));
    header.set_show_title_buttons(false);
    header.set_title_widget(Some(&bar));
}

glib::wrapper! {
    /// Lays the parts out in one row or in two.
    pub struct Rows(ObjectSubclass<RowsOf>) @extends gtk::LayoutManager;
}

#[derive(Default)]
pub struct RowsOf;

#[glib::object_subclass]
impl ObjectSubclass for RowsOf {
    const NAME: &'static str = "RevelaBarRows";
    type Type = Rows;
    type ParentType = gtk::LayoutManager;
}

impl ObjectImpl for RowsOf {}

impl LayoutManagerImpl for RowsOf {
    fn request_mode(&self, _bar: &gtk::Widget) -> gtk::SizeRequestMode {
        gtk::SizeRequestMode::HeightForWidth
    }

    fn measure(&self, bar: &gtk::Widget, of: gtk::Orientation, width: i32) -> (i32, i32, i32, i32) {
        measure(bar, of, width)
    }

    fn allocate(&self, bar: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
        allocate(bar, width, height);
    }
}

fn measure(bar: &gtk::Widget, of: gtk::Orientation, width: i32) -> (i32, i32, i32, i32) {
    let p = Parts::of(bar);
    if of == gtk::Orientation::Horizontal {
        return (p.in_two_rows().min(p.in_one_row()), p.in_one_row(), -1, -1);
    }
    let first = tall(&p.start).max(tall(&p.end));
    let second = tall(&p.tools).max(tall(&p.work));
    let height = if width < 0 || width >= p.in_one_row() {
        first.max(second)
    } else {
        first + tall(&p.under) + second
    };
    (height, height, -1, -1)
}

fn allocate(bar: &gtk::Widget, width: i32, height: i32) {
    let p = Parts::of(bar);
    let one = width >= p.in_one_row();
    let put = |w: &gtk::Widget, x: i32, y: i32, wide: i32, tall: i32| {
        w.size_allocate(&gtk::Allocation::new(x, y, wide, tall), -1)
    };
    let [start, tools, work, end] = [&p.start, &p.tools, &p.work, &p.end].map(wide);
    // the first row has its own height; the second, what is left
    let first = if one {
        height
    } else {
        tall(&p.start).max(tall(&p.end))
    };
    put(&p.start, 0, 0, start, first);
    put(&p.end, width - end, 0, end, first);
    p.beside.set_child_visible(one && tools > 0);
    p.under.set_child_visible(!one);
    if one {
        let beside = wide(&p.beside);
        if tools > 0 {
            put(&p.beside, start + GAP, 0, beside, height);
        }
        put(&p.tools, start + GAP + beside, 0, tools, height);
        put(&p.work, width - end - GAP - work, 0, work, height);
    } else {
        let line = tall(&p.under);
        put(&p.under, 0, first, width, line);
        put(&p.tools, 0, first + line, tools, height - first - line);
        put(&p.work, width - work, first + line, work, height - first - line);
    }
}
