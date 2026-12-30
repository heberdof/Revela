//! What a screen reader is told where GTK or the eye alone would leave it without words.

use gtk::{AccessibleRole as Role, accessible::Property, prelude::*};
use gtk4 as gtk;
use revela_ajustes::Label;

use crate::i18n::gettext;
use crate::library_view::LABELS;

/// Gives each item of `menu` the name that is read on it, which GTK 4.22 does not tell (4.24 does). At each opening,
/// because what is given before the first one is lost there.
pub fn name_items(menu: &impl IsA<gtk::Widget>) {
    menu.connect_map(|menu| name_items_now(menu.upcast_ref()));
}

fn name_items_now(menu: &gtk::Widget) {
    for w in inside(menu) {
        if matches!(
            w.accessible_role(),
            Role::MenuItem | Role::MenuItemCheckbox | Role::MenuItemRadio
        ) {
            let labels = inside(&w)
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Label>().ok());
            if let Some(label) = labels.map(|l| l.text()).find(|text| !text.is_empty()) {
                // it goes before the name, and leads 4.22 to none
                w.reset_relation(gtk::AccessibleRelation::LabelledBy);
                w.update_property(&[Property::Label(&label)]);
            }
        }
    }
}

/// All that is under `of`.
fn inside(of: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![];
    for w in std::iter::successors(of.first_child(), |w| w.next_sibling()) {
        all.push(w.clone());
        all.extend(inside(&w));
    }
    all
}

/// The names of [`LABELS`], in their order.
pub fn colours() -> [String; 5] {
    [
        gettext("Vermelho"),
        gettext("Amarelo"),
        gettext("Verde"),
        gettext("Azul"),
        gettext("Roxo"),
    ]
}

/// The dot in the colour of a photo's label.
pub fn colour_dot() -> gtk::Box {
    let dot = gtk::Box::builder()
        .accessible_role(Role::Img)
        .valign(gtk::Align::Center)
        .build();
    dot.add_css_class("etiqueta-cor");
    dot
}

pub fn set_colour(dot: &gtk::Box, label: Option<Label>) {
    dot.set_visible(label.is_some());
    for ((of, class), name) in LABELS.iter().zip(colours()) {
        let class = format!("etq-{class}");
        if Some(*of) == label {
            dot.add_css_class(&class);
            dot.update_property(&[Property::Label(&format!(
                "{}: {name}",
                gettext("Etiqueta de cor")
            ))]);
        } else {
            dot.remove_css_class(&class);
        }
    }
}
