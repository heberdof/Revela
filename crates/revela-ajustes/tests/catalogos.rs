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
    if context.is_empty() { id.to_owned() } else { format!("{context}\u{4}{id}") }
}

/// Reads a .po or .pot file into key (see [`key`]) -> entry, without the header.
/// shortcut: no plurals, the code uses none; add them when it does.
fn read_po(path: &Path) -> BTreeMap<String, Entry> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut map = BTreeMap::new();
    let (mut id, mut s, mut fuzzy) = (String::new(), String::new(), false);
    let mut context = String::new();
    let mut in_str = false;
    let mut flush = |context: &mut String, id: &mut String, s: &mut String, fuzzy: &mut bool| {
        if !id.is_empty() {
            map.insert(key(context, id), Entry { msgstr: std::mem::take(s), fuzzy: *fuzzy });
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
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            s.push_str(&unescape(&rest[1..rest.len() - 1]));
            in_str = true;
        } else if line.starts_with('"') {
            let piece = unescape(&line[1..line.len() - 1]);
            if in_str { s.push_str(&piece) } else { id.push_str(&piece) }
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

/// Every text passed as string literals straight to `gettext(` or `pgettext(` in the given
/// source, as a key (see [`key`]).
fn source_texts(src: &str) -> Vec<String> {
    let mut found = Vec::new();
    for call in ["gettext(", "pgettext("] {
        for (at, _) in src.match_indices(call) {
            if src[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let Some((first, rest)) = literal(&src[at + call.len()..]) else { continue };
            if call == "gettext(" {
                found.push(first);
            } else if let Some((id, _)) = rest.trim_start().strip_prefix(',').and_then(literal) {
                found.push(key(&first, &id));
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
    let names = revela_ajustes::looks().iter().map(|l| l.name.as_str()).chain(revela_ajustes::FAMILIES.iter().map(|(_, n)| *n));
    for name in names {
        if !pot.contains_key(name) {
            problems.push(format!("looks: not in the template {name:?}"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn placeholder_check_catches_a_difference() {
    assert_eq!(placeholders("a {x} b {}"), placeholders("{} {x}"));
    assert_ne!(placeholders("{x}"), placeholders("{y}"));
}
