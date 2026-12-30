//! The translation catalogs stay in step with the template and the source:
//! every text is in every language, translated, not fuzzy, with the same `{…}` placeholders.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

struct Entry {
    msgstr: String,
    fuzzy: bool,
}

/// The key of a text with a context, as gettext itself joins them.
fn key(context: &str, id: &str) -> String {
    if context.is_empty() {
        id.to_owned()
    } else {
        format!("{context}\u{4}{id}")
    }
}

/// Reads a .po or .pot file into key (see [`key`]) -> entry, without the header.
/// A text with a plural is two: the singular with `msgstr[0]` and the plural with `msgstr[1]`, as our languages have it.
fn read_po(path: &Path) -> BTreeMap<String, Entry> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut map = BTreeMap::new();
    let (mut id, mut s, mut fuzzy) = (String::new(), String::new(), false);
    let mut context = String::new();
    let mut in_str = false;
    // the plural, and whether the lines that go on are of it
    let (mut plural, mut in_plural) = (String::new(), false);
    let mut flush = |context: &mut String, id: &mut String, s: &mut String, fuzzy: &mut bool| {
        if !id.is_empty() {
            map.insert(
                key(context, id),
                Entry {
                    msgstr: std::mem::take(s),
                    fuzzy: *fuzzy,
                },
            );
        }
        context.clear();
        id.clear();
        s.clear();
        *fuzzy = false;
    };
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("msgctxt ") {
            if in_str {
                flush(&mut context, &mut id, &mut s, &mut fuzzy);
            }
            context.push_str(&unescape(&rest[1..rest.len() - 1]));
            in_str = false;
        } else if let Some(rest) = line.strip_prefix("msgid ") {
            // Entries normally end at a blank line; only flush here if one did not.
            if in_str {
                flush(&mut context, &mut id, &mut s, &mut fuzzy);
            }
            id.push_str(&unescape(&rest[1..rest.len() - 1]));
            in_str = false;
        } else if let Some(rest) = line.strip_prefix("msgid_plural ") {
            plural = unescape(&rest[1..rest.len() - 1]);
            in_plural = true;
        } else if let Some(rest) = line.strip_prefix("msgstr[1] ") {
            let was = fuzzy;
            flush(&mut context, &mut id, &mut s, &mut fuzzy);
            (id, fuzzy) = (std::mem::take(&mut plural), was);
            s.push_str(&unescape(&rest[1..rest.len() - 1]));
        } else if let Some(rest) = line
            .strip_prefix("msgstr ")
            .or_else(|| line.strip_prefix("msgstr[0] "))
        {
            s.push_str(&unescape(&rest[1..rest.len() - 1]));
            (in_str, in_plural) = (true, false);
        } else if line.starts_with('"') {
            let piece = unescape(&line[1..line.len() - 1]);
            let of = if in_str {
                &mut s
            } else if in_plural {
                &mut plural
            } else {
                &mut id
            };
            of.push_str(&piece);
        } else if line.starts_with("#,") && line.contains("fuzzy") {
            // The flag line comes before the msgid it marks; keep it across the flush.
            fuzzy = true;
        } else if line.is_empty() {
            flush(&mut context, &mut id, &mut s, &mut fuzzy);
            in_str = false;
        }
    }
    flush(&mut context, &mut id, &mut s, &mut fuzzy);
    map
}

fn placeholders(s: &str) -> Vec<String> {
    let mut v = Vec::new();
    let mut cur: Option<String> = None;
    for c in s.chars() {
        match (c, &mut cur) {
            ('{', None) => cur = Some(String::new()),
            ('}', Some(_)) => v.push(cur.take().unwrap()),
            (c, Some(p)) => p.push(c),
            _ => {}
        }
    }
    v.sort();
    v
}

/// Every text passed as string literals straight to `gettext(`, `ngettext(` or `pgettext(` in the given
/// source, as a key (see [`key`]).
fn source_texts(src: &str) -> Vec<String> {
    let mut found = Vec::new();
    for call in ["gettext(", "ngettext(", "pgettext("] {
        for (at, _) in src.match_indices(call) {
            if src[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
            {
                continue;
            }
            let Some((first, rest)) = literal(&src[at + call.len()..]) else {
                continue;
            };
            if call == "gettext(" {
                found.push(first);
            } else if let Some((id, _)) = rest.trim_start().strip_prefix(',').and_then(literal) {
                if call == "ngettext(" {
                    found.extend([first, id])
                } else {
                    found.push(key(&first, &id))
                }
            }
        }
    }
    found
}

/// The string literal at the start of `src` (after spaces), and what follows it.
fn literal(src: &str) -> Option<(String, &str)> {
    {
        let rest = src.trim_start();
        let rest = rest.strip_prefix('"')?;
        let mut lit = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => lit.push('\n'),
                    Some('t') => lit.push('\t'),
                    // A backslash before a newline skips the newline and the next line's indent.
                    Some('\n') => {
                        let tail = chars.as_str();
                        chars = tail.trim_start().chars();
                    }
                    Some(o) => lit.push(o),
                    None => {}
                },
                c => lit.push(c),
            }
        }
        Some((lit, chars.as_str()))
    }
}

/// Our own choice of words, the same in every program of the system: the computer is «equipo», and «video» has no accent.
#[test]
fn the_spanish_has_one_word_for_the_computer_and_for_video() {
    let others = [
        "ordenador",
        "ordenadores",
        "computador",
        "computadores",
        "computadora",
        "computadoras",
        "vídeo",
        "vídeos",
    ];
    let other = |text: &str| {
        text.to_lowercase()
            .split(|c: char| !c.is_alphabetic())
            .any(|word| others.contains(&word))
    };
    assert!(other("Este Ordenador.") && other("un vídeo") && !other("este equipo, un video ordenado"));
    let found: Vec<_> = read_po(&root().join("po/es.po"))
        .into_values()
        .map(|e| e.msgstr)
        .filter(|text| other(text))
        .collect();
    assert!(found.is_empty(), "{}", found.join("\n"));
}

#[test]
fn catalogs_match_template_and_source() {
    let po = root().join("po");
    let pot = read_po(&po.join("revela.pot"));
    let langs = fs::read_to_string(po.join("LINGUAS")).unwrap();
    let mut problems = Vec::new();

    for lang in langs.split_whitespace() {
        let cat = read_po(&po.join(format!("{lang}.po")));
        for id in pot.keys() {
            match cat.get(id) {
                None => problems.push(format!("{lang}: missing {id:?}")),
                Some(e) if e.msgstr.is_empty() => problems.push(format!("{lang}: empty {id:?}")),
                Some(e) if e.fuzzy => problems.push(format!("{lang}: fuzzy {id:?}")),
                Some(e) if placeholders(id) != placeholders(&e.msgstr) => {
                    problems.push(format!("{lang}: placeholders differ in {id:?}"))
                }
                _ => {}
            }
        }
        for id in cat.keys().filter(|id| !pot.contains_key(*id)) {
            problems.push(format!("{lang}: not in the template {id:?}"));
        }
    }

    let mut files: Vec<_> = fs::read_dir(root().join("crates/revela/src"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .collect();
    files.sort();
    let mut total = 0;
    for f in files {
        for text in source_texts(&fs::read_to_string(&f).unwrap()) {
            total += 1;
            if !pot.contains_key(&text) {
                problems.push(format!("{}: not in the template {text:?}", f.display()));
            }
        }
    }
    assert!(total > 50, "the source scan found only {total} texts");
    // The names that live in data: the looks' and their families'.
    let names = revela_ajustes::looks()
        .iter()
        .map(|l| l.name.as_str())
        .chain(revela_ajustes::FAMILIES.iter().map(|(_, n)| *n));
    for name in names {
        if !pot.contains_key(name) {
            problems.push(format!("looks: not in the template {name:?}"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// One photo and several, in the three languages; in Portuguese the text of the code is the one shown.
#[test]
fn photos_that_could_not_be_written_agree_with_their_number() {
    let (one, many) = ("{n} não pôde ser gravada.", "{n} não puderam ser gravadas.");
    assert!(
        source_texts(&fs::read_to_string(root().join("crates/revela/src/copy.rs")).unwrap())
            .windows(2)
            .any(|t| t == [one, many])
    );
    for (lang, said) in [
        ("en", ["{n} could not be written."; 2]),
        ("es", ["{n} no se pudo guardar.", "{n} no se pudieron guardar."]),
    ] {
        let file = root().join(format!("po/{lang}.po"));
        assert!(
            fs::read_to_string(&file).unwrap().contains("plural=(n != 1);"),
            "{lang}"
        );
        let po = read_po(&file);
        assert_eq!([one, many].map(|t| po[t].msgstr.as_str()), said, "{lang}");
    }
}

#[test]
fn placeholder_check_catches_a_difference() {
    assert_eq!(placeholders("a {x} b {}"), placeholders("{} {x}"));
    assert_ne!(placeholders("{x}"), placeholders("{y}"));
}

/// Forms that only address the reader formally: «usted», and the imperatives of «usted» of the verbs these sentences
/// have or are likely to have, alone or with their pronoun. The reader is «tú».
const FORMAL: &str = "usted ustedes abra ábrala ábralo acepte acerque active actívelo actualice actualícelo añada añádala apague \
    aplique arrastre borre bórrela busque cambie cierre compruebe confirme copie corrija deje déjela descargue desactive \
    dibuje elija elimine escoja escriba espere exporte expórtela gire guarde haga indique instale instálelo intente \
    inténtelo introduzca libere mantenga marque mire mueva pegue pida pinte ponga presione pruebe pulse quite recorte \
    reinicie repita revise seleccione siga suelte toque use vaya vea vuelva";

/// «puede» is far more often of something else, or of nobody.
const FORMAL_PHRASES: [&str; 2] = ["puede seguir", "quiere"];

/// The words of the list that are not said to the reader, each with its sentence.
const NOT_THE_READER: [(&str, &str); 3] = [
    ("recorte", "Recorte y enderezado"),
    ("recorte", "Aviso de recorte"),
    ("toque", "Cuánto agrega cada toque del pincel"),
];

#[test]
fn the_spanish_addresses_the_person_as_tu() {
    let formal: Vec<&str> = FORMAL.split_whitespace().collect();
    let mut used = [false; NOT_THE_READER.len()];
    let (mut found, mut sentences) = (String::new(), 0);
    for text in read_po(&root().join("po/es.po")).into_values().map(|e| e.msgstr) {
        let lower = text.to_lowercase();
        let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).collect();
        let phrases = FORMAL_PHRASES.into_iter().filter(|p| words.join(" ").contains(p));
        let hits: Vec<_> = words
            .iter()
            .copied()
            .filter(|w| formal.contains(w))
            .chain(phrases)
            .collect();
        let left: Vec<_> = hits
            .into_iter()
            .filter(
                |hit| match NOT_THE_READER.iter().position(|of| *of == (*hit, &text)) {
                    Some(n) => {
                        used[n] = true;
                        false
                    }
                    None => true,
                },
            )
            .collect();
        if !left.is_empty() {
            sentences += 1;
            found += &format!("\n{}: {text}", left.join(", "));
        }
    }
    assert!(found.is_empty(), "{sentences} sentences in «usted»:{found}");
    assert!(
        used.iter().all(|u| *u),
        "an exception that no sentence needs any more: {used:?}"
    );
}
