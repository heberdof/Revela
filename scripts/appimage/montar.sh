#!/bin/sh
# Runs inside the image of scripts/appimage/Dockerfile (scripts/appimage.sh starts it): builds Revela from
# /src and puts Revela-<version>-x86_64.AppImage in /out, with the runtime /runtime.
#
# What goes inside: the program, GTK and what it was compiled with (/opt/revela), Ubuntu's libheif with its
# HEVC decoder (the HEIC photos of phones), every library these link, the Adwaita icons, the settings schemas
# the translations and the networks of the masks. What stays the computer's own, because its graphics drivers link it too and a copy
# older than the computer's would break them, or because it carries the computer's own configuration: the C
# and C++ libraries, the graphics libraries (libGL, libEGL, libgbm, libdrm, and the Vulkan loader, which
# Revela opens at run time to reach the graphics card), zlib, zstd, expat, fontconfig, FreeType and the X11
# client libraries the graphics drivers use.
set -eu

version=$(sed -n 's/^version = "\(.*\)"/\1/p' /src/Cargo.toml | head -1)
work=$(mktemp -d)
cp -a /src/. "$work/src"
cd "$work/src"
# Little CMS from the copy inside lcms2-sys, built in: the AppImage then carries no liblcms2 of its own
LCMS2_STATIC=1 CARGO_TARGET_DIR="$work/target" cargo build --release --locked -p revela

app="$work/Revela.AppDir"
heif=/usr/lib/x86_64-linux-gnu/libheif/plugins
mkdir -p "$app/usr/bin" "$app/usr/lib/libheif/plugins" "$app/usr/share/glib-2.0/schemas" \
  "$app/usr/share/icons" "$app/usr/share/applications" "$app/usr/share/metainfo" "$app/usr/lib/gio/modules"
install -m755 "$work/target/release/revela" "$app/usr/bin/"
for po in po/*.po; do
  lang=$(basename "$po" .po)
  mkdir -p "$app/usr/share/locale/$lang/LC_MESSAGES"
  msgfmt -o "$app/usr/share/locale/$lang/LC_MESSAGES/revela.mo" "$po"
done

# libheif finds its decoders as plugins at run time: the HEVC one, which HEIC needs
for plugin in "$heif"/*.so; do
  cp -L "$plugin" "$app/usr/lib/libheif/plugins/"; echo "$plugin" >> "$work/origins"
done

kept_out='^(ld-linux.*|libc|libm|libdl|libpthread|librt|libresolv|libutil|libanl|libmvec|libnss_.*|libstdc\+\+|libgcc_s|libGL.*|libEGL|libOpenGL|libgbm|libdrm.*|libvulkan|libz|libzstd|libexpat|libfontconfig|libfreetype|libX11|libX11-xcb|libxcb|libxcb-(dri2|dri3|glx|present|randr|shm|sync|xfixes)|libxshmfence|libXau|libXdmcp)\.so'
{ echo "$app/usr/bin/revela"; ls "$app"/usr/lib/libheif/plugins/*.so; } |
  while read -r elf; do ldd "$elf" | awk '$2 == "=>" && $3 ~ /^\// { print $3 }'; done | sort -u |
  while read -r lib; do
    basename "$lib" | grep -Eq "$kept_out" || { cp -L --update=none "$lib" "$app/usr/lib/"; echo "$lib" >> "$work/origins"; }
  done

# GTK's settings schemas and the computer-independent data: the icons, the desktop file, Revela's icon
cp /opt/revela/share/glib-2.0/schemas/*.xml "$app/usr/share/glib-2.0/schemas/"
glib-compile-schemas "$app/usr/share/glib-2.0/schemas"
cp -a /usr/share/icons/Adwaita /usr/share/icons/hicolor "$app/usr/share/icons/"
install -Dm644 data/icons/hicolor/scalable/apps/org.koema.Revela.svg -t "$app/usr/share/icons/hicolor/scalable/apps"
install -Dm644 data/icons/hicolor/symbolic/apps/org.koema.Revela-symbolic.svg -t "$app/usr/share/icons/hicolor/symbolic/apps"
install -m644 data/org.koema.Revela.desktop "$app/usr/share/applications/"
install -m644 data/org.koema.Revela.metainfo.xml "$app/usr/share/metainfo/"
cp data/org.koema.Revela.desktop data/icons/hicolor/scalable/apps/org.koema.Revela.svg "$app/"
cp data/icons/hicolor/scalable/apps/org.koema.Revela.svg "$app/.DirIcon"
# the networks of the Sky, Person and Subject masks, each with its licence files beside it
for net in sky person subject; do
  install -Dm644 "data/masks/$net"/* -t "$app/usr/share/revela/masks/$net"
done
install -Dm644 LICENSE -t "$app/usr/share/licenses/revela"

# The licences of everything inside, in usr/share/licenses: what was compiled in the base (/opt/revela),
# Rust's standard library, every crate built into the program, and the copyright file of each Ubuntu package
# a file inside comes from. A file inside with no known origin stops the build.
lic="$app/usr/share/licenses"
cp -a /opt/revela/share/licenses/. "$lic/"
mkdir -p "$lic/rust" && cp -a /opt/rust/share/doc/rust/COPYRIGHT-library.html /opt/rust/share/doc/rust/licenses "$lic/rust/"
python3 - "$lic/revela/crates" <<'PY'
import glob, os, shutil, subprocess, sys, tomllib
out = sys.argv[1]
tree = subprocess.run(["cargo", "tree", "-p", "revela", "-e", "normal", "--prefix", "none", "--locked"],
                      check=True, capture_output=True, text=True).stdout.splitlines()
built = {tuple(line.split()[:2]) for line in tree if line.strip() and "(/" not in line}
home = os.environ.get("CARGO_HOME", os.path.expanduser("~/.cargo"))
missing = []
for name, version in sorted(built):
    folders = glob.glob(os.path.join(home, "registry", "src", "*", name + "-" + version[1:]))
    if not folders:
        sys.exit("no source folder for the crate " + name + " " + version)
    folder = folders[0]
    with open(os.path.join(folder, "Cargo.toml"), "rb") as f:
        expression = tomllib.load(f).get("package", {}).get("license", "")
    # vendor/: the licence of C code a crate builds in, as lcms2-sys does with Little CMS
    texts = [f for pattern in ("LICENSE*", "LICENCE*", "COPYING*", "NOTICE*", "UNLICENSE*", "license*", "vendor/LICENSE*")
             for f in glob.glob(os.path.join(folder, pattern)) if os.path.isfile(f)]
    target = os.path.join(out, name + "-" + version[1:])
    os.makedirs(target, exist_ok=True)
    with open(os.path.join(target, "LICENSE-EXPRESSION"), "w") as f:
        f.write(str(expression) + "\n")
    for text in texts:
        shutil.copy(text, target)
    if not texts:
        missing.append(name + " " + version + " (" + str(expression) + ")")
print(len(built), "crates; with no licence text of their own (the expression is kept; the texts are in usr/share/licenses/rust/licenses):")
for line in missing:
    print("  " + line)
PY
{ cat "$work/origins"; echo /usr/share/icons/Adwaita/index.theme; echo /usr/share/icons/hicolor/index.theme; } | sort -u |
  while read -r file; do
    real=$(readlink -f "$file")
    case "$real" in /opt/revela/*) continue ;; esac
    owner=$(dpkg -S "$real" 2>/dev/null || dpkg -S "${real#/usr}" 2>/dev/null || dpkg -S "$file" 2>/dev/null) ||
      { echo "no known origin, so no licence: $file" >&2; touch "$work/no-origin"; continue; }
    echo "$owner" | head -1 | cut -d: -f1
  done | sort -u > "$work/packages"
[ ! -e "$work/no-origin" ] || exit 1
while read -r package; do
  install -Dm644 "/usr/share/doc/$package/copyright" "$lic/ubuntu/$package/copyright"
done < "$work/packages"
echo "$(wc -l < "$work/packages") Ubuntu packages, $(ls /opt/revela/share/licenses | wc -l) compiled in the base"

# the start: what is inside first
cat > "$app/AppRun" <<'EOF'
#!/bin/sh
# shortcut: LD_LIBRARY_PATH reaches the programs Revela starts too; a library path written into the
# binaries (patchelf) instead, if one of them breaks
here=$(dirname "$(readlink -f "$0")")
export LD_LIBRARY_PATH="$here/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export LIBHEIF_PLUGIN_PATH="$here/usr/lib/libheif/plugins"
export GSETTINGS_SCHEMA_DIR="$here/usr/share/glib-2.0/schemas"
export GIO_MODULE_DIR="$here/usr/lib/gio/modules"
export XDG_DATA_DIRS="$here/usr/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
export REVELA_LOCALEDIR="$here/usr/share/locale"
exec "$here/usr/bin/revela" "$@"
EOF
chmod 755 "$app/AppRun"

mksquashfs "$app" "$work/revela.squashfs" -root-owned -noappend -comp zstd -quiet
image="/out/Revela-$version-x86_64.AppImage"
cat /runtime "$work/revela.squashfs" > "$image"
chmod 755 "$image"
rm -rf "$work"
echo "$image"
