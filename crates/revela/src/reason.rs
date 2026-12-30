//! Why something did not go, in the person's words: the lines under the sentence that says what did not. The text of a
//! library, which has no translation, comes last and says what it is.

use std::fmt::Display;
use std::io;
use std::path::Path;

use revela_ajustes::{LoadError, SaveError};

use crate::i18n::gettext;

/// The text of a library or of the language, as it is; of many lines, the first.
pub fn technical(text: impl Display) -> String {
    let text = text.to_string();
    gettext("Detalhe técnico: {}").replace("{}", text.trim().lines().next().unwrap_or_default())
}

/// `text` is of the system, or of a library: the system's says the number of its error, and the sentence of that number is
/// in the person's language, whatever else a library put around it.
fn told(text: &str) -> String {
    match number_in(text) {
        Some(n) => answered(&io::Error::from_raw_os_error(n)),
        None => technical(text),
    }
}

fn number_in(text: &str) -> Option<i32> {
    text.split_once(" (os error ")?.1.split_once(')')?.0.parse().ok()
}

fn answered(e: &io::Error) -> String {
    let said = e.to_string();
    let said = said
        .split(" (os error ")
        .next()
        .unwrap_or_default()
        .trim_end_matches('.');
    gettext("O sistema respondeu: {motivo}.").replace("{motivo}", said)
}

/// Of a file read or written.
pub fn of_the_system(e: &io::Error) -> String {
    match e.kind() {
        _ if e.raw_os_error().is_some() => answered(e),
        // only an export gives up so, see `export::reserve`
        io::ErrorKind::ResourceBusy => {
            gettext("Outra exportação está gravando neste mesmo lugar. Tente de novo em instantes.")
        }
        _ => told(&e.to_string()),
    }
}

fn with(sentence: String, path: &Path, why: &str) -> String {
    format!(
        "{}\n{}",
        sentence.replace("{path}", &path.to_string_lossy()),
        told(why)
    )
}

fn newer() -> String {
    gettext(
        "Os ajustes e as marcas desta foto foram gravados por uma versão mais nova do Revela. Atualize o Revela para usá-los.",
    )
}

/// Why the edits of a photo were not read.
pub fn of_the_edits(e: &LoadError) -> String {
    match e {
        LoadError::Newer { .. } => newer(),
        LoadError::Unreadable { reason, .. } => format!(
            "{}\n{}",
            gettext("O arquivo de ajustes desta foto está danificado."),
            technical(reason)
        ),
        LoadError::NotReached { path, reason } => {
            with(gettext("Arquivo que não pôde ser lido: {path}"), path, reason)
        }
    }
}

/// Why the edits, the marks or a mask of a photo were not written.
pub fn of_a_write(e: &SaveError) -> String {
    match e {
        SaveError::Newer { .. } => newer(),
        SaveError::NotRead { .. } => gettext(
            "Os ajustes guardados não puderam ser lidos quando a foto foi aberta. Abra a foto de novo.",
        ),
        SaveError::Io { path, reason } => {
            with(gettext("Arquivo que não pôde ser gravado: {path}"), path, reason)
        }
        SaveError::Kept { why, .. } => of_a_write(why),
        // told by the line under the views, not by a reason
        SaveError::Overtaken { .. } | SaveError::Swapped { .. } => technical(e),
    }
}

/// Why a photo does not open.
pub fn of_a_photo(e: &revela_abrir::Error) -> String {
    match e {
        revela_abrir::Error::NotAPhoto => gettext("Este arquivo não é uma foto que o Revela saiba abrir."),
        revela_abrir::Error::RawNotDeveloped { reason, .. } => {
            format!("{}\n{}", gettext("Este RAW não pode ser revelado."), told(reason))
        }
        revela_abrir::Error::Common(text) if number_in(text).is_some() => told(text),
        revela_abrir::Error::Common(text) => format!(
            "{}\n{}",
            gettext("O arquivo da foto pode estar danificado ou incompleto."),
            technical(text)
        ),
    }
}

/// Of a folder whose photos were not looked for: the whole sentence.
pub fn of_a_folder(e: &io::Error) -> String {
    format!(
        "{}\n{}",
        gettext("Não foi possível ler esta pasta."),
        of_the_system(e)
    )
}

/// Why a RAW shows only the picture that comes in it, under the sentence that says so.
pub fn of_a_raw(reason: &str) -> String {
    told(reason)
}

/// What the card's library said, when it said anything.
pub fn of_the_card(e: &revela_render::Error) -> Option<String> {
    match e {
        revela_render::Error::NoGpu(text) | revela_render::Error::Gpu(text) => Some(technical(text)),
        revela_render::Error::Lost => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_s_sentence_has_no_number_and_no_words_of_a_library() {
        let full = io::Error::from_raw_os_error(28).to_string();
        let sentence = full.strip_suffix(" (os error 28)").unwrap();
        let wanted = format!("O sistema respondeu: {sentence}.");
        assert_eq!(told(&full), wanted);
        assert_eq!(told(&format!("I/O error: {full}")), wanted);
        assert_eq!(of_the_system(&io::Error::from_raw_os_error(28)), wanted);
        assert_eq!(
            of_the_system(&io::Error::other(io::Error::from_raw_os_error(28))),
            wanted
        );
        // the system's own answer that something is busy is of the disk, not of another export
        assert!(of_the_system(&io::Error::from_raw_os_error(16)).starts_with("O sistema respondeu: "));
    }

    #[test]
    fn the_text_of_a_library_says_what_it_is() {
        assert_eq!(told("no linear output"), "Detalhe técnico: no linear output");
        assert_eq!(
            technical("TOML parse error at line 1, column 5\n  |\n1 | not of ours\n"),
            "Detalhe técnico: TOML parse error at line 1, column 5"
        );
        let raw = revela_abrir::Error::RawNotDeveloped {
            reason: "no linear output".into(),
            preview: None,
        };
        assert_eq!(
            of_a_photo(&raw),
            "Este RAW não pode ser revelado.\nDetalhe técnico: no linear output"
        );
        // the thread that draws ended in the middle of the work
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        drop(tx);
        assert_eq!(
            technical(rx.recv().unwrap_err()),
            "Detalhe técnico: receiving on a closed channel"
        );
        assert_eq!(
            told("a photo (os error x)"),
            "Detalhe técnico: a photo (os error x)"
        );
    }
}
