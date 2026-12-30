//! The scopes of the right column: the histogram or the waveform in one frame, the two triangles of the
//! clipping warning on its top corners, and the warning itself, which paints the picture shown. What
//! the window does when the warning changes is the window's: this file only holds the widgets, the
//! arithmetic and the remembered choice.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use gtk4 as gtk;
use revela_render::{Clipped, Histogram, Waveform};
use serde::{Deserialize, Serialize};

use crate::i18n::gettext;
use crate::library;

/// Which halves of the clipping warning are on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clip {
    /// Blue where every channel is at 0.
    pub blacks: bool,
    /// Red where some channel is at 255.
    pub whites: bool,
}

impl Clip {
    pub fn any(self) -> bool {
        self.blacks || self.whites
    }
}

/// What a crushed pixel and a blown one are painted with (our own design: the two colours the warning is
/// known by on a camera, saturated enough to read over any photo).
const BLACK_MARK: [u8; 3] = [0, 80, 255];
const WHITE_MARK: [u8; 3] = [255, 0, 0];

/// The RGBA 8-bit `pixels` with the pixels at the ends painted: some channel at 255 red, every channel
/// at 0 blue, for the halves that are on. The edits and the export never see it.
pub fn mark_clipping(pixels: &[u8], clip: Clip) -> Vec<u8> {
    let mut out = pixels.to_vec();
    for p in out.as_chunks_mut::<4>().0 {
        if clip.whites && (p[0] == 255 || p[1] == 255 || p[2] == 255) {
            p[..3].copy_from_slice(&WHITE_MARK);
        } else if clip.blacks && p[..3] == [0, 0, 0] {
            p[..3].copy_from_slice(&BLACK_MARK);
        }
    }
    out
}

/// What the frame shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Histogram,
    /// The luminance of each column of the photo.
    Light,
    /// The three channels side by side.
    Rgb,
}

/// What Revela remembers of the frame: histogram or waveform, and the waveform's view.
#[derive(Serialize, Deserialize)]
struct Config {
    wave: bool,
    rgb: bool,
}

/// What the person left the frame at, and the waveform's view they last used: the histogram and Light
/// when nothing was said, or the file is broken.
pub fn load_mode(file: &Path) -> (Mode, Mode) {
    let Some(Config { wave, rgb }) = std::fs::read_to_string(file)
        .ok()
        .and_then(|t| toml::from_str::<Config>(&t).ok())
    else {
        return (Mode::Histogram, Mode::Light);
    };
    let view = if rgb { Mode::Rgb } else { Mode::Light };
    (if wave { view } else { Mode::Histogram }, view)
}

/// `last_wave` is the waveform's view to keep when the frame is on the histogram.
fn save_mode(file: &Path, mode: Mode, last_wave: Mode) -> std::io::Result<()> {
    let config = Config {
        wave: mode != Mode::Histogram,
        rgb: if mode == Mode::Histogram {
            last_wave == Mode::Rgb
        } else {
            mode == Mode::Rgb
        },
    };
    library::write_whole(
        file,
        toml::to_string(&config).expect("two flags serialise").as_bytes(),
    )
}

/// The picture of a waveform, `w` x `h` pixels of premultiplied ARGB32 (cairo's own order in memory).
/// Each cell of the picture adds up the counts that fall in it; its strength is the square root of the sum
/// against 30% of the strongest cell, so a faint trace still shows (our own design). `colours` are
/// red, green, blue and luminance, 0 to 1. Light fills the width with the luminance; Rgb gives each
/// channel a third.
pub fn raster(wave: &Waveform, rgb: bool, w: usize, h: usize, colours: [[f64; 3]; 4]) -> Vec<u8> {
    let mut out = vec![0u8; w * h * 4];
    if wave.columns == 0 || w == 0 || h == 0 {
        return out;
    }
    let planes: &[usize] = if rgb { &[0, 1, 2] } else { &[3] };
    let n = planes.len();
    let mut sum = vec![0f32; w * h];
    for (i, &plane) in planes.iter().enumerate() {
        let (x0, x1) = (i * w / n, (i + 1) * w / n);
        for column in 0..wave.columns {
            // a column wider than a pixel fills its pixels; narrower ones share one
            let start = x0 + column * (x1 - x0) / wave.columns;
            let end = (x0 + (column + 1) * (x1 - x0) / wave.columns).max(start + 1);
            for (level, &count) in wave.column(plane, column).iter().enumerate() {
                if count > 0 {
                    for x in start..end {
                        sum[(255 - level) * (h - 1) / 255 * w + x] += count as f32;
                    }
                }
            }
        }
    }
    let top = sum.iter().copied().fold(0.0, f32::max) * 0.3;
    for (at, &s) in sum.iter().enumerate() {
        if s <= 0.0 {
            continue;
        }
        let x = at % w;
        let band = (0..n).rev().find(|&i| x >= i * w / n).unwrap_or(0);
        let colour = colours[planes[band]];
        let alpha = (s / top).sqrt().min(1.0) as f64 * 0.9;
        let px = (((alpha * 255.0).round() as u32) << 24)
            | (0..3).fold(0u32, |acc, c| {
                (acc << 8) | (colour[c] * alpha * 255.0).round() as u32
            });
        out[at * 4..at * 4 + 4].copy_from_slice(&px.to_ne_bytes());
    }
    out
}

/// What the frame draws and the triangles read; shared with the draw functions.
struct Data {
    levels: RefCell<Histogram>,
    wave: RefCell<Waveform>,
    mode: Cell<Mode>,
    clipped: Cell<Clipped>,
    on: Cell<Clip>,
}

pub struct Scopes {
    /// The frame with its triangles and selector; the window puts it in the column.
    pub root: gtk::Overlay,
    area: gtk::DrawingArea,
    data: Rc<Data>,
    triangles: [gtk::DrawingArea; 2],
    selector: gtk::Box,
    views: [gtk::ToggleButton; 2],
    last_wave: Cell<Mode>,
    file: PathBuf,
    /// What the window does once the warning changed (the picture is developed again).
    on_clip: RefCell<Option<Box<dyn Fn()>>>,
    /// True while the code sets the selector, so it does not count as a choice.
    quiet: Cell<bool>,
}

impl Scopes {
    /// `file` is where the frame's last choice is kept.
    pub fn new(file: PathBuf) -> Rc<Scopes> {
        let data = Rc::new(Data {
            levels: RefCell::new(vec![]),
            wave: RefCell::new(Waveform::default()),
            mode: Cell::new(Mode::Histogram),
            clipped: Cell::new(Clipped::default()),
            on: Cell::new(Clip::default()),
        });
        let area = gtk::DrawingArea::builder().content_height(110).build();
        area.add_css_class("grafico");
        let d = data.clone();
        area.set_draw_func(move |area, cr, w, h| match d.mode.get() {
            Mode::Histogram => draw_histogram(&area.color(), cr, w as f64, h as f64, &d.levels.borrow()),
            m => draw_waveform(&area.color(), cr, w, h, &d.wave.borrow(), m == Mode::Rgb),
        });
        let root = gtk::Overlay::new();
        root.set_child(Some(&area));
        // the two triangles, on the top corners
        let triangles = [true, false].map(|left| {
            let t = gtk::DrawingArea::builder()
                .content_width(TRIANGLE)
                .content_height(TRIANGLE)
                .halign(if left { gtk::Align::Start } else { gtk::Align::End })
                .valign(gtk::Align::Start)
                .build();
            t.set_cursor_from_name(Some("pointer"));
            let name = if left {
                gettext("Aviso dos pretos")
            } else {
                gettext("Aviso dos brancos")
            };
            t.set_tooltip_text(Some(&name));
            t.update_property(&[gtk::accessible::Property::Label(&name)]);
            let d = data.clone();
            t.set_draw_func(move |t, cr, w, h| {
                draw_triangle(
                    &t.color(),
                    cr,
                    (w as f64, h as f64),
                    left,
                    (
                        if left {
                            d.clipped.get().blacks > 0
                        } else {
                            d.clipped.get().whites > 0
                        },
                        if left {
                            d.on.get().blacks
                        } else {
                            d.on.get().whites
                        },
                    ),
                )
            });
            root.add_overlay(&t);
            t
        });
        // the waveform's two views, in the corner of the frame
        let light = gtk::ToggleButton::with_label(&gettext("Luz"));
        let rgb = gtk::ToggleButton::with_label("RGB");
        rgb.set_group(Some(&light));
        light.set_active(true);
        let selector = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        selector.add_css_class("seletor-onda");
        selector.set_halign(gtk::Align::End);
        selector.set_valign(gtk::Align::End);
        selector.set_margin_end(4);
        selector.set_margin_bottom(4);
        selector.append(&light);
        selector.append(&rgb);
        selector.set_visible(false);
        root.add_overlay(&selector);
        let s = Rc::new(Scopes {
            root,
            area,
            data,
            triangles,
            selector,
            views: [light, rgb],
            last_wave: Cell::new(Mode::Light),
            file: file.clone(),
            on_clip: RefCell::new(None),
            quiet: Cell::new(false),
        });
        for (i, left) in [true, false].into_iter().enumerate() {
            let click = gtk::GestureClick::new();
            let weak = Rc::downgrade(&s);
            click.connect_pressed(move |_, _, _, _| {
                if let Some(s) = weak.upgrade() {
                    s.flip(left);
                }
            });
            s.triangles[i].add_controller(click);
        }
        for (b, mode) in s.views.iter().zip([Mode::Light, Mode::Rgb]) {
            let weak = Rc::downgrade(&s);
            b.connect_toggled(move |b| {
                if let (true, Some(s)) = (b.is_active(), weak.upgrade())
                    && !s.quiet.get()
                {
                    s.set_mode(mode);
                }
            });
        }
        let (mode, last_wave) = load_mode(&file);
        s.last_wave.set(last_wave);
        s.show(mode);
        s
    }

    /// Runs `f` each time the warning changes.
    pub fn on_clip(&self, f: impl Fn() + 'static) {
        *self.on_clip.borrow_mut() = Some(Box::new(f));
    }

    pub fn clip(&self) -> Clip {
        self.data.on.get()
    }

    pub fn set_clip(&self, on: Clip) {
        if on == self.data.on.get() {
            return;
        }
        self.data.on.set(on);
        for t in &self.triangles {
            t.queue_draw();
        }
        if let Some(f) = &*self.on_clip.borrow() {
            f();
        }
    }

    /// A click on a triangle: that half on, or off (`blacks` is the left one).
    pub fn flip(&self, blacks: bool) {
        let mut on = self.data.on.get();
        if blacks {
            on.blacks = !on.blacks
        } else {
            on.whites = !on.whites
        }
        self.set_clip(on);
    }

    /// J: both halves on, or off when any is on.
    pub fn toggle_clip(&self) {
        let on = !self.clip().any();
        self.set_clip(Clip {
            blacks: on,
            whites: on,
        });
    }

    #[cfg(test)]
    /// Whether the picture has pixels at each end: (blacks, whites), which is what lights the triangles.
    pub fn lit(&self) -> (bool, bool) {
        let c = self.data.clipped.get();
        (c.blacks > 0, c.whites > 0)
    }

    pub fn mode(&self) -> Mode {
        self.data.mode.get()
    }

    /// W: the waveform in its last view, or the histogram.
    pub fn toggle_wave(&self) {
        self.set_mode(if self.mode() == Mode::Histogram {
            self.last_wave.get()
        } else {
            Mode::Histogram
        });
    }

    pub fn set_mode(&self, mode: Mode) {
        self.show(mode);
        // shortcut: a failed write only loses the memory of the choice, so it is not told; show it if the folder is ever read-only on purpose.
        let _ = save_mode(&self.file, mode, self.last_wave.get());
    }

    /// Puts the frame at `mode` without writing the choice down.
    fn show(&self, mode: Mode) {
        if matches!(mode, Mode::Light | Mode::Rgb) {
            self.last_wave.set(mode);
        }
        self.data.mode.set(mode);
        self.quiet.set(true);
        self.views[usize::from(self.last_wave.get() == Mode::Rgb)].set_active(true);
        self.quiet.set(false);
        self.selector.set_visible(mode != Mode::Histogram);
        let name = if mode == Mode::Histogram {
            gettext("Histograma")
        } else {
            gettext("Forma de onda")
        };
        self.area
            .update_property(&[gtk::accessible::Property::Label(&name)]);
        self.area.queue_draw();
    }

    /// The picture's numbers, after each development.
    pub fn set_data(&self, levels: Histogram, wave: Waveform, clipped: Clipped) {
        *self.data.levels.borrow_mut() = levels;
        *self.data.wave.borrow_mut() = wave;
        self.data.clipped.set(clipped);
        self.area.queue_draw();
        for t in &self.triangles {
            t.queue_draw();
        }
    }
}

/// The side of a triangle, in logical pixels: our own design, big enough to hit and small enough to stay
/// out of the graph.
const TRIANGLE: i32 = 16;

/// A right triangle in a top corner (`left` or right). Hollow when the picture has nothing at that end,
/// filled with the colour of the warning when it has; a ring around it when the warning is on.
fn draw_triangle(
    text: &gtk::gdk::RGBA,
    cr: &gtk::cairo::Context,
    (w, h): (f64, f64),
    left: bool,
    (lit, on): (bool, bool),
) {
    let (x0, x1) = if left { (0.5, w - 0.5) } else { (w - 0.5, 0.5) };
    cr.move_to(x0, 0.5);
    cr.line_to(x1, 0.5);
    cr.line_to(x0, h - 0.5);
    cr.close_path();
    let mark = if left { BLACK_MARK } else { WHITE_MARK };
    let (r, g, b) = (
        f64::from(mark[0]) / 255.0,
        f64::from(mark[1]) / 255.0,
        f64::from(mark[2]) / 255.0,
    );
    if lit {
        cr.set_source_rgba(r, g, b, 0.9);
        let _ = cr.fill_preserve();
    }
    cr.set_line_width(if on { 2.0 } else { 1.0 });
    let (tr, tg, tb) = (
        f64::from(text.red()),
        f64::from(text.green()),
        f64::from(text.blue()),
    );
    cr.set_source_rgba(tr, tg, tb, if on { 0.9 } else { 0.35 });
    let _ = cr.stroke();
}

/// The three channels drawn over each other, added as light, each level's height relative to the tallest,
/// on a square-root scale so small counts still show.
fn draw_histogram(text: &gtk::gdk::RGBA, cr: &gtk::cairo::Context, w: f64, h: f64, levels: &[u32]) {
    // The card behind it is the sheet's (the palette's card); the grid and the channels read on both.
    cr.set_line_width(1.0);
    cr.set_source_rgba(text.red().into(), text.green().into(), text.blue().into(), 0.12);
    for k in 1..4 {
        let x = (w * k as f64 / 4.0).round() + 0.5;
        cr.move_to(x, 0.0);
        cr.line_to(x, h);
    }
    let _ = cr.stroke();
    if levels.len() < 768 {
        return;
    }
    let top = levels[..768].iter().copied().max().unwrap_or(1).max(1) as f64;
    // On a dark card light adds up: where the three channels overlap the histogram turns white. On a
    // light card the channels lie over each other as ink (our own design).
    let dark_card = f64::from(text.red() + text.green() + text.blue()) / 3.0 > 0.5;
    cr.set_operator(if dark_card {
        gtk::cairo::Operator::Add
    } else {
        gtk::cairo::Operator::Multiply
    });
    let colours = if dark_card {
        [(0.95, 0.30, 0.30), (0.35, 0.85, 0.40), (0.40, 0.55, 1.0)]
    } else {
        [(1.0, 0.45, 0.45), (0.45, 0.85, 0.50), (0.45, 0.60, 1.0)]
    };
    for (c, (r, g, b)) in colours.into_iter().enumerate() {
        cr.set_source_rgba(r, g, b, 0.75);
        cr.move_to(0.0, h);
        for i in 0..256 {
            let v = (levels[c * 256 + i] as f64 / top).sqrt();
            cr.line_to(i as f64 / 255.0 * w, h - v * (h - 4.0));
        }
        cr.line_to(w, h);
        cr.close_path();
        let _ = cr.fill();
    }
}

/// The waveform: thin lines at 0, 25, 50, 75 and 100% in the grid's own hand, then the trace. The
/// luminance is drawn in the colour of the text (white on a dark card, ink on a light one); the channels in
/// red, green and blue.
fn draw_waveform(
    text: &gtk::gdk::RGBA,
    cr: &gtk::cairo::Context,
    w: i32,
    h: i32,
    wave: &Waveform,
    rgb: bool,
) {
    let (tr, tg, tb) = (
        f64::from(text.red()),
        f64::from(text.green()),
        f64::from(text.blue()),
    );
    cr.set_line_width(1.0);
    cr.set_source_rgba(tr, tg, tb, 0.12);
    for k in 0..=4 {
        let y = ((h as f64 - 1.0) * (1.0 - k as f64 / 4.0)).round() + 0.5;
        cr.move_to(0.0, y);
        cr.line_to(w as f64, y);
    }
    let _ = cr.stroke();
    if w <= 0 || h <= 0 {
        return;
    }
    let dark_card = (tr + tg + tb) / 3.0 > 0.5;
    let channels = if dark_card {
        [[0.95, 0.30, 0.30], [0.35, 0.85, 0.40], [0.40, 0.55, 1.0]]
    } else {
        [[0.86, 0.22, 0.22], [0.16, 0.62, 0.28], [0.25, 0.45, 0.95]]
    };
    let pixels = raster(
        wave,
        rgb,
        w as usize,
        h as usize,
        [channels[0], channels[1], channels[2], [tr, tg, tb]],
    );
    let stride = w as usize * 4;
    if let Ok(surface) =
        gtk::cairo::ImageSurface::create_for_data(pixels, gtk::cairo::Format::ARgb32, w, h, stride as i32)
    {
        let _ = cr.set_source_surface(&surface, 0.0, 0.0);
        let _ = cr.paint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_warning_paints_the_blown_red_and_the_crushed_blue_and_nothing_else() {
        // black, white, a channel at 255, a mid grey, a pixel at 1 (not crushed), a pixel with alpha kept
        let px = [
            0, 0, 0, 255, 255, 255, 255, 255, 0, 255, 0, 255, 128, 128, 128, 255, 1, 0, 0, 255, 0, 0, 0, 77,
        ];
        let both = mark_clipping(
            &px,
            Clip {
                blacks: true,
                whites: true,
            },
        );
        assert_eq!(&both[0..4], &[0, 80, 255, 255]);
        assert_eq!(&both[4..8], &[255, 0, 0, 255]);
        assert_eq!(&both[8..12], &[255, 0, 0, 255], "one channel at 255 is enough");
        assert_eq!(&both[12..16], &px[12..16]);
        assert_eq!(&both[16..20], &px[16..20], "1 is not 0");
        assert_eq!(&both[20..24], &[0, 80, 255, 77], "the alpha stays");
        let whites = mark_clipping(
            &px,
            Clip {
                blacks: false,
                whites: true,
            },
        );
        assert_eq!(&whites[0..4], &px[0..4], "the crushed half is off");
        assert_eq!(&whites[4..8], &[255, 0, 0, 255]);
        assert_eq!(
            mark_clipping(&px, Clip::default()),
            px,
            "both off changes nothing"
        );
    }

    #[test]
    fn the_waveform_picture_puts_each_level_at_its_height_and_each_channel_in_its_third() {
        // every pixel pure red: red at 255 (top), green and blue at 0 (bottom), luminance 54
        let wave = revela_render::waveform(&[255, 0, 0, 255].repeat(8 * 4), 8, 4);
        let colours = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 1.0, 1.0]];
        let (w, h) = (30, 26);
        let rgb = raster(&wave, true, w, h, colours);
        let alpha = |p: &[u8], x: usize, y: usize| p[(y * w + x) * 4 + 3];
        let pixel = |p: &[u8], x: usize, y: usize| {
            u32::from_ne_bytes(p[(y * w + x) * 4..(y * w + x) * 4 + 4].try_into().unwrap())
        };
        assert!(
            (0..10).any(|x| alpha(&rgb, x, 0) > 0),
            "red at the top of its third"
        );
        assert!(
            (10..20).all(|x| alpha(&rgb, x, 0) == 0) && (20..30).all(|x| alpha(&rgb, x, 0) == 0),
            "nothing at the top of the others"
        );
        assert!(
            (10..20).any(|x| alpha(&rgb, x, h - 1) > 0) && (20..30).any(|x| alpha(&rgb, x, h - 1) > 0),
            "green and blue at the bottom"
        );
        let top = (0..10).map(|x| pixel(&rgb, x, 0)).find(|&p| p >> 24 > 0).unwrap();
        assert!(
            (top >> 16) & 255 > 0 && (top >> 8) & 255 == 0 && top & 255 == 0,
            "the red third is red, premultiplied"
        );
        let light = raster(&wave, false, w, h, colours);
        let row = (255 - 54) * (h - 1) / 255;
        assert!(
            (0..w).all(|x| alpha(&light, x, row) > 0),
            "the luminance spans the whole width, at 54, with no gaps"
        );
        assert!((0..w).all(|x| alpha(&light, x, 0) == 0));
        assert!(
            raster(&Waveform::default(), false, w, h, colours)
                .iter()
                .all(|&b| b == 0),
            "no picture, no trace"
        );
    }

    #[test]
    fn the_frame_is_remembered_and_a_broken_file_means_the_histogram() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub").join("escopo.toml");
        assert_eq!(load_mode(&file), (Mode::Histogram, Mode::Light));
        save_mode(&file, Mode::Rgb, Mode::Rgb).unwrap();
        assert_eq!(load_mode(&file), (Mode::Rgb, Mode::Rgb));
        save_mode(&file, Mode::Light, Mode::Light).unwrap();
        assert_eq!(load_mode(&file), (Mode::Light, Mode::Light));
        // back on the histogram: the waveform's view is kept too
        save_mode(&file, Mode::Histogram, Mode::Rgb).unwrap();
        assert_eq!(load_mode(&file), (Mode::Histogram, Mode::Rgb));
        std::fs::write(&file, "not toml [").unwrap();
        assert_eq!(load_mode(&file), (Mode::Histogram, Mode::Light));
    }
}
