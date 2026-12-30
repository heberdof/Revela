#!/bin/sh
# Rebuilds po/revela.pot from the sources and merges it into every language in po/LINGUAS. The
# names of the looks and of their families live in data, not in gettext calls, and a few of the masks' bars
# are named in tuples: they are written out as calls first, so xgettext sees them too.
set -eu
cd "$(dirname "$0")/.."
names=crates/revela-ajustes/looks-names.rs
trap 'rm -f "$names"' EXIT
{
    sed -n 's/^name = \("[^"]*"\)$/gettext(\1);/p' crates/revela-ajustes/looks.toml
    sed -n 's/^    ("[^"]*", \("[^"]*"\)),$/gettext(\1);/p' crates/revela-ajustes/src/looks.rs
    # the masks' bars are named in tuples the code translates later, so xgettext does not see them
    sed -n 's/^ *(\{0,1\}"\(De\|Até\|Ruído\)",.*/gettext("\1");/p' crates/revela/src/masks_tool.rs
} > "$names"
xgettext --language=Rust --keyword=gettext --keyword=ngettext:1,2 --keyword=pgettext:1c,2 --from-code=UTF-8 \
    --add-location=file --package-name=revela \
    --output=po/revela.pot crates/revela/src/*.rs "$names"
# our own header instead of the template's placeholders
sed -i -e '1,4c\
# The messages of Revela, in Portuguese (Brazil), the language they are written in.\
# This file is distributed under the same license as Revela (GPL-3.0-or-later).' \
    -e '/^#, fuzzy$/d' \
    -e '/^#, rust-format$/d' \
    -e 's/^"Last-Translator: FULL NAME <[^>]*>\\n"$/"Last-Translator: Revela\\n"/' \
    -e 's/^"Language-Team: LANGUAGE <[^>]*>\\n"$/"Language-Team: Revela\\n"/' po/revela.pot
for lang in $(cat po/LINGUAS); do
    msgmerge --update --backup=none --quiet --no-fuzzy-matching "po/$lang.po" po/revela.pot
    # the {name} marks are swapped in by the code (replace), not by format!: no rust-format flag
    sed -i '/^#, rust-format$/d' "po/$lang.po"
done
