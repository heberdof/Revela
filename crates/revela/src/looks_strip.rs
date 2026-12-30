//! The looks in the left column: "Nenhum", then each family's looks in a grid of two columns, each a
//! small picture of the photo itself with that look.

use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use gtk4 as gtk;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::i18n::gettext;

/// The thumbnails' long side, in logical pixels: our own design, the larger of the two places they are
/// shown (the Simple mode's strip, 112 wide); the column of the Pro mode shows them at [`COLUMN_EDGE`].
pub const EDGE: u32 = 112;

/// The long side of a picture in the column, in logical pixels: our own design, two side by side.
const COLUMN_EDGE: i32 = 84;

/// A thumbnail as a texture.
pub fn texture(t: &revela_render::Thumbnail) -> gdk::MemoryTexture {
    let bytes = glib::Bytes::from(&t.pixels[..]);
    gdk::MemoryTexture::new(
        t.width as i32,
        t.height as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        t.width as usize * 4,
    )
}

/// What the person's own presets, at the end of the column, ask of the window: each gets the index of the
/// preset in the list given to [`LooksStrip::set_presets`].
pub struct PresetActions {
    pub apply: Box<dyn Fn(usize)>,
    pub rename: Box<dyn Fn(usize)>,
    pub delete: Box<dyn Fn(usize)>,
}

pub struct LooksStrip {
    pub root: gtk::ScrolledWindow,
    /// "Minhas predefinições": the title and the grid of presets, hidden while there are none.
    mine: gtk::Box,
    mine_grid: gtk::Grid,
    mine_pictures: RefCell<Vec<gtk::Picture>>,
    mine_actions: Rc<PresetActions>,
    /// The menu of a preset (right button), and the preset it is open for.
    mine_menu: gtk::Popover,
    mine_target: Rc<Cell<usize>>,
    /// In the order shown: `None` first, then every look.
    items: Vec<(Option<String>, gtk::ToggleButton, gtk::Picture)>,
    /// True while the code sets the look shown, so it does not count as the person's choice.
    quiet: Rc<Cell<bool>>,
    /// True while the arrows move the choice, so the looks passed through make one step.
    browsing: Rc<Cell<bool>>,
    /// The grid's rows, each the indexes of `items` it holds, for ↑ and ↓.
    rows: Rc<Vec<Vec<usize>>>,
}

#[derive(Clone, Copy)]
enum Move {
    Back,
    Forward,
    Up,
    Down,
}

/// The item the arrow leads to from item `at`: ← and → go to the look before or after; ↑ and ↓ to the
/// same column in the row above or below (the last of a row that is shorter). Stops at the ends.
fn neighbour(rows: &[Vec<usize>], at: usize, to: Move) -> usize {
    let last = rows.iter().map(Vec::len).sum::<usize>().saturating_sub(1);
    let (row, col) = rows
        .iter()
        .enumerate()
        .find_map(|(r, items)| items.iter().position(|&i| i == at).map(|c| (r, c)))
        .unwrap_or((0, 0));
    match to {
        Move::Back => at.saturating_sub(1),
        Move::Forward => (at + 1).min(last),
        Move::Up | Move::Down => {
            let other = if matches!(to, Move::Up) {
                row.checked_sub(1)
            } else {
                Some(row + 1).filter(|r| *r < rows.len())
            };
            match other {
                Some(r) => rows[r][col.min(rows[r].len() - 1)],
                None => at,
            }
        }
    }
}

/// What a look does, in a few words under its name: written from the numbers of each look in
/// `looks.toml`.
fn about(id: Option<&str>) -> String {
    match id {
        None => gettext("a foto como está"),
        Some("classico-natural") => gettext("contraste leve"),
        Some("classico-retrato") => gettext("pele suave"),
        Some("classico-vivo") => gettext("cores fortes"),
        Some("classico-papel") => gettext("fosco e contido"),
        Some("quente-mel") => gettext("dourado suave"),
        Some("quente-verao") => gettext("sol quente"),
        Some("quente-barro") => gettext("quente e terroso"),
        Some("quente-feira") => gettext("cores alegres"),
        Some("frio-inverno") => gettext("azul e limpo"),
        Some("frio-mata") => gettext("verdes da mata"),
        Some("frio-bruma") => gettext("frio e apagado"),
        Some("frio-geada") => gettext("frio e nítido"),
        Some("desbotado-algodao") => gettext("claro e macio"),
        Some("desbotado-poeira") => gettext("quente e pálido"),
        Some("desbotado-fita-velha") => gettext("cor de fita gasta"),
        Some("desbotado-album") => gettext("rosado e pálido"),
        Some("cinema-estreia") => gettext("sombras azuis"),
        Some("cinema-tensao") => gettext("duro e esverdeado"),
        Some("cinema-epoca") => gettext("quente e contido"),
        Some("cinema-aco") => gettext("duro, quase sem cor"),
        Some("noite-madrugada") => gettext("azul e magenta"),
        Some("noite-letreiro") => gettext("luz de neon"),
        Some("noite-rua") => gettext("luz de poste"),
        Some("noite-esmeralda") => gettext("sombras verde-água"),
        Some("preto-e-branco-grafite") => gettext("cinza suave"),
        Some("preto-e-branco-carvao") => gettext("escuro e denso"),
        Some("preto-e-branco-ceu-escuro") => gettext("contraste forte"),
        Some("preto-e-branco-ambar") => gettext("aquecido"),
        Some(_) => String::new(),
    }
}

impl LooksStrip {
    /// `chose` gets the look picked by the person (`None`: no look), and whether it came from
    /// browsing with the arrows (ended by [`LooksStrip::on_leave`]) rather than a click.
    pub fn new(chose: impl Fn(Option<String>, bool) + 'static, presets: PresetActions) -> LooksStrip {
        let grid = gtk::Grid::builder()
            .row_spacing(4)
            .column_spacing(8)
            .column_homogeneous(true)
            .build();
        grid.add_css_class("looks");
        let mut items = Vec::new();
        let mut rows: Vec<Vec<usize>> = Vec::new();
        let mut add =
            |grid: &gtk::Grid, id: Option<String>, name: &str, about: &str, column: i32, row: i32| {
                let picture = gtk::Picture::new();
                picture.set_size_request(COLUMN_EDGE, COLUMN_EDGE * 3 / 4);
                picture.set_content_fit(gtk::ContentFit::Cover);
                let label = gtk::Label::new(Some(name));
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.set_max_width_chars(12);
                label.set_xalign(0.0);
                let what = gtk::Label::new(Some(about));
                what.add_css_class("sobre");
                what.set_ellipsize(gtk::pango::EllipsizeMode::End);
                what.set_max_width_chars(12);
                what.set_xalign(0.0);
                let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
                inner.append(&picture);
                inner.append(&label);
                inner.append(&what);
                let button = gtk::ToggleButton::new();
                button.set_child(Some(&inner));
                button.add_css_class("look");
                button.update_property(&[
                    gtk::accessible::Property::Label(name),
                    gtk::accessible::Property::Description(about),
                ]);
                if let Some((_, first, _)) = items.first() {
                    button.set_group(Some(first));
                }
                grid.attach(&button, column, row, 1, 1);
                items.push((id, button, picture));
            };
        add(&grid, None, &gettext("Nenhum"), &about(None), 0, 0);
        rows.push(vec![0]);
        // the next free row of the grid: the titles take rows of it that are no row of the looks
        let mut next = 1;
        let mut index = 1;
        for (family, family_name) in revela_ajustes::FAMILIES {
            let looks: Vec<_> = revela_ajustes::looks()
                .iter()
                .filter(|l| l.family == family)
                .collect();
            if looks.is_empty() {
                continue;
            }
            let title = gtk::Label::new(Some(&gettext(family_name)));
            title.add_css_class("familia");
            title.set_xalign(0.0);
            grid.attach(&title, 0, next, 2, 1);
            let count = looks.len() as i32;
            for (n, l) in looks.into_iter().enumerate() {
                let (column, row) = (n as i32 % 2, next + 1 + n as i32 / 2);
                if column == 0 {
                    rows.push(vec![]);
                }
                rows.last_mut().expect("a row").push(index);
                index += 1;
                add(
                    &grid,
                    Some(l.id.clone()),
                    &gettext(&l.name),
                    &about(Some(&l.id)),
                    column,
                    row,
                );
            }
            next += 1 + (count + 1) / 2;
        }
        items[0].1.set_active(true);
        let chose = Rc::new(chose);
        let quiet = Rc::new(Cell::new(false));
        let browsing = Rc::new(Cell::new(false));
        for (id, button, _) in &items {
            let (id, chose, quiet, browsing) = (id.clone(), chose.clone(), quiet.clone(), browsing.clone());
            button.connect_toggled(move |b| {
                // Only the button turned on counts.
                if b.is_active() && !quiet.get() {
                    chose(id.clone(), browsing.get());
                }
            });
        }
        let mine_grid = gtk::Grid::builder()
            .row_spacing(4)
            .column_spacing(8)
            .column_homogeneous(true)
            .build();
        mine_grid.add_css_class("looks");
        let mine = gtk::Box::new(gtk::Orientation::Vertical, 0);
        mine.append(&mine_grid);
        mine.set_visible(false);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.append(&grid);
        column.append(&mine);
        // the menu of a preset: pointed at the button the right click came from
        let mine_actions = Rc::new(presets);
        let mine_target = Rc::new(Cell::new(0));
        let mine_menu = gtk::Popover::new();
        mine_menu.set_parent(&mine);
        mine_menu.set_has_arrow(false);
        let entries = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for (text, run) in [(gettext("Renomear…"), 0), (gettext("Apagar…"), 1)] {
            let b = gtk::Button::with_label(&text);
            b.add_css_class("flat");
            let (menu, target, actions) = (mine_menu.clone(), mine_target.clone(), mine_actions.clone());
            b.connect_clicked(move |_| {
                menu.popdown();
                if run == 0 {
                    (actions.rename)(target.get())
                } else {
                    (actions.delete)(target.get())
                }
            });
            entries.append(&b);
        }
        mine_menu.set_child(Some(&entries));
        let root = gtk::ScrolledWindow::new();
        root.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        root.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        root.set_child(Some(&column));
        root.set_vexpand(true);
        root.add_css_class("faixa");
        let strip = LooksStrip {
            root,
            mine,
            mine_grid,
            mine_pictures: RefCell::new(Vec::new()),
            mine_actions,
            mine_menu,
            mine_target,
            items,
            quiet,
            browsing,
            rows: Rc::new(rows),
        };
        strip.arrows();
        strip
    }

    /// The person's presets by name, after the looks; the column shows none of it when there are none.
    /// shortcut: the arrows of the column walk the looks only; the presets are reached with Tab (Enter
    /// applies, F2 renames, Delete deletes), and the menu key is not wired.
    pub fn set_presets(&self, names: &[String]) {
        while let Some(child) = self.mine_grid.first_child() {
            self.mine_grid.remove(&child);
        }
        // the title inside the grid, two columns wide, as the families of looks have it: the grid then has
        // its two columns even with one preset, and the title takes the families' style
        let title = gtk::Label::new(Some(&gettext("Minhas predefinições")));
        title.add_css_class("familia");
        title.set_xalign(0.0);
        self.mine_grid.attach(&title, 0, 0, 2, 1);
        let mut pictures = Vec::new();
        for (n, name) in names.iter().enumerate() {
            let picture = gtk::Picture::new();
            picture.set_size_request(COLUMN_EDGE, COLUMN_EDGE * 3 / 4);
            picture.set_content_fit(gtk::ContentFit::Cover);
            let label = gtk::Label::new(Some(name));
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_max_width_chars(12);
            label.set_xalign(0.0);
            let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
            inner.append(&picture);
            inner.append(&label);
            let button = gtk::Button::new();
            button.set_child(Some(&inner));
            button.add_css_class("look");
            button.update_property(&[gtk::accessible::Property::Label(name)]);
            let actions = self.mine_actions.clone();
            button.connect_clicked(move |_| (actions.apply)(n));
            let click = gtk::GestureClick::new();
            click.set_button(gdk::BUTTON_SECONDARY);
            let (menu, target, button_w, parent) = (
                self.mine_menu.clone(),
                self.mine_target.clone(),
                button.clone(),
                self.mine.clone(),
            );
            click.connect_pressed(move |_, _, x, y| {
                target.set(n);
                // the point clicked, in the box the menu hangs from
                let at = button_w
                    .compute_point(&parent, &gtk::graphene::Point::new(x as f32, y as f32))
                    .map_or((0, 0), |p| (p.x() as i32, p.y() as i32));
                menu.set_pointing_to(Some(&gdk::Rectangle::new(at.0, at.1, 1, 1)));
                menu.popup();
            });
            button.add_controller(click);
            let keys = gtk::EventControllerKey::new();
            let actions = self.mine_actions.clone();
            keys.connect_key_pressed(move |_, key, _, _| match key {
                gdk::Key::F2 => {
                    (actions.rename)(n);
                    glib::Propagation::Stop
                }
                gdk::Key::Delete => {
                    (actions.delete)(n);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            });
            button.add_controller(keys);
            self.mine_grid
                .attach(&button, n as i32 % 2, 1 + n as i32 / 2, 1, 1);
            pictures.push(picture);
        }
        *self.mine_pictures.borrow_mut() = pictures;
        self.mine.set_visible(!names.is_empty());
    }

    /// The pictures of the presets, in the order of `set_presets`.
    pub fn set_preset_pictures(&self, pictures: Vec<revela_render::Thumbnail>) {
        for (picture, t) in self.mine_pictures.borrow().iter().zip(pictures) {
            picture.set_paintable(Some(&texture(&t)));
        }
    }

    /// How many presets the column shows.
    #[cfg(test)]
    pub fn preset_count(&self) -> usize {
        self.mine_pictures.borrow().len()
    }

    /// The arrows move through the looks while the column has the focus.
    fn arrows(&self) {
        let buttons: Vec<gtk::ToggleButton> = self.items.iter().map(|(_, b, _)| b.clone()).collect();
        let (browsing, rows) = (self.browsing.clone(), self.rows.clone());
        let keys = gtk::EventControllerKey::new();
        // first, so the scrolled window does not take ↑ and ↓ for its own scrolling
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(move |_, key, _, _| {
            let to = match key {
                gdk::Key::Left => Move::Back,
                gdk::Key::Right => Move::Forward,
                gdk::Key::Up => Move::Up,
                gdk::Key::Down => Move::Down,
                _ => return glib::Propagation::Proceed,
            };
            let at = buttons.iter().position(|b| b.is_active()).unwrap_or(0);
            let next = neighbour(&rows, at, to);
            browsing.set(true);
            buttons[next].set_active(true);
            browsing.set(false);
            buttons[next].grab_focus();
            glib::Propagation::Stop
        });
        self.root.add_controller(keys);
    }

    /// `left` runs when the focus leaves the strip: the end of browsing with the arrows.
    pub fn on_leave(&self, left: impl Fn() + 'static) {
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(move |_| left());
        self.root.add_controller(focus);
    }

    /// Shows the look the edits have, without counting it as the person's choice.
    pub fn select(&self, id: Option<&str>) {
        let found = self
            .items
            .iter()
            .find(|(i, _, _)| i.as_deref() == id)
            .or(self.items.first());
        if let Some((_, b, _)) = found {
            self.quiet.set(true);
            b.set_active(true);
            self.quiet.set(false);
        }
    }

    /// The ids in the order of the thumbnails `set_pictures` expects.
    pub fn ids(&self) -> Vec<Option<String>> {
        self.items.iter().map(|(id, _, _)| id.clone()).collect()
    }

    pub fn set_pictures(&self, pictures: Vec<revela_render::Thumbnail>) {
        for ((_, _, picture), t) in self.items.iter().zip(pictures) {
            picture.set_paintable(Some(&texture(&t)));
        }
    }

    /// L: the focus to the look shown.
    pub fn focus(&self) {
        if let Some((_, b, _)) = self.items.iter().find(|(_, b, _)| b.is_active()) {
            b.grab_focus();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_look_says_what_it_does() {
        for look in revela_ajustes::looks() {
            assert!(!super::about(Some(&look.id)).is_empty(), "{}", look.id);
        }
    }

    use super::*;

    #[test]
    fn the_arrows_lead_through_the_grid() {
        // Nenhum alone, then a family of three (two rows), then one of two
        let rows = vec![vec![0], vec![1, 2], vec![3], vec![4, 5]];
        assert_eq!(neighbour(&rows, 0, Move::Forward), 1);
        assert_eq!(neighbour(&rows, 0, Move::Back), 0);
        assert_eq!(neighbour(&rows, 5, Move::Forward), 5);
        assert_eq!(neighbour(&rows, 0, Move::Down), 1);
        assert_eq!(neighbour(&rows, 2, Move::Down), 3, "a shorter row gives its last");
        assert_eq!(neighbour(&rows, 3, Move::Up), 1);
        assert_eq!(neighbour(&rows, 3, Move::Down), 4);
        assert_eq!(neighbour(&rows, 5, Move::Up), 3);
        assert_eq!(neighbour(&rows, 5, Move::Down), 5);
        assert_eq!(neighbour(&rows, 1, Move::Up), 0);
    }
}
