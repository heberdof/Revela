//! The Simple mode of Revelar: the photo nearly the whole window, and under it the families of looks as
//! words, the four looks of the open family with the Intensity above them, then Auto and four bars. It is
//! another dress for the same edits, history and photo as the Pro mode: this file only holds the widgets
//! and the remembered choice of mode; the window wires them to the edits.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

use gtk::prelude::*;
use gtk4 as gtk;
use serde::{Deserialize, Serialize};

use crate::i18n::gettext;
use crate::library;
use crate::looks_strip;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Simple,
    Pro,
}

/// What Revela remembers of the mode: the last one in use.
#[derive(Serialize, Deserialize)]
struct Config {
    simple: bool,
}

/// The mode the person left the program in: Pro when nothing was said, or the file is broken.
pub fn load_mode(file: &Path) -> Mode {
    match std::fs::read_to_string(file)
        .ok()
        .and_then(|t| toml::from_str::<Config>(&t).ok())
    {
        Some(Config { simple: true }) => Mode::Simple,
        _ => Mode::Pro,
    }
}

pub fn save_mode(file: &Path, mode: Mode) -> std::io::Result<()> {
    library::write_whole(
        file,
        toml::to_string(&Config {
            simple: mode == Mode::Simple,
        })
        .expect("a flag serialises")
        .as_bytes(),
    )
}

/// A look's picture, in logical pixels: our own design, big enough to judge a look, four of them in a
/// row on the narrowest window (1134 px) with room to spare.
const LOOK_WIDTH: i32 = 112;
const LOOK_HEIGHT: i32 = 84;

pub struct SimpleBar {
    pub root: gtk::Box,
    /// The Intensity's row, above the looks of the open family; the window puts the bar in it.
    pub intensity: gtk::Box,
    /// The four bars, side by side; the window puts them in.
    /// Two by two, so that they wrap as pairs.
    pub bars: [gtk::Box; 2],
    pub auto: gtk::Button,
    /// The Intensity and the looks of the open family; hidden while no family is open.
    tray: gtk::Box,
    family_stack: gtk::Stack,
    families: Rc<Vec<(String, gtk::ToggleButton)>>,
    looks: Rc<Vec<(String, gtk::ToggleButton, gtk::Picture)>>,
    /// True while the code sets what is shown, so it does not count as the person's choice.
    quiet: Rc<Cell<bool>>,
}

/// So many side by side, and on another line what a large text leaves no room for.
fn in_lines(most: u32, gap: u32) -> gtk::FlowBox {
    gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .column_spacing(gap)
        .row_spacing(6)
        .max_children_per_line(most)
        .build()
}

impl SimpleBar {
    /// `chose` gets the look clicked, or `None` when the look chosen is clicked again.
    pub fn new(chose: impl Fn(Option<String>) + 'static) -> SimpleBar {
        let quiet = Rc::new(Cell::new(false));
        let chose = Rc::new(chose);
        let family_stack = gtk::Stack::new();
        let mut looks = Vec::new();
        let mut families = Vec::new();
        for (family, family_name) in revela_ajustes::FAMILIES {
            let in_family: Vec<_> = revela_ajustes::looks()
                .iter()
                .filter(|l| l.family == family)
                .collect();
            if in_family.is_empty() {
                continue;
            }
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("looks");
            row.set_halign(gtk::Align::Center);
            for l in in_family {
                let name = gettext(&l.name);
                let picture = gtk::Picture::new();
                picture.set_size_request(LOOK_WIDTH, LOOK_HEIGHT);
                picture.set_content_fit(gtk::ContentFit::Cover);
                let label = gtk::Label::new(Some(&name));
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.set_max_width_chars(14);
                let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
                inner.append(&picture);
                inner.append(&label);
                let button = gtk::ToggleButton::new();
                button.set_child(Some(&inner));
                button.add_css_class("look");
                button.update_property(&[gtk::accessible::Property::Label(&name)]);
                row.append(&button);
                looks.push((l.id.clone(), button, picture));
            }
            family_stack.add_named(&row, Some(family));
            let button = gtk::ToggleButton::with_label(&gettext(family_name));
            button.add_css_class("familia-simples");
            families.push((family.to_owned(), button));
        }
        let (families, looks) = (Rc::new(families), Rc::new(looks));

        let intensity = gtk::Box::new(gtk::Orientation::Vertical, 0);
        intensity.set_halign(gtk::Align::Center);
        intensity.set_width_request(360);
        let tray = gtk::Box::new(gtk::Orientation::Vertical, 4);
        tray.add_css_class("bandeja-looks");
        tray.append(&intensity);
        tray.append(&family_stack);
        tray.set_visible(false);

        // one family open at a time; clicking the open one closes it
        let names = in_lines(7, 2);
        names.set_halign(gtk::Align::Center);
        for (family, button) in families.iter() {
            names.append(
                &gtk::FlowBoxChild::builder()
                    .child(button)
                    .focusable(false)
                    .build(),
            );
            let (family, all, tray, stack, quiet) = (
                family.clone(),
                families.clone(),
                tray.clone(),
                family_stack.clone(),
                quiet.clone(),
            );
            button.connect_toggled(move |b| {
                if quiet.get() {
                    return;
                }
                if b.is_active() {
                    quiet.set(true);
                    for (_, other) in all.iter().filter(|(_, o)| o != b) {
                        other.set_active(false);
                    }
                    quiet.set(false);
                    stack.set_visible_child_name(&family);
                }
                tray.set_visible(b.is_active());
            });
        }
        // a look is on or off: the one chosen, clicked again, takes the look off
        for (id, button, _) in looks.iter() {
            let (id, all, quiet, chose) = (id.clone(), looks.clone(), quiet.clone(), chose.clone());
            button.connect_toggled(move |b| {
                if quiet.get() {
                    return;
                }
                if b.is_active() {
                    quiet.set(true);
                    for (_, other, _) in all.iter().filter(|(_, o, _)| o != b) {
                        other.set_active(false);
                    }
                    quiet.set(false);
                }
                chose(b.is_active().then(|| id.clone()));
            });
        }

        let auto = gtk::Button::with_label(&gettext("Auto"));
        auto.set_tooltip_text(Some(&gettext("Ajusta a luz e a cor pela foto (A)")));
        auto.set_valign(gtk::Align::Center);
        auto.add_css_class("auto-simples");
        let bars = [(); 2].map(|_| gtk::Box::builder().spacing(16).homogeneous(true).build());
        let pairs = in_lines(2, 16);
        pairs.set_homogeneous(true);
        pairs.set_hexpand(true);
        pairs.set_valign(gtk::Align::Center);
        for pair in &bars {
            pairs.append(&gtk::FlowBoxChild::builder().child(pair).focusable(false).build());
        }
        let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        bottom.append(&auto);
        bottom.append(&pairs);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("simples");
        root.append(&tray);
        root.append(&names);
        root.append(&bottom);
        root.set_visible(false);
        SimpleBar {
            root,
            intensity,
            bars,
            auto,
            tray,
            family_stack,
            families,
            looks,
            quiet,
        }
    }

    /// Shows the look the edits have, without counting it as the person's choice.
    pub fn select(&self, id: Option<&str>) {
        self.quiet.set(true);
        for (i, button, _) in self.looks.iter() {
            button.set_active(Some(i.as_str()) == id);
        }
        self.quiet.set(false);
    }

    /// The pictures of the looks, matched by id to `ids` (as `LooksStrip::ids` gives them).
    pub fn set_pictures(&self, ids: &[Option<String>], pictures: &[revela_render::Thumbnail]) {
        for (id, t) in ids.iter().zip(pictures) {
            if let Some((_, _, picture)) = self.looks.iter().find(|(i, _, _)| Some(i) == id.as_ref()) {
                picture.set_paintable(Some(&looks_strip::texture(t)));
            }
        }
    }

    /// L: the focus to the open family, or to the first.
    pub fn focus(&self) {
        let open = self.families.iter().find(|(f, _)| {
            self.tray.is_visible() && self.family_stack.visible_child_name().as_deref() == Some(f.as_str())
        });
        if let Some((_, b)) = open.or(self.families.first()) {
            b.grab_focus();
        }
    }

    /// What the person does with a click, for the proofs of the window.
    #[cfg(test)]
    pub fn open_family(&self, family: &str) {
        self.families
            .iter()
            .find(|(f, _)| f == family)
            .expect("a family")
            .1
            .set_active(true);
    }

    #[cfg(test)]
    pub fn click_look(&self, id: &str) {
        self.looks
            .iter()
            .find(|(i, _, _)| i == id)
            .expect("a look")
            .1
            .set_active(true);
    }

    /// Whether the looks of a family are shown.
    #[cfg(test)]
    pub fn looks_shown(&self) -> bool {
        self.tray.is_visible()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_is_remembered_and_the_first_time_is_pro() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("revela").join("modo.toml");
        assert_eq!(load_mode(&file), Mode::Pro, "Pro until the person says otherwise");
        save_mode(&file, Mode::Simple).unwrap();
        assert_eq!(load_mode(&file), Mode::Simple);
        save_mode(&file, Mode::Pro).unwrap();
        assert_eq!(load_mode(&file), Mode::Pro);
        std::fs::write(&file, "not toml at all [").unwrap();
        assert_eq!(load_mode(&file), Mode::Pro, "a broken file is no choice");
    }
}
