//! The masks found by the program (the sky, the people, the subject): the work, away from the window's thread, and what the panel
//! says meanwhile. The map found is written beside the photo's edits before anything names it; from then
//! on it is a mask like the others (see `masks_tool`).

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, TryLockError, mpsc};

use gtk::{gio, glib, prelude::*};
use gtk4 as gtk;
use revela_ajustes::{Edits, EditsFile, Found, MAX_MASKS, Map, Mask, Shape};
use revela_mascaras::{Edge, Error, Person, Plane, Sky, Subject};
use revela_render::Thumbnail;

use crate::i18n::gettext;
use crate::masks_tool::{self, Kind};
use crate::reason;
use crate::{Ui, library};

/// The long side of the picture the network is given (our own design: the networks read from 384 to 1024
/// pixels each way, and the sky was measured on pictures of about this size).
const LOOKED_AT: u32 = 1280;
/// Less than this part of the photo is none at all (our own design: a few stray places of the network's
/// answer, not something to adjust).
const LEAST: f32 = 0.005;
/// A place counts as found from here on, of 255 (our own design: the middle, as the sky was measured with).
const IS_IN: u8 = 127;
/// How long to wait before looking again whether the person's hand is free (our own design: too short to notice).
pub(crate) const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_millis(100);
/// How far, in parts of each side, the size of a map may be from the photo's (our own design: another version
/// of what reads the RAW may give a few pixels more or less at the border, and another photo's map is not taken for
/// its own).
const SIZE_SLACK: f32 = 0.02;

/// The maps by the names the edits give them.
pub type Maps = Vec<(String, Arc<Map>)>;

// ---- the work, apart from the window ----

/// What is particular to a kind of mask the program finds: its network's folder, its edge and its words. All the
/// rest is the same for every kind.
pub struct About {
    folder: &'static str,
    edge: Edge,
    /// On its button, and the name of its first mask.
    pub name: String,
    pub tip: String,
    looking: String,
    none: String,
    no_card: String,
    files: String,
    card: String,
    photo: String,
    save: String,
    lens: String,
    gone: String,
}

pub fn about(of: Found) -> About {
    match of {
        Found::Sky => About {
            folder: "sky",
            edge: Edge::Branches,
            name: gettext("Céu"),
            tip: gettext("Céu: o Revela encontra o céu da foto e faz a máscara dele"),
            looking: gettext("Procurando o céu… Você pode continuar trabalhando."),
            none: gettext("Nenhum céu foi encontrado nesta foto."),
            no_card: gettext(
                "O Revela não achou uma placa de vídeo que possa usar para encontrar o céu. As outras máscaras continuam funcionando.",
            ),
            files: gettext(
                "Os arquivos que o Revela usa para encontrar o céu não estão no lugar ou foram alterados. Instale o Revela de novo. As outras máscaras continuam funcionando.",
            ),
            card: gettext(
                "A placa de vídeo não conseguiu encontrar o céu; a memória dela pode ter acabado. Feche outros programas que usam a placa e tente de novo.",
            ),
            photo: gettext("Não foi possível procurar o céu nesta foto."),
            save: gettext("A máscara do céu não pôde ser guardada, e por isso não foi feita."),
            lens: gettext(
                "Esta máscara não pode ser mostrada: a correção da lente da câmera mudou depois que o céu foi encontrado, e as bordas não estão mais no mesmo lugar. Deixe a correção como estava, ou apague esta máscara e use Céu de novo.",
            ),
            gone: gettext(
                "Esta máscara não pode ser mostrada: o arquivo com o desenho dela não está mais junto da foto ou foi alterado. O resto da edição continua valendo. Para refazer, apague esta máscara e use Céu de novo.",
            ),
        },
        Found::Person => About {
            folder: "person",
            edge: Edge::Hair,
            name: gettext("Pessoa"),
            tip: gettext("Pessoa: o Revela encontra as pessoas da foto e faz a máscara delas"),
            looking: gettext("Procurando pessoas… Você pode continuar trabalhando."),
            none: gettext("Nenhuma pessoa foi encontrada nesta foto."),
            no_card: gettext(
                "O Revela não achou uma placa de vídeo que possa usar para encontrar pessoas. As outras máscaras continuam funcionando.",
            ),
            files: gettext(
                "O arquivo que o Revela usa para encontrar pessoas não está no lugar ou foi alterado. Instale o Revela de novo. As outras máscaras continuam funcionando.",
            ),
            card: gettext(
                "A placa de vídeo não conseguiu procurar pessoas; a memória dela pode ter acabado. Feche outros programas que usam a placa e tente de novo.",
            ),
            photo: gettext("Não foi possível procurar pessoas nesta foto."),
            save: gettext("A máscara de pessoa não pôde ser guardada, e por isso não foi feita."),
            lens: gettext(
                "Esta máscara não pode ser mostrada: a correção da lente da câmera mudou depois que a pessoa foi encontrada, e as bordas não estão mais no mesmo lugar. Deixe a correção como estava, ou apague esta máscara e use Pessoa de novo.",
            ),
            gone: gettext(
                "Esta máscara não pode ser mostrada: o arquivo com o desenho dela não está mais junto da foto ou foi alterado. O resto da edição continua valendo. Para refazer, apague esta máscara e use Pessoa de novo.",
            ),
        },
        Found::Subject => About {
            folder: "subject",
            edge: Edge::Hair,
            name: gettext("Assunto"),
            tip: gettext("Assunto: o Revela encontra o que mais se destaca na foto e faz a máscara dele"),
            looking: gettext("Procurando o assunto… Você pode continuar trabalhando."),
            none: gettext("Nada se destaca nesta foto: nenhum assunto foi encontrado."),
            no_card: gettext(
                "O Revela não achou uma placa de vídeo que possa usar para encontrar o assunto. As outras máscaras continuam funcionando.",
            ),
            files: gettext(
                "O arquivo que o Revela usa para encontrar o assunto não está no lugar ou foi alterado. Instale o Revela de novo. As outras máscaras continuam funcionando.",
            ),
            card: gettext(
                "A placa de vídeo não conseguiu encontrar o assunto; a memória dela pode ter acabado. Feche outros programas que usam a placa e tente de novo.",
            ),
            photo: gettext("Não foi possível procurar o assunto nesta foto."),
            save: gettext("A máscara do assunto não pôde ser guardada, e por isso não foi feita."),
            lens: gettext(
                "Esta máscara não pode ser mostrada: a correção da lente da câmera mudou depois que o assunto foi encontrado, e as bordas não estão mais no mesmo lugar. Deixe a correção como estava, ou apague esta máscara e use Assunto de novo.",
            ),
            gone: gettext(
                "Esta máscara não pode ser mostrada: o arquivo com o desenho dela não está mais junto da foto ou foi alterado. O resto da edição continua valendo. Para refazer, apague esta máscara e use Assunto de novo.",
            ),
        },
    }
}

/// Why there is no mask, in the person's words.
#[derive(Debug, PartialEq)]
pub enum Failure {
    None,
    NoCard,
    Files,
    /// Only the subject's network asks how much memory the card has free.
    LittleMemory,
    Card,
    Photo,
    /// The system did not give what looks for it a thread, and says why.
    Refused(String),
    Save(String),
    /// There are as many masks as there can be.
    Full,
}

impl Failure {
    pub(crate) fn say(&self, of: Found) -> String {
        let of = about(of);
        match self {
            Failure::None => of.none,
            Failure::NoCard => of.no_card,
            Failure::Files => of.files,
            Failure::LittleMemory => gettext(
                "A placa de vídeo tem pouca memória livre agora para encontrar o assunto: é preciso 1 GB. Feche outros programas que usam a placa e tente de novo. As outras máscaras continuam funcionando.",
            ),
            Failure::Card => of.card,
            Failure::Photo => of.photo,
            Failure::Refused(e) => format!("{}\n{e}", of.photo),
            Failure::Save(e) => format!("{}\n{e}", of.save),
            Failure::Full => gettext("Já são 16 máscaras: apague uma para fazer outra"),
        }
    }
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        match e {
            Error::NoGpu(_) => Failure::NoCard,
            Error::File(..) => Failure::Files,
            Error::LittleMemory(_) => Failure::LittleMemory,
            Error::Gpu(_) => Failure::Card,
            Error::Picture => Failure::Photo,
        }
    }
}

/// Where the files of the network that finds `of` are: in the folder `REVELA_MASKSDIR` names; the program's own `share/revela/masks`,
/// beside the `bin` it runs from (so one rule serves every package); or, in a build for development and in the
/// tests of any build, the source tree's.
fn folder(of: Found) -> PathBuf {
    let name = about(of).folder;
    if let Some(dir) = std::env::var_os("REVELA_MASKSDIR") {
        return PathBuf::from(dir).join(name);
    }
    let installed = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("share/revela/masks").join(name)))
        .unwrap_or_default();
    if cfg!(any(test, debug_assertions)) && !installed.is_dir() {
        return PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/masks")).join(name);
    }
    installed
}

/// What the network finds. It leaves the card when it is done: the memory it takes is worth more to
/// the photo than the second it saves the next time.
fn network(of: Found, picture: &Thumbnail, unwanted: &Arc<AtomicBool>) -> Result<Plane, Error> {
    let (pixels, w, h) = (&picture.pixels, picture.width as usize, picture.height as usize);
    // only the subject's network takes long enough to be worth stopping on the way
    match of {
        Found::Sky => loaded(Sky::load(&folder(of))?).mask(pixels, w, h),
        Found::Person => loaded(Person::load(&folder(of))?).mask(pixels, w, h),
        Found::Subject => loaded(Subject::load_with(&folder(of), free, unwanted.clone())?).mask(pixels, w, h),
    }
}

/// The network as it is, about to be asked.
fn loaded<T>(network: T) -> T {
    #[cfg(test)]
    ASKED.store(true, Ordering::Relaxed);
    network
}

/// The memory free on the card, as it was told.
fn free(told: Option<u64>) -> Option<u64> {
    // a flow may ask for a card with `REVELA_PROBE_FREE` MiB free
    #[cfg(test)]
    let told = {
        let taken = std::env::var("REVELA_PROBE_FREE")
            .ok()
            .map(|mib| mib.parse::<u64>().unwrap() << 20)
            .or(told);
        println!(
            "PROOF the card says {:?} MiB are free; taken as {:?}",
            told.map(|b| b >> 20),
            taken.map(|b| b >> 20)
        );
        taken
    };
    told
}

/// The map of what is looked for at the size of `full`, from the network's answer.
fn map_of(of: Found, answer: &Plane, full: &Thumbnail) -> Result<Map, Failure> {
    let values = answer.on_photo(
        about(of).edge,
        &full.pixels,
        full.width as usize,
        full.height as usize,
    )?;
    if (values.iter().filter(|v| **v > IS_IN).count() as f32) < LEAST * values.len() as f32 {
        return Err(Failure::None);
    }
    Ok(Map {
        width: full.width,
        height: full.height,
        values,
    })
}

/// A map as the bytes of its file: a grey picture, PNG, 8 bits.
pub(crate) fn encode(map: &Map) -> Result<Vec<u8>, String> {
    let mut out = vec![];
    image::write_buffer_with_format(
        &mut std::io::Cursor::new(&mut out),
        &map.values,
        map.width,
        map.height,
        image::ExtendedColorType::L8,
        image::ImageFormat::Png,
    )
    .map_err(reason::technical)?;
    Ok(out)
}

fn png(bytes: &[u8]) -> image::ImageReader<std::io::Cursor<&[u8]>> {
    image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png)
}

/// The map in `bytes`, at the photo's `size`, if it is one and is this photo's. The size is looked at before any
/// pixel is, so a file cannot ask for more memory than the photo.
fn decode(bytes: &[u8], size: (u32, u32)) -> Option<Map> {
    let (w, h) = png(bytes).into_dimensions().ok()?;
    let near = |a: u32, b: u32| a.abs_diff(b) as f32 <= SIZE_SLACK * b as f32;
    if !near(w, size.0) || !near(h, size.1) {
        return None;
    }
    let image::DynamicImage::ImageLuma8(mut picture) = png(bytes).decode().ok()? else {
        return None;
    };
    if (w, h) != size {
        picture = image::imageops::resize(&picture, size.0, size.1, image::imageops::FilterType::Triangle);
    }
    Some(Map {
        width: size.0,
        height: size.1,
        values: picture.into_raw(),
    })
}

/// The maps `edits` name that can be had, for a photo of `size` (upright), its points `moved` by the camera's
/// lens correction or not. A mask whose map is not among them does nothing to the picture.
pub fn maps_of(file: &EditsFile, edits: &Edits, size: (u32, u32), moved: bool) -> Maps {
    let read = || {
        #[cfg(test)]
        if file.photo().ends_with("maps-panic.jpg") {
            std::panic::resume_unwind(Box::new("the maps panicked"));
        }
        maps_read(file, edits, size, moved)
    };
    // without them the photo comes all the same, and says which masks it lacks
    crate::caught(read).unwrap_or_default()
}

fn maps_read(file: &EditsFile, edits: &Edits, size: (u32, u32), moved: bool) -> Maps {
    let mut out: Maps = vec![];
    for id in edits.masks.iter().filter_map(|m| m.shape.map_of(moved)) {
        if out.iter().all(|(had, _)| had != id)
            && let Some(map) = file.load_map(id).ok().and_then(|bytes| decode(&bytes, size))
        {
            out.push((id.to_owned(), Arc::new(map)));
        }
    }
    out
}

/// Those of `maps` that the masks of `edits` that show ask for, for the photo opened with its points `moved` or not.
pub fn maps_for(maps: &Maps, edits: &Edits, moved: bool) -> Maps {
    maps.iter()
        .filter(|(id, _)| {
            edits
                .masks
                .iter()
                .any(|m| m.visible && m.shape.map_of(moved) == Some(id))
        })
        .cloned()
        .collect()
}

/// True when `mask` is made of a map that is not among `maps`, those of the photo opened with its points `moved`
/// or not.
pub fn lacks(mask: &Mask, maps: &Maps, moved: bool) -> bool {
    mask.shape.map().is_some()
        && mask
            .shape
            .map_of(moved)
            .is_none_or(|id| maps.iter().all(|(had, _)| had != id))
}

/// What is said of a photo exported without a mask of its `edits` that shows and whose map is not among `maps`.
pub fn left_out(edits: &Edits, maps: &Maps, moved: bool) -> Option<String> {
    let names: Vec<_> = edits
        .masks
        .iter()
        .filter(|m| m.visible && lacks(m, maps, moved))
        .map(|m| m.name.as_str())
        .collect();
    match names[..] {
        [] => None,
        [one] => Some(gettext("Exportada sem a máscara {nome}, que não pôde ser aplicada. Abra a foto e escolha a máscara para ver por quê.").replace("{nome}", one)),
        _ => Some(gettext("Exportada sem estas máscaras, que não puderam ser aplicadas: {nomes}. Abra a foto e escolha cada uma para ver por quê.").replace("{nomes}", &names.join(", "))),
    }
}

type Picture = mpsc::Receiver<Result<Thumbnail, revela_render::Error>>;

/// Held while something is looked for: one at a time on the card, whichever window asks.
static ONE: Mutex<()> = Mutex::new(());
/// The program is ending: no mask is of use any more.
static ENDING: AtomicBool = AtomicBool::new(false);

/// True while a search is on the card. A window that closes waits for it (a driver torn down under its work can crash
/// the process on exit).
pub fn searching() -> bool {
    matches!(ONE.try_lock(), Err(TryLockError::WouldBlock))
}

/// For the end of the program, its windows closed: what a search still finds is not written, for no edits will name it.
/// False when the card did not give it back in time.
pub fn finish() -> bool {
    ENDING.store(true, Ordering::Relaxed);
    !searching()
}

/// The searches begun and not yet ended, wanted or not.
#[cfg(test)]
pub static SEARCHES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Set each time a network, on the card with all its numbers, is asked for a mask.
#[cfg(test)]
pub static ASKED: AtomicBool = AtomicBool::new(false);

/// The card as a search has it, for as long as this is kept.
#[cfg(test)]
pub fn hold() -> std::sync::MutexGuard<'static, ()> {
    ONE.lock().unwrap()
}

/// Waits for the photo's pictures and finds what is asked for: the map, and the bytes of its file. It stops soon after
/// `unwanted` is set, for the next search waits for this one.
fn work(
    of: Found,
    unwanted: &AtomicBool,
    small: &Picture,
    full: &Picture,
    look: impl Fn(&Thumbnail) -> Result<Plane, Error>,
) -> Result<(Vec<u8>, Map), Failure> {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let wanted = || {
        if ENDING.load(Ordering::Relaxed) || unwanted.load(Ordering::Relaxed) {
            Err(Failure::Photo)
        } else {
            Ok(())
        }
    };
    wanted()?;
    let picture = |rx: &Picture| rx.recv().map_err(|_| Failure::Card)?.map_err(|_| Failure::Card);
    let (small, full) = (picture(small)?, picture(full)?);
    wanted()?;
    let answer = look(&small)?;
    wanted()?;
    let map = map_of(of, &answer, &full)?;
    wanted()?;
    Ok((encode(&map).map_err(Failure::Save)?, map))
}

/// Writes the map found beside the edits, with the window not waiting for the disk; the name they will call it by. A map
/// whose mask then does not enter goes in time, as one whose mask was deleted.
pub(crate) async fn keep(
    file: &EditsFile,
    (bytes, map): (Vec<u8>, Map),
) -> Result<(String, Arc<Map>), Failure> {
    let (tx, rx) = async_channel::bounded(1);
    file.save_map_later(bytes, move |r| {
        let _ = tx.send_blocking(r);
    });
    let id = rx
        .recv()
        .await
        .map_err(reason::technical)
        .and_then(|r| r.map_err(|e| reason::of_a_write(&e)))
        .map_err(Failure::Save)?;
    Ok((id, Arc::new(map)))
}

// ---- the window ----

/// True when the mask is made of a map that cannot be had for the photo as it is open.
pub fn broken(ui: &Rc<Ui>, mask: &Mask) -> bool {
    let st = ui.state.borrow();
    lacks(mask, &st.maps, st.points_moved)
}

/// Tells, over the photo that has just come from its file, that masks of it cannot be shown.
pub fn tell_broken(ui: &Rc<Ui>) {
    let n = ui
        .state
        .borrow()
        .history
        .current()
        .masks
        .iter()
        .filter(|m| broken(ui, m))
        .count();
    if n == 0 {
        return;
    }
    let what = if n == 1 {
        gettext("Esta foto tem uma máscara que não pode ser mostrada.")
    } else {
        gettext("Esta foto tem {n} máscaras que não podem ser mostradas.").replace("{n}", &n.to_string())
    };
    let text = format!(
        "{what} {}",
        gettext("Escolha a máscara na lista para ver por quê.")
    );
    crate::show_notice(ui, &text);
    *ui.masks.told.borrow_mut() = text;
}

/// Takes that notice away once no mask of the photo is so.
pub fn untell_broken(ui: &Rc<Ui>) {
    if !ui.masks.told.borrow().is_empty()
        && !ui
            .state
            .borrow()
            .history
            .current()
            .masks
            .iter()
            .any(|m| broken(ui, m))
    {
        crate::unsay(ui, &ui.masks.told.take());
    }
}

/// Why the mask cannot be shown, in the person's words.
pub fn why_broken(ui: &Rc<Ui>, mask: &Mask) -> String {
    let Some(of) = mask.shape.found().map(about) else {
        return String::new();
    };
    let st = ui.state.borrow();
    let moved = mask.shape.map_of(st.points_moved).is_none();
    // with no card this one cannot be looked for again: who deleted it would lose it
    let for_good = mask.shape.found() == Some(Found::Subject) && crate::drawn_by_processor(&st.worker);
    match (moved, for_good) {
        (true, false) => of.lens,
        (false, false) => of.gone,
        (true, true) => gettext(
            "Esta máscara não pode ser mostrada: a correção da lente da câmera mudou depois que o assunto foi encontrado, e as bordas não estão mais no mesmo lugar. Para ver a máscara de novo, deixe a correção como estava.",
        ),
        (false, true) => gettext(
            "Esta máscara não pode ser mostrada: o arquivo com o desenho dela não está mais junto da foto ou foi alterado. O resto da edição continua valendo. Para refazer a máscara, abra a foto num computador com placa de vídeo com Vulkan.",
        ),
    }
}

/// Where it is kept that the subject's mask is on, as the mode is.
pub fn choice_file() -> PathBuf {
    glib::user_config_dir().join("revela").join("mascaras.toml")
}

/// What Revela remembers of these masks. The subject's is off until the person turns it on: it is the one that asks
/// much of the card.
#[derive(serde::Serialize, serde::Deserialize)]
struct Choice {
    subject: bool,
}

fn load_choice(file: &Path) -> bool {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| toml::from_str::<Choice>(&t).ok())
        .is_some_and(|c| c.subject)
}

pub fn save_choice(file: &Path, subject: bool) -> std::io::Result<()> {
    library::write_whole(
        file,
        toml::to_string(&Choice { subject })
            .expect("a flag serialises")
            .as_bytes(),
    )
}

/// Why no subject is looked for where Vulkan draws by the processor.
pub fn needs_a_card() -> String {
    gettext("A máscara Assunto precisa de uma placa de vídeo com Vulkan.")
}

/// The switch of the subject's mask, in the window's menu, and what was chosen the last time.
pub fn add_actions(ui: &Rc<Ui>) {
    // the subject's network does not fit in what Vulkan gives by the processor: off whatever was chosen, which stays kept
    let no_card = crate::drawn_by_processor(&ui.state.borrow().worker);
    let on = !no_card && load_choice(&choice_file());
    ui.masks.subject.set(on);
    let switch = gio::SimpleAction::new_stateful("subject-mask", None, &on.to_variant());
    switch.set_enabled(!no_card);
    if no_card {
        ui.masks.subject_off.set_text(&needs_a_card());
    }
    let weak = Rc::downgrade(ui);
    switch.connect_activate(move |a, _| {
        let Some(ui) = weak.upgrade() else { return };
        let on = !ui.masks.subject.get();
        ui.masks.subject.set(on);
        if !on && matches!(ui.masks.finding.get(), Some((_, Found::Subject))) {
            forget(&ui);
        }
        a.set_state(&on.to_variant());
        if let Err(e) = save_choice(&choice_file(), on) {
            crate::show_notice(
                &ui,
                &format!(
                    "{}\n{}",
                    gettext("A escolha da máscara Assunto não pôde ser guardada."),
                    reason::of_the_system(&e)
                ),
            );
        }
        masks_tool::sync(&ui);
    });
    ui.window.add_action(&switch);
}

/// Finds what is asked for in the open photo and adds its mask when it is found; the window goes on meanwhile.
pub fn find(ui: &Rc<Ui>, of: Found) {
    let t = &ui.masks;
    let (file, small, full) = {
        let st = ui.state.borrow();
        // the window's own, which knows when another photo took the place of this one
        let Some(file) = st.file.clone() else { return };
        if st.history.current().masks.len() >= MAX_MASKS
            || t.finding.get().is_some()
            || !masks_tool::offered(t, of)
        {
            return;
        }
        (file, st.worker.neutral(LOOKED_AT), st.worker.neutral(u32::MAX))
    };
    let job = t.jobs.get() + 1;
    t.jobs.set(job);
    t.finding.set(Some((job, of)));
    t.section.set_expanded(true);
    say(ui, &about(of).looking, true);
    masks_tool::sync(ui);
    let chosen = t.selected.get();
    let (tx, rx) = async_channel::bounded(1);
    let unwanted = Arc::new(AtomicBool::new(false));
    t.unwanted.replace(unwanted.clone());
    #[cfg(test)]
    SEARCHES.fetch_add(1, Ordering::Relaxed);
    let refused = tx.clone();
    let asked = crate::on_a_thread(move || {
        let _ = tx.send_blocking(work(of, &unwanted, &small, &full, |picture| {
            network(of, picture, &unwanted)
        }));
        #[cfg(test)]
        SEARCHES.fetch_sub(1, Ordering::Relaxed);
    });
    if let Err(e) = asked {
        #[cfg(test)]
        SEARCHES.fetch_sub(1, Ordering::Relaxed);
        let _ = refused.try_send(Err(Failure::Refused(reason::of_the_system(&e))));
    }
    let weak = Rc::downgrade(ui);
    glib::MainContext::default().spawn_local(async move {
        let found = rx.recv().await.unwrap_or(Err(Failure::Photo));
        let still = || {
            weak.upgrade()
                .is_some_and(|ui| ui.masks.finding.get() == Some((job, of)))
        };
        let found = match found {
            Ok(found) if still() => match room(&weak) {
                Ok(()) => keep(&file, found).await,
                Err(e) => Err(e),
            },
            Ok(_) => return,
            Err(e) => Err(e),
        };
        // a stroke, a handle or a name being typed is not cut in the middle; and while the photo is being opened
        // again the answer may be of a picture about to go: what opens it says so, or it stays and this goes on
        while weak.upgrade().is_some_and(|ui| {
            ui.masks.finding.get() == Some((job, of))
                && (masks_tool::busy(&ui) || ui.opening.get() != ui.arrived.get())
        }) {
            glib::timeout_future(LOOK_AGAIN).await;
        }
        let Some(ui) = weak.upgrade() else { return };
        // another photo was opened meanwhile, or this one another way: the answer is not of what is open
        if ui.masks.finding.get() != Some((job, of)) {
            return;
        }
        ui.masks.finding.set(None);
        match found.and_then(|found| room(&weak).map(|()| found)) {
            Ok(found) => add(&ui, of, found, chosen),
            Err(e) => say(&ui, &e.say(of), false),
        }
        masks_tool::sync(&ui);
    });
}

/// Whether one more mask fits: asked before its map is written, and again when it is.
fn room(ui: &std::rc::Weak<Ui>) -> Result<(), Failure> {
    let full = ui
        .upgrade()
        .is_some_and(|ui| ui.state.borrow().history.current().masks.len() >= MAX_MASKS);
    if full { Err(Failure::Full) } else { Ok(()) }
}

/// The mask of the map found, as one step; it is the one chosen unless the person chose another meanwhile.
fn add(ui: &Rc<Ui>, of: Found, (id, map): (String, Arc<Map>), chosen: Option<usize>) {
    say(ui, "", false);
    let corrected;
    {
        let mut st = ui.state.borrow_mut();
        corrected = st.points_moved;
        if st.maps.iter().all(|(had, _)| *had != id) {
            st.maps.push((id.clone(), map));
        }
    }
    let mut at = None;
    masks_tool::commit(ui, |e| {
        let name = masks_tool::default_name(Kind::Found(of), &e.masks);
        e.masks.push(Mask {
            name,
            shape: Shape::Map {
                of,
                map: id,
                corrected,
                invert: false,
                strokes: vec![],
            },
            ..Default::default()
        });
        at = Some(e.masks.len() - 1);
    });
    if ui.masks.selected.get() == chosen {
        ui.masks.selected.set(at);
    }
    crate::set_sliders(ui);
    crate::request(ui);
}

/// The line under the buttons: `working` turns the wheel beside it; no text takes it away.
fn say(ui: &Rc<Ui>, text: &str, working: bool) {
    let t = &ui.masks;
    t.status_text.set_text(text);
    t.wheel.set_visible(working);
    t.wheel.set_spinning(working);
    t.status.set_visible(!text.is_empty());
}

/// Stops the search going on, if there is one, and says of what it was.
fn stop(ui: &Rc<Ui>) -> Option<Found> {
    ui.masks.unwanted.borrow().store(true, Ordering::Relaxed);
    ui.masks.finding.take().map(|(_, of)| of)
}

/// What was being found is not wanted any more: another photo is being opened, the window goes, or its mask was
/// turned off.
pub fn forget(ui: &Rc<Ui>) {
    say(ui, "", false);
    if stop(ui).is_some() {
        masks_tool::sync(ui);
    }
}

/// The open photo came again from its file, opened another way: what was being found is found again.
pub fn source_changed(ui: &Rc<Ui>) {
    if let Some(of) = stop(ui) {
        say(ui, "", false);
        find(ui, of);
    }
    masks_tool::sync(ui);
    tell_broken(ui);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each of these tests runs once for each kind of mask the program finds.
    macro_rules! of_each_kind {
        ($($name:ident)*) => {
            mod of_the_sky {
                $(#[test] fn $name() { super::$name(super::Found::Sky) })*
            }
            mod of_a_person {
                $(#[test] fn $name() { super::$name(super::Found::Person) })*
            }
            mod of_a_subject {
                $(#[test] fn $name() { super::$name(super::Found::Subject) })*
            }
        };
    }
    of_each_kind! {
        what_is_found_is_written_and_comes_back_the_same_when_the_photo_opens_again
        a_map_is_of_the_photo_opened_the_way_it_was_found_and_of_no_other
        a_photo_of_a_batch_goes_out_with_its_mask_as_the_window_shows_it
        a_file_with_the_right_name_that_is_not_a_map_is_none
        when_it_cannot_be_done_each_reason_has_its_words_and_nothing_is_written
        the_edge_is_the_one_of_what_was_looked_for
    }

    const SIZE: (u32, u32) = (90, 60);

    fn picture((width, height): (u32, u32)) -> Thumbnail {
        // blue over green
        Thumbnail {
            width,
            height,
            pixels: (0..width * height)
                .flat_map(|i| {
                    if i / width < height / 2 {
                        [120, 170, 230, 255]
                    } else {
                        [40, 70, 30, 255]
                    }
                })
                .collect(),
        }
    }

    /// What the network would say: the upper half.
    fn upper(_: &Thumbnail) -> Result<Plane, Error> {
        Ok(Plane {
            width: 384,
            height: 384,
            values: (0..384 * 384)
                .map(|i| if i / 384 < 192 { 1.0 } else { 0.0 })
                .collect(),
        })
    }

    fn work(
        of: Found,
        file: &EditsFile,
        small: &Picture,
        full: &Picture,
        look: impl Fn(&Thumbnail) -> Result<Plane, Error>,
    ) -> Result<(String, Arc<Map>), Failure> {
        super::work(of, &AtomicBool::new(false), small, full, look)
            .and_then(|found| glib::MainContext::new().block_on(keep(file, found)))
    }

    fn sent(size: (u32, u32)) -> Picture {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(picture(size))).unwrap();
        rx
    }

    fn found(of: Found, map: &str) -> Mask {
        Mask {
            shape: Shape::Map {
                of,
                map: map.into(),
                corrected: false,
                invert: false,
                strokes: vec![],
            },
            ..Default::default()
        }
    }

    #[test]
    #[should_panic(expected = "not for want of a card")]
    fn a_card_that_fails_is_never_taken_for_a_machine_without_one() {
        crate::no_card(&revela_render::Error::Gpu("a broken shader".into()));
    }

    fn what_is_found_is_written_and_comes_back_the_same_when_the_photo_opens_again(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let file = || EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let (id, map) = work(of, &file(), &sent((45, 30)), &sent(SIZE), upper).unwrap();
        assert_eq!((map.width, map.height, map.values.len()), (90, 60, 5400));
        assert!(map.values[5 * 90 + 40] > 250 && map.values[55 * 90 + 40] < 5);
        let edits = Edits {
            masks: vec![
                found(of, &id),
                found(of, "0000000000000000"),
                found(of, "../a.jpg"),
                found(of, &id),
            ],
            ..Default::default()
        };
        file().save(&edits).unwrap();
        let read = file().load().unwrap().unwrap();
        assert_eq!(
            maps_of(&file(), &read, SIZE, false),
            [(id.clone(), map.clone())],
            "one map, though four masks name three"
        );
        // the same photo a few pixels smaller takes it, stretched; another photo's size does not
        let near = maps_of(&file(), &read, (89, 60), false);
        assert_eq!((near[0].1.width, near[0].1.values.len()), (89, 89 * 60));
        assert!(
            maps_of(&file(), &read, (60, 90), false).is_empty()
                && maps_of(&file(), &read, (900, 600), false).is_empty()
        );
    }

    fn the_edge_is_the_one_of_what_was_looked_for(of: Found) {
        let d = tempfile::tempdir().unwrap();
        // half a weight all over the lower half: a sky seen through branches, or the softness of hair
        let soft = |_: &Thumbnail| {
            Ok(Plane {
                width: 384,
                height: 384,
                values: (0..384 * 384)
                    .map(|i| if i / 384 < 192 { 1.0 } else { 0.5 })
                    .collect(),
            })
        };
        let (_, map) = work(
            of,
            &EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data")),
            &sent((45, 30)),
            &sent(SIZE),
            soft,
        )
        .unwrap();
        let low = map.values[55 * 90 + 40];
        match of {
            Found::Sky => assert!(low > 190, "the sky between branches is taken in: {low}"),
            Found::Person | Found::Subject => assert!(
                (120..=135).contains(&low),
                "hair stays as soft as it was told: {low}"
            ),
        }
    }

    fn a_map_is_of_the_photo_opened_the_way_it_was_found_and_of_no_other(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let file = EditsFile::new(&d.path().join("a.ARW"), &d.path().join("data"));
        // the lens correction may leave the size as it was: the two maps are of one size, and only the edits tell
        let save = |v: u8, moved: bool| {
            let map = Map {
                width: 90,
                height: 60,
                values: vec![v; 5400],
            };
            let id = file.save_map(&encode(&map).unwrap()).unwrap();
            let mut mask = found(of, &id);
            if let Shape::Map { corrected, .. } = &mut mask.shape {
                *corrected = moved;
            }
            ((id, Arc::new(map)), mask)
        };
        let ((plain, plain_mask), (moved, moved_mask)) = (save(9, false), save(200, true));
        let edits = Edits {
            masks: vec![plain_mask.clone(), moved_mask.clone()],
            ..Default::default()
        };
        file.save(&edits).unwrap();
        let read = file.load().unwrap().unwrap();
        assert_eq!(read, edits);
        let both = vec![plain.clone(), moved.clone()];
        for (way, map, good, bad) in [
            (false, &plain, &plain_mask, &moved_mask),
            (true, &moved, &moved_mask, &plain_mask),
        ] {
            // from the disk, as the export and the opening have them, and from those the window holds
            assert_eq!(maps_of(&file, &read, SIZE, way), std::slice::from_ref(map));
            assert_eq!(maps_for(&both, &read, way), std::slice::from_ref(map));
            assert!(!lacks(good, &both, way) && lacks(bad, &both, way) && lacks(good, &vec![], way));
        }
        assert!(
            !lacks(&Mask::default(), &vec![], false),
            "a mask with no map lacks none"
        );
        // what is said of the file: the masks by name, and not one that is hidden
        let mut said = edits.clone();
        (said.masks[0].name, said.masks[1].name) = ("Achada 1".into(), "Achada 2".into());
        assert_eq!(left_out(&Edits::default(), &both, true), None);
        let one = left_out(&said, &both, true).unwrap();
        assert!(one.contains("Achada 1,") && !one.contains("Achada 2"), "{one}");
        assert!(
            left_out(&said, &vec![], true)
                .unwrap()
                .contains("Achada 1, Achada 2")
        );
        said.masks[0].visible = false;
        assert_eq!(left_out(&said, &both, true), None);
        // nor does the card get the map of one: it may be hidden because the card refused it
        assert_eq!(maps_for(&both, &said, false), vec![]);
    }

    fn a_photo_of_a_batch_goes_out_with_its_mask_as_the_window_shows_it(of: Found) {
        let (tx, shown) = mpsc::channel();
        let window = match revela_render::Worker::start(move |d| tx.send(d.unwrap()).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        let batch = revela_render::Worker::start(|_| {}).unwrap();
        let d = tempfile::tempdir().unwrap();
        let (path, data) = (d.path().join("a.png"), d.path().join("data"));
        image::RgbImage::from_fn(90, 60, |x, y| image::Rgb([x as u8 + 60, y as u8 + 60, 90]))
            .save(&path)
            .unwrap();
        let file = EditsFile::new(&path, &data);
        let find = |look: fn(&Thumbnail) -> Result<Plane, Error>| {
            work(of, &file, &sent((45, 30)), &sent(SIZE), look).unwrap().0
        };
        let left = |_: &Thumbnail| {
            Ok(Plane {
                width: 384,
                height: 384,
                values: (0..384 * 384)
                    .map(|i| if i % 384 < 150 { 1.0 } else { 0.0 })
                    .collect(),
            })
        };
        let right = |_: &Thumbnail| {
            Ok(Plane {
                width: 384,
                height: 384,
                values: (0..384 * 384)
                    .map(|i| if i % 384 > 250 { 1.0 } else { 0.0 })
                    .collect(),
            })
        };
        let mask = |id: String, moved: bool, exposure: f32| {
            let mut m = found(of, &id);
            m.adjust.exposure = exposure;
            if let Shape::Map {
                corrected, strokes, ..
            } = &mut m.shape
            {
                *corrected = moved;
                strokes.push(revela_ajustes::Stroke {
                    points: vec![[0.7, 0.8]],
                    ..Default::default()
                });
            }
            m
        };
        // two masks that hold, one found in the photo opened the other way, and one whose file is not there
        let mut edits = Edits {
            masks: vec![
                mask(find(upper), false, 1.0),
                mask(find(left), false, -1.0),
                mask(find(right), true, 2.0),
                mask("0123456789abcdef".into(), false, 2.0),
            ],
            ..Default::default()
        };
        edits.crop.turns = 1;
        edits.lens.distortion = 0.4;
        let photo = revela_abrir::open(&path).unwrap();
        let held = maps_of(&file, &edits, photo.upright(), photo.points_moved());
        assert_eq!(held.len(), 2);
        window.set_photo(
            photo.width,
            photo.height,
            photo.orientation,
            photo.base_exposure,
            false,
            photo.rgb.clone(),
        );
        let mut pictures = vec![];
        for masks in [4, 2, 1, 0] {
            let edits = Edits {
                masks: edits.masks[..masks].to_vec(),
                ..edits.clone()
            };
            window.set_maps(maps_for(&held, &edits, photo.points_moved()));
            window.develop(revela_render::Request {
                edits: edits.clone(),
                max_w: 90,
                max_h: 90,
                serial: 1,
                view: revela_render::View::Edited,
                region: None,
                overlay: None,
            });
            let seen = shown.recv().unwrap();
            file.save(&edits).unwrap();
            let (out, _, without) =
                crate::export::develop(&batch, &data, None, &Default::default(), &path).unwrap();
            assert_eq!(
                without.is_some(),
                masks == 4,
                "what is left out is told, and only that: {without:?}"
            );
            assert_eq!((out.width, out.height), (seen.width, seen.height));
            let most = out
                .pixels
                .iter()
                .zip(&seen.pixels)
                .map(|(o, s)| ((*o as u32 + 128) / 257).abs_diff(*s as u32))
                .max()
                .unwrap();
            assert!(
                most <= 1,
                "{masks} masks: the file is {most} levels from the window"
            );
            pictures.push(seen.pixels);
        }
        assert!(
            pictures[0] == pictures[1],
            "a mask that cannot be shown does nothing"
        );
        assert!(
            pictures[1] != pictures[2] && pictures[2] != pictures[3],
            "and each of the others does something"
        );
    }

    #[test]
    fn a_test_program_that_used_the_card_ends_before_the_driver_is_taken_down() {
        revela_render::test_end::alone("found::tests::ends");
    }

    #[test]
    #[ignore = "run by a_test_program_that_used_the_card_ends_before_the_driver_is_taken_down"]
    fn ends() {
        revela_render::test_end::abort_if_the_driver_is_taken_down();
        if let Err(e) = revela_render::Worker::start(|_| {}) {
            crate::no_card(&e);
            // nothing was loaded to be taken down
            revela_render::test_end::leave_before_the_driver();
        }
    }

    #[test]
    fn a_search_no_longer_wanted_goes_no_further() {
        let unwanted = AtomicBool::new(true);
        let never = |_: &Thumbnail| -> Result<Plane, Error> { panic!("the card was asked") };
        assert_eq!(
            super::work(Found::Sky, &unwanted, &sent((45, 30)), &sent(SIZE), never).unwrap_err(),
            Failure::Photo
        );
        // told while the card works
        unwanted.store(false, Ordering::Relaxed);
        let told = |small: &Thumbnail| {
            unwanted.store(true, Ordering::Relaxed);
            upper(small)
        };
        assert_eq!(
            super::work(Found::Sky, &unwanted, &sent((45, 30)), &sent(SIZE), told).unwrap_err(),
            Failure::Photo
        );
    }

    fn a_file_with_the_right_name_that_is_not_a_map_is_none(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let file = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let good = encode(&Map {
            width: 90,
            height: 60,
            values: vec![9; 5400],
        })
        .unwrap();
        let mut colour = vec![];
        image::RgbImage::new(90, 60)
            .write_to(&mut std::io::Cursor::new(&mut colour), image::ImageFormat::Png)
            .unwrap();
        for bytes in [&b"not a picture"[..], b"", &good[..good.len() / 2], &colour] {
            let id = file.save_map(bytes).unwrap();
            assert!(
                maps_of(
                    &file,
                    &Edits {
                        masks: vec![found(of, &id)],
                        ..Default::default()
                    },
                    SIZE,
                    false
                )
                .is_empty()
            );
        }
        assert!(decode(&good, SIZE).is_some());
        // a picture that says it is larger, its header whole (the checksum too), is refused before any pixel
        let says = |w: u32, h: u32| {
            let mut bytes = good.clone();
            bytes[16..20].copy_from_slice(&w.to_be_bytes());
            bytes[20..24].copy_from_slice(&h.to_be_bytes());
            // CRC-32 of the chunk's name and data (the PNG specification, annex D)
            let crc = !bytes[12..29].iter().fold(!0u32, |c, b| {
                (0..8).fold(c ^ *b as u32, |c, _| {
                    if c & 1 == 1 {
                        0xedb8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    }
                })
            });
            bytes[29..33].copy_from_slice(&crc.to_be_bytes());
            bytes
        };
        assert_eq!(says(90, 60), good, "the checksum is the one the file had");
        assert_eq!(
            png(&says(9000, 6000)).into_dimensions().unwrap(),
            (9000, 6000),
            "the header is taken as good"
        );
        assert!(decode(&says(9000, 6000), SIZE).is_none());
        // so large that the decoder itself will not begin
        assert!(
            png(&says(0x7fff_ffff, 0x7fff_ffff)).into_dimensions().is_err()
                && decode(&says(0x7fff_ffff, 0x7fff_ffff), SIZE).is_none()
        );
        // and one that is larger and whole, which would decode
        let larger = encode(&Map {
            width: 270,
            height: 180,
            values: vec![9; 270 * 180],
        })
        .unwrap();
        assert!(decode(&larger, (270, 180)).is_some() && decode(&larger, SIZE).is_none());
    }

    fn when_it_cannot_be_done_each_reason_has_its_words_and_nothing_is_written(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let file = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let fails =
            |e: fn() -> Error| work(of, &file, &sent((45, 30)), &sent(SIZE), move |_| Err(e())).unwrap_err();
        assert_eq!(fails(|| Error::NoGpu("x".into())), Failure::NoCard);
        assert_eq!(
            fails(|| Error::File("sky.bin".into(), "x".into())),
            Failure::Files
        );
        assert_eq!(fails(|| Error::Gpu("out of memory".into())), Failure::Card);
        let nothing = |_: &Thumbnail| {
            Ok(Plane {
                width: 384,
                height: 384,
                values: vec![0.02; 384 * 384],
            })
        };
        assert_eq!(
            work(of, &file, &sent((45, 30)), &sent(SIZE), nothing).unwrap_err(),
            Failure::None
        );
        let (tx, rx) = mpsc::channel();
        drop(tx);
        assert_eq!(
            work(of, &file, &sent((45, 30)), &rx, upper).unwrap_err(),
            Failure::Card,
            "the render thread is gone"
        );
        assert_eq!(
            std::fs::read_dir(d.path()).unwrap().count(),
            0,
            "nothing was written"
        );
        // files that are not there, through the network's own door (it reads them before it asks for a card)
        let load = |folder: &std::path::Path| match of {
            Found::Sky => Sky::load(folder).map(|_| ()),
            Found::Person => Person::load(folder).map(|_| ()),
            Found::Subject => Subject::load(folder).map(|_| ()),
        };
        assert!(matches!(
            load(&d.path().join("none")).map_err(Failure::from),
            Err(Failure::Files)
        ));
        // no place takes the map: said, and nothing half written
        std::fs::write(d.path().join(".revela"), b"").unwrap();
        std::fs::write(d.path().join("data"), b"").unwrap();
        assert!(matches!(
            work(of, &file, &sent((45, 30)), &sent(SIZE), upper),
            Err(Failure::Save(_))
        ));
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 2);
        let mut all = [
            Failure::None,
            Failure::NoCard,
            Failure::Files,
            Failure::Card,
            Failure::Photo,
            Failure::Save("x".into()),
        ]
        .map(|f| f.say(of))
        .to_vec();
        if of == Found::Subject {
            assert_eq!(fails(|| Error::LittleMemory(900 << 20)), Failure::LittleMemory);
            all.push(Failure::LittleMemory.say(of));
        }
        let About {
            name,
            tip,
            looking,
            lens,
            gone,
            ..
        } = about(of);
        assert!(
            tip.starts_with(&name)
                && [&lens, &gone]
                    .iter()
                    .all(|t| t.contains(&format!("use {name} de novo")))
        );
        all.extend([name, tip, looking, lens, gone]);
        assert!(
            all.iter()
                .enumerate()
                .all(|(i, a)| !a.contains("sky.bin") && all[..i].iter().all(|b| a != b))
        );
        // each kind speaks of itself
        for (kind, word) in Found::ALL.into_iter().zip(["céu", "pessoa", "assunto"]) {
            assert!(
                all.iter()
                    .all(|a| a.to_lowercase().contains(word) == (kind == of)),
                "{all:#?}"
            );
        }
    }

    #[test]
    fn the_source_tree_has_the_networks_files() {
        for (of, name) in [
            (Found::Sky, "sky.param"),
            (Found::Sky, "sky.bin"),
            (Found::Person, "person.onnx"),
            (Found::Subject, "LICENSE"),
            (Found::Subject, "LICENSE-BIREFNET"),
        ] {
            assert!(
                folder(of).join(name).is_file(),
                "{}: {name}",
                folder(of).display()
            );
        }
        // the subject's network is too large for the source tree: its folder says how it is made
        if !folder(Found::Subject).join("subject.bin").is_file() {
            assert!(
                std::env::var_os("REVELA_TESTS_WITHOUT_SUBJECT").is_some(),
                "no subject.bin: {}",
                folder(Found::Subject).display()
            );
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!("skipped, the subject's network is not here\n"),
            );
        }
    }

    #[test]
    fn the_subject_is_off_until_it_is_turned_on_and_stays_as_it_was_left() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("revela").join("mascaras.toml");
        assert!(
            choice_file().ends_with("revela/mascaras.toml"),
            "the next version looks for it there"
        );
        assert!(!load_choice(&file), "off until the person says otherwise");
        for on in [true, false, true] {
            save_choice(&file, on).unwrap();
            assert_eq!(load_choice(&file), on);
        }
        std::fs::write(&file, "subject = perhaps").unwrap();
        assert!(!load_choice(&file), "a broken file is no choice");
    }
}
