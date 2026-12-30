#!/usr/bin/env python3
"""scripts/names.py <Revela AppImage or program>

Reads, as a screen reader does, the items of Revela's two menus (the window's, and the one of the right button on a photo)
in the three languages, and ends with 1 when one has no name or another name than the catalogues of this tree give it. For
each AppImage, before it is published: it brings a GTK of its own, and that of 0.5.0 (4.22) told no name at all.
A program outside a package needs REVELA_LOCALEDIR, the folder of its catalogues. It ends with 2, and
another sentence, when the names could not be read and none was found wrong before that. --needs says what is missing for
the reading, and --check tries the judge on a tree made up here, as every run does first.

Everything is private and in memory: the home folder, the buses, and the display (kwin_wayland --virtual), whose pointer is
moved through libei. Needs: kwin_wayland, dbus-daemon, at-spi2-core and its typelib, python-gobject,
libei, and the locales pt_BR.UTF-8 and en_US.UTF-8."""
import ctypes, locale, os, re, shutil, signal, struct, subprocess, sys, tempfile, time, zlib

HERE = os.path.dirname(os.path.abspath(__file__))
WINDOW = ["Copiar ajustes…", "Colar ajustes", "Guardar como predefinição…", "Prova de papel…", "Prova de papel",
          "Máscara Assunto", "Sobre o Revela"]
STARS = ["Sem estrelas", "★", "★★", "★★★", "★★★★", "★★★★★"]
COLOURS = ["Vermelho", "Amarelo", "Verde", "Azul", "Roxo", "Sem etiqueta"]
PHOTO = ["Abrir em Revelar", "Estrelas", "Escolher", "Rejeitar", "Tirar a marca", "Etiqueta de cor"]
LANGUAGES = {"pt": "pt_BR.UTF-8", "en": "en_US.UTF-8", "es": "en_US.UTF-8"}
NOTHING, NAMELESS = "no item was found", "an item with no name"
WRONG = 10  # how the inner process ends when a name is wrong, which no crash does
WIDE, TALL = 1400, 900  # the size Revela opens with: its window takes the whole display


def walk(node):
    yield node
    for i in range(node.get_child_count()):
        child = node.get_child_at_index(i)
        if child:
            yield from walk(child)


def items(root):
    """The names of the menu items under `root`, in their order."""
    return [n.get_name() or "" for n in walk(root) if "menu item" in n.get_role_name()]


def faults(told, wanted):
    if not told:
        return [NOTHING]
    wrong = [f"{NAMELESS}, in the place of {w!r}" if not t else f"{t!r} and not {w!r}" for t, w in zip(told, wanted) if t != w]
    if len(told) != len(wanted):
        wrong.append(f"{len(told)} items and not {len(wanted)}")
    return wrong


def check():
    class Node:
        def __init__(self, role, name="", *under):
            self.role, self.name, self.under = role, name, under
        get_role_name = lambda self: self.role
        get_name = lambda self: self.name
        get_child_count = lambda self: len(self.under)
        get_child_at_index = lambda self, i: self.under[i]
    menu = lambda *names: Node("frame", "Revela", Node("menu", "", *[Node("check menu item" if n == "b" else "menu item", n, Node("label", "x")) for n in names]))
    for names, good in [(["a", "b"], True), (["a", ""], False), (["", ""], False), (["b", "a"], False), (["a"], False), (["a", "b", "c"], False), ([], False)]:
        assert (not faults(items(menu(*names)), ["a", "b"])) == good, names


def catalogue(language):
    """What each Portuguese text is in `language`."""
    if language == "pt":
        return lambda text: text
    whole = open(f"{HERE}/../po/{language}.po", encoding="utf-8").read()
    joined = lambda lines: "".join(re.findall(r'"(.*)"', lines)).replace('\\"', '"')
    pairs = re.findall(r'^msgid ((?:".*"\n)+)msgstr ((?:".*"\n?)+)', whole, re.M)
    texts = {joined(i): joined(s) for i, s in pairs}
    return lambda text: text if text.startswith("★") else texts[text]


def picture(path):
    row = b"\0" + b"\x90\x70\x50" * 300
    part = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + part(b"IHDR", struct.pack(">IIBBBBB", 300, 200, 8, 2, 0, 0, 0)) + part(b"IDAT", zlib.compress(row * 200)) + part(b"IEND", b""))


def wait(seconds, what):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        found = what()
        if found:
            return found
        time.sleep(0.1)


class Pointer:
    """The pointer of the private display."""
    BUTTON, POINTER_ABSOLUTE, RIGHT = 1 << 5, 1 << 1, 0x111

    def __init__(self, bus):
        from gi.repository import Gio, GLib
        self.bus = bus  # the display takes the pointer back once its asker leaves the bus
        self.ei = ei = ctypes.CDLL("libei.so.1")
        for name in ["ei_new_sender", "ei_get_event", "ei_event_get_seat", "ei_event_get_device", "ei_device_ref"]:
            getattr(ei, name).restype = ctypes.c_void_p
        ei.ei_now.restype = ctypes.c_uint64
        reply, fds = bus.call_with_unix_fd_list_sync("org.kde.KWin", "/org/kde/KWin/EIS/RemoteDesktop", "org.kde.KWin.EIS.RemoteDesktop",
                                                     "connectToEIS", GLib.Variant("(i)", (2,)), None, Gio.DBusCallFlags.NONE, 5000, None, None)
        self.fd = fds.get(reply.unpack()[0])
        self.context, self.device = ctypes.c_void_p(ei.ei_new_sender(None)), None
        ei.ei_setup_backend_fd(self.context, self.fd)
        if not wait(10, self.ready):
            raise RuntimeError("the display gave no pointer")

    def ready(self):
        ei = self.ei
        ei.ei_dispatch(self.context)
        while event := ei.ei_get_event(self.context):
            event = ctypes.c_void_p(event)
            kind = ei.ei_event_get_type(event)
            if kind == 3:  # a seat
                ei.ei_seat_bind_capabilities(ctypes.c_void_p(ei.ei_event_get_seat(event)), ctypes.c_int(self.POINTER_ABSOLUTE), ctypes.c_int(self.BUTTON), None)
            elif kind == 8:  # a device goes on
                device = ctypes.c_void_p(ei.ei_event_get_device(event))
                if ei.ei_device_has_capability(device, self.POINTER_ABSOLUTE):
                    self.device = ctypes.c_void_p(ei.ei_device_ref(device))
            ei.ei_event_unref(event)
        return self.device

    def right_click(self, x, y):
        ei, d = self.ei, self.device
        frame = lambda: (ei.ei_device_frame(d, ctypes.c_uint64(ei.ei_now(self.context))), ei.ei_dispatch(self.context), time.sleep(0.2))
        ei.ei_device_start_emulating(d, 1)
        for off in (3, 0):
            ei.ei_device_pointer_motion_absolute(d, ctypes.c_double(x + off), ctypes.c_double(y))
            frame()
        for down in (True, False):
            ei.ei_device_button_button(d, self.RIGHT, ctypes.c_bool(down))
            frame()
        ei.ei_device_stop_emulating(d)


def read(program, language):
    """The faults found in `language`; in the process that has the private world around it."""
    top, run, mine, wrong = os.environ["REVELA_NAMES_TOP"], os.environ["XDG_RUNTIME_DIR"], [], []

    def start(*command, **more):
        mine.append(subprocess.Popen(command, stdout=open(f"{top}/{len(mine)}.log", "wb"), stderr=subprocess.STDOUT, env={**os.environ, **more}))

    def bus(name, kind):
        with open(f"{top}/{name}.conf", "w") as f:
            f.write(f'<busconfig><type>{kind}</type><listen>unix:path={run}/{name}</listen><auth>EXTERNAL</auth><policy context="default">'
                    '<allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>')
        start("dbus-daemon", f"--config-file={top}/{name}.conf", "--nofork")
        assert wait(10, lambda: os.path.exists(f"{run}/{name}")), "no bus"
        return f"unix:path={run}/{name}"

    def ended():
        """The first of this world that ended, if one did: each needs the ones before it."""
        for i, p in enumerate(mine):
            if p.poll() is not None:
                return f"{os.path.basename(p.args[0])} ended ({p.returncode}): " + open(f"{top}/{i}.log", errors="replace").read()[-600:]

    def not_names(what):
        raise RuntimeError(what)

    try:
        os.environ["DBUS_SESSION_BUS_ADDRESS"] = bus("bus", "session")
        # the bus of the screen reader, with no launcher: it would ask the system's manager for the registry
        reader = os.environ["AT_SPI_BUS_ADDRESS"] = bus("reader", "accessibility")
        start(registry(), DBUS_SESSION_BUS_ADDRESS=reader)
        start("kwin_wayland", "--virtual", "--no-lockscreen", "--no-global-shortcuts", "--width", str(WIDE), "--height", str(TALL), "--socket", "names")
        assert wait(20, lambda: os.path.exists(f"{run}/names")), "no display"
        import gi
        gi.require_version("Atspi", "2.0")
        from gi.repository import Atspi, Gio, GLib
        Atspi.init()
        start(program, GDK_BACKEND="wayland", WAYLAND_DISPLAY="names")

        def everything():
            try:
                Atspi.get_desktop(0).clear_cache()
                return [(n, n.get_role_name(), n.get_name() or "") for n in walk(Atspi.get_desktop(0))]
            except GLib.Error:
                return []

        def told():
            return [name for _, role, name in everything() if "menu item" in role]

        def menu():
            """Whether one is open, whatever is told of its items."""
            return any("menu" == role for _, role, _ in everything())

        def judge(where, wanted, first=None):
            """Reads the open list again until it is right. A list half made, or lost for a moment, is not judged: the last
            one told twice in a row is."""
            heard, began = [first] * bool(first), time.monotonic()

            def right():
                heard.append(told())
                return heard[-1] == wanted
            if not wait(3, right):
                full = [h for h in heard if h][::-1]
                heard.append(next((a for a, b in zip(full, full[1:]) if a == b), []))
            elif heard[0] != wanted:
                # who opens it and goes on at once hears the first one
                print(f"{language}, {where}: right only {time.monotonic() - began:.1f} s after it opened; first it was {heard[0]}")
            found, stopped = faults(heard[-1], wanted), ended()
            if stopped:
                # half a list may be the end itself; an item that came with no name is not
                found = [w for w in found if w.startswith(NAMELESS)]
            print(f"{language}, {where}: {heard[-1]}")
            wrong.extend(f"{language}, {where}: {w}" for w in found)
            if stopped:
                not_names(stopped)

        def press(node):
            for n in walk(node):
                action = n.get_action_iface()
                if action and action.get_n_actions():
                    return action.do_action(0)

        said = catalogue(language)
        button = wait(60, lambda: next((n for n, _, name in everything() if name == said("Menu")), None))
        if not button:
            not_names("no window, or no menu button: " + open(f"{top}/{len(mine) - 1}.log", errors="replace").read()[-600:])
        press(button)
        first = wait(8, told)
        if not (first or menu()):
            not_names(f"{language}, the menu of the window did not open, or nothing of it is told")
        judge("the window", [said(t) for t in WINDOW], first)
        press(button)
        if not wait(5, lambda: not (told() or menu())):
            not_names(f"{language}, the menu of the window did not close")

        # the photo is above where its name is read
        photo = wait(40, lambda: next((n for n, role, name in everything() if role == "label" and name == "photo.png"), None))
        if not photo:
            not_names("no photo in the Library")
        place = photo.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
        pointer = Pointer(Gio.bus_get_sync(Gio.BusType.SESSION))
        pointer.right_click(place.x + place.width / 2, place.y - 20)
        first = wait(8, told)
        if not (first or menu()):
            not_names(f"{language}, the menu of a photo did not open, or nothing of it is told")
        judge("a photo", [said(t) for t in PHOTO], first)
        for name, under in [("Estrelas", STARS), ("Etiqueta de cor", COLOURS)]:
            # its page begins with an item of its name, which goes back
            for wanted in ([name, *under], PHOTO):
                before, item = told(), next((n for n, role, text in everything() if "menu item" in role and text == said(name)), None)
                if item:
                    time.sleep(0.5)  # the page before it is still coming in
                    press(item)
                    # a page of which nothing is told, in a menu that is there, is judged
                    if not wait(5, lambda: told() not in ([], before)) and (told() or not menu()):
                        not_names(f"{language}, {said(name)}: its page did not open, or did not go back")
                judge(said(name) if wanted != PHOTO else f"{said(name)}, and back", [said(t) for t in wanted])
        if ended():
            not_names("")
        return wrong
    except Exception as e:
        # what ended may take a moment to be seen as such
        why = wait(2, ended) or str(e) or repr(e)
        # no item at all may be the same failure; a name that was read is not
        heard = [w for w in wrong if not w.endswith(NOTHING)]
        if not heard:
            raise RuntimeError(why)
        print(f"{language}: the rest could not be read: {why}", file=sys.stderr)
        return heard
    finally:
        for p in reversed(mine):
            p.terminate()
            try:
                p.wait(5)
            except subprocess.TimeoutExpired:
                p.kill()


def registry():
    """The program that keeps the list of what a screen reader can read: each distribution has it in a place of its own."""
    try:
        return re.search(r"^Exec=(\S+)", open("/usr/share/dbus-1/accessibility-services/org.a11y.atspi.Registry.service").read(), re.M)[1]
    except (OSError, TypeError):
        return None


def missing():
    """What of the needs this computer has not."""
    def has(what):
        try:
            return what() is not False
        except (OSError, ImportError, ValueError, locale.Error):
            return False

    def typelib():
        import gi
        gi.require_version("Atspi", "2.0")
        from gi.repository import Atspi

    spoken = locale.setlocale(locale.LC_ALL)
    lacks = [c for c in ["kwin_wayland", "dbus-daemon"] if not shutil.which(c, path="/usr/bin")]
    lacks += ["at-spi2-core"] * (not os.access(registry() or "", os.X_OK))
    lacks += ["python-gobject and the typelib of at-spi2-core (Atspi 2.0)"] * (not has(typelib))
    lacks += ["libei"] * (not has(lambda: ctypes.CDLL("libei.so.1")))
    lacks += [f"the locale {name}" for name in dict.fromkeys(LANGUAGES.values()) if not has(lambda: locale.setlocale(locale.LC_ALL, name))]
    locale.setlocale(locale.LC_ALL, spoken)
    return lacks


def not_read(why, language=""):
    print(f"the names{language and " in " + language} could not be read, and nothing is known of them: {why}", file=sys.stderr)
    sys.exit(2)


def with_me():
    """In the inner process, just started: a group of its own, to be ended whole, and told to end when the outer one does."""
    os.setsid()
    ctypes.CDLL(None).prctl(1, signal.SIGTERM)


def told_to_end(*_):
    raise TimeoutError("it was told to end")


def main():
    # as any other end, through what cleans up
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(2))
    if "REVELA_NAMES_TOP" in os.environ:
        # as any other failure of the reading, for what it found wrong to be told
        signal.signal(signal.SIGTERM, told_to_end)
        try:
            wrong = read(sys.argv[1], os.environ["NAMES_LANGUAGE"])
        except Exception as e:
            not_read(e or repr(e), os.environ["NAMES_LANGUAGE"])
        print("\n".join(wrong), end="\n" * bool(wrong), file=sys.stderr)
        sys.exit(WRONG if wrong else 0)
    check()
    if sys.argv[1:] == ["--check"]:
        return print("ok")
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        sys.exit(2)
    if lacks := missing():
        not_read("missing: " + ", ".join(lacks))
    if sys.argv[1] == "--needs":
        return
    program = os.path.abspath(sys.argv[1])
    if not os.access(program, os.X_OK):
        not_read(f"{program} is no program")
    ended = []
    for language, spoken in LANGUAGES.items():
        # short: the path of a socket has 108 characters at most
        top = inner = None
        try:
            top = tempfile.mkdtemp(prefix="names.", dir="/tmp")
            home = {f"XDG_{d.upper()}_HOME": f"{top}/{d}" for d in ["config", "data", "cache", "state"]}
            for d in [*home.values(), f"{top}/photos", f"{top}/tmp"]:
                os.makedirs(d)
            os.makedirs(f"{top}/run", mode=0o700)
            with open(f"{top}/config/user-dirs.dirs", "w") as f:
                f.write(f'XDG_PICTURES_DIR="{top}/photos"\n')
            picture(f"{top}/photos/photo.png")
            env = {"PATH": "/usr/bin", "HOME": top, "REVELA_NAMES_TOP": top, "TMPDIR": f"{top}/tmp", "XDG_RUNTIME_DIR": f"{top}/run",
                   "NAMES_LANGUAGE": language, "LC_ALL": spoken, "LANGUAGE": {"pt": "pt_BR"}.get(language, language), "GSETTINGS_BACKEND": "memory",
                   "GDK_DEBUG": "no-portals", "DBUS_SYSTEM_BUS_ADDRESS": f"unix:path={top}/none", "APPIMAGE_EXTRACT_AND_RUN": "1", **home}
            if "REVELA_LOCALEDIR" in os.environ:
                env["REVELA_LOCALEDIR"] = os.environ["REVELA_LOCALEDIR"]
            # five minutes: a language takes a quarter of one
            inner = subprocess.Popen([sys.executable, "-I", os.path.abspath(__file__), program], env=env, preexec_fn=with_me)
            ended.append(inner.wait(300))
        except (subprocess.TimeoutExpired, OSError) as e:
            print(e, file=sys.stderr)
            ended.append(None)
        finally:
            if inner:
                if inner.poll() is None:
                    inner.terminate()  # it ends what it started
                    try:
                        inner.wait(20)
                    except subprocess.TimeoutExpired:
                        pass
                def gone():
                    try:
                        os.killpg(inner.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        return True
                wait(10, gone)  # at once after a good end
                if ended and inner.returncode == WRONG:
                    ended[-1] = WRONG  # past its time, with something found before
            if top:
                shutil.rmtree(top, ignore_errors=True)
        if ended[-1] not in (0, WRONG):
            break
    if WRONG in ended:
        print(f"do not publish {program}: a screen reader is not told what is in its menus", file=sys.stderr)
        sys.exit(1)
    if any(e != 0 for e in ended):
        not_read(f"see above; {program} is there, but do not publish it before they are")


if __name__ == "__main__":
    try:
        main()
    except Exception as e:
        # Python's own end is 1, which here says that a name is wrong
        not_read(repr(e))
