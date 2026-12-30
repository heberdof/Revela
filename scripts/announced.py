#!/usr/bin/python3 -I
"""Usage: scripts/announced.py [test program] [Revela]

What the screen reader is sent, on the accessibility bus itself: to be run before each release, as scripts/flows.sh
cannot see it (GTK has no accessibility on the display that the flows use). Runs the_notice_announced_flow, which prints
what Revela decides to say, and compares it with the announcements that reached the bus, their priorities too. Ends with
0 when they are the same, with 1 when they are not or the flow failed, with 2 when something it needs is missing.

Then Revela itself, the program that people run, fails to save an edit where there may be nobody to tell it to: with the
bus of the screen readers, with GTK's accessibility off, without that bus, with an address of it where nobody answers,
with AccessKit asked for, and with the bus gone while Revela is open. It has to be there after each, and to go on
answering.

Everything but the build of the test program, which is cargo as you have it, runs in an empty environment, with a
throwaway home folder and a display (kwin_wayland --virtual, in memory, no screen and no input), a session bus and an
accessibility bus of its own: nothing of the session it is called from is used. Needs a graphics card with Vulkan,
kwin_wayland, dbus, at-spi2-core and python-gobject. Without the programs it builds those of the sources it is in; the
one that people get from elsewhere, as a Flatpak or an AppImage, brings a GTK of its own and is given as the second, by
its path or by that of a script that starts it. It does not hear a screen reader: that takes a person."""
import json
import os
import re
import resource
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FLOW = "the_notice_announced_flow"
REGISTRY = "/usr/lib/at-spi2-registryd"


def missing(what):
    print(f"cannot be proven here: {what}", file=sys.stderr)
    sys.exit(2)


for tool in ["kwin_wayland", "dbus-daemon", "dbus-monitor"]:
    shutil.which(tool) or missing(tool)
os.path.exists(REGISTRY) or missing(REGISTRY)
try:
    from gi.repository import Gio, GLib
except ImportError:
    missing("python-gobject")


def built(*what):
    command = ["cargo", *what, "--offline", "-p", "revela", "--bin", "revela", "--message-format=json"]
    cargo = subprocess.run(command, cwd=HERE, capture_output=True, text=True)
    programs = [m["executable"] for m in map(json.loads, cargo.stdout.splitlines()) if m.get("executable")]
    if cargo.returncode or not programs:
        sys.exit(cargo.stderr)
    return programs[-1]


program = os.path.abspath(sys.argv[1]) if len(sys.argv) > 1 else built("test", "--no-run")
revela = os.path.abspath(sys.argv[2]) if len(sys.argv) > 2 else built("build")

# the sockets in it must have short paths (108 characters at most)
top = tempfile.mkdtemp(prefix="ra.", dir="/tmp")
run = top + "/run"
env = {"PATH": "/usr/bin", "HOME": top, "LC_ALL": "pt_BR.UTF-8", "XDG_RUNTIME_DIR": run,
       "DBUS_SYSTEM_BUS_ADDRESS": "disabled:", "GSETTINGS_BACKEND": "memory"}
for kind in ["config", "data", "cache", "state"]:
    env[f"XDG_{kind.upper()}_HOME"] = f"{top}/{kind}"
    os.mkdir(f"{top}/{kind}")
os.mkdir(run, 0o700)
os.mkdir(top + "/photos")
with open(top + "/config/user-dirs.dirs", "w") as f:
    f.write(f'XDG_PICTURES_DIR="{top}/photos"\n')
# a program of this that ends badly is not for the machine's own keeper of crashes: one byte is its sign to leave it
resource.setrlimit(resource.RLIMIT_CORE, (1, 1))
started = []


def start(command, log, **more):
    with open(f"{top}/{log}", "wb") as out:
        started.append(subprocess.Popen(command, stdout=out, stderr=subprocess.STDOUT, env=dict(env, **more)))


def socket(name, log):
    # 20 s for it to appear is our own design
    end = time.monotonic() + 20
    while not os.path.exists(f"{run}/{name}"):
        if time.monotonic() > end:
            with open(f"{top}/{log}", errors="replace") as f:
                missing(f"no {name}\n{f.read()[-800:]}")
        time.sleep(0.1)
    return f"unix:path={run}/{name}"


def bus(name, kind):
    with open(f"{top}/{name}.conf", "w") as f:
        f.write(f"<busconfig><type>{kind}</type><listen>unix:path={run}/{name}</listen><auth>EXTERNAL</auth>"
                '<policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/>'
                '<allow own="*"/></policy></busconfig>')
    start(["dbus-daemon", f"--config-file={top}/{name}.conf", "--nofork"], name + ".log")
    return socket(name, name + ".log")


def failed_save(name, meanwhile=lambda: None, **how):
    """Revela fails to save an edit, and then another. What is wrong with it, or None."""
    home = f"{top}/{name}"
    edits, photos = home + "/data/revela/edits", home + "/photos"
    os.makedirs(edits)
    os.makedirs(photos)
    shutil.copy(HERE + "/data/capturas/revela-claro.png", photos)
    for d in [edits, photos]:
        os.chmod(d, 0o555)
    own = {f"XDG_{kind.upper()}_HOME": f"{home}/{kind}" for kind in ["config", "data", "cache", "state"]}
    start([revela, photos + "/revela-claro.png"], name + ".log", HOME=home, GDK_BACKEND="wayland", WAYLAND_DISPLAY="display",
          GSK_RENDERER="cairo", GDK_DEBUG="no-portals", DBUS_SESSION_BUS_ADDRESS=session, **own, **how)
    p = started[-1]
    to = Gio.DBusConnection.new_for_address_sync(
        session, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)

    def ask(method, args):
        return to.call_sync("org.koema.Revela", "/org/koema/Revela/window/1", "org.gtk.Actions", method, args, None,
                            Gio.DBusCallFlags.NO_AUTO_START, 5000, None).unpack()

    def has_photo():
        try:
            return ask("Describe", GLib.Variant("(s)", ("export",)))[0][0]
        except GLib.Error:
            return False

    def said():
        with open(f"{top}/{name}.log", errors="replace") as f:
            return f.read()

    def until(what, true):
        # 30 s for each step is our own design
        end = time.monotonic() + 30
        while not true():
            if p.poll() is not None:
                raise RuntimeError(f"Revela ended with {p.returncode} before {what}\n{said()[-800:]}")
            if time.monotonic() > end:
                raise RuntimeError(f"no {what} in 30 s\n{said()[-800:]}")
            time.sleep(0.1)

    try:
        until("photo", has_photo)
        time.sleep(1)
        meanwhile()
        for n, mask in enumerate(["mask-linear", "mask-radial"], 1):
            ask("Activate", GLib.Variant("(sava{sv})", (mask, [], {})))
            until(f"failed save {n}", lambda: said().count("the edits were not saved") >= n)
            # for what is said of it, in a turn of its own
            time.sleep(1.5)
        until("answer at the end", has_photo)
    except (RuntimeError, GLib.Error) as e:
        time.sleep(1)
        return f"Revela ended with {p.returncode}" if p.poll() is not None else str(e)
    finally:
        to.close_sync(None)
        for d in [edits, photos]:
            os.chmod(d, 0o755)
        if p.poll() is None:
            p.terminate()
            p.wait(10)
    return None


def gone(who):
    who.terminate()
    who.wait(10)
    time.sleep(1)


troubles, of_the_flow = [], ""
try:
    session, reader = bus("bus", "session"), bus("a11y", "accessibility")
    start(["kwin_wayland", "--virtual", "--no-lockscreen", "--no-global-shortcuts", "--width", "1600", "--height", "1000",
           "--socket", "display"], "display.log", DBUS_SESSION_BUS_ADDRESS=session, KWIN_COMPOSE="Q")
    socket("display", "display.log")
    start([REGISTRY], "registry.log", DBUS_SESSION_BUS_ADDRESS=reader, AT_SPI_BUS_ADDRESS=reader)
    start(["dbus-monitor", "--address", reader,
           "type='signal',interface='org.a11y.atspi.Event.Object',member='Announcement'"], "seen.txt")
    time.sleep(1)
    listed = subprocess.run([program, "--ignored", "--list"], env=env, capture_output=True, text=True).stdout
    test = re.search(rf"^(\S*{FLOW}): test$", listed, re.M) or missing(f"no {FLOW} in {program}")
    # as long as scripts/flows.sh gives a flow
    flow = subprocess.run([program, "--ignored", "--exact", test[1], "--nocapture", "--test-threads=1"], timeout=600,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace", cwd=HERE + "/crates/revela",
                          env=dict(env, GDK_BACKEND="wayland", WAYLAND_DISPLAY="display", GSK_RENDERER="cairo", GDK_DEBUG="no-portals",
                                   DBUS_SESSION_BUS_ADDRESS=session, AT_SPI_BUS_ADDRESS=reader,
                                   REVELA_PROBE_PHOTOS=top + "/photos", REVELA_PROBE_KIND="sky"))
    time.sleep(1)
    with open(top + "/seen.txt", errors="replace") as f:
        seen = of_the_flow = f.read()

    told = "Os ajustes não puderam ser guardados."
    dying = bus("dying", "accessibility")
    of_it = started[-1]
    start([REGISTRY], "dying-registry.log", DBUS_SESSION_BUS_ADDRESS=dying, AT_SPI_BUS_ADDRESS=dying)
    time.sleep(1)
    for name, how in {
        "with the bus": {"AT_SPI_BUS_ADDRESS": reader},
        "with accessibility off": {"AT_SPI_BUS_ADDRESS": reader, "GTK_A11Y": "none"},
        "with no bus": {},
        "with nobody at the address": {"AT_SPI_BUS_ADDRESS": f"unix:path={run}/nobody"},
        "with AccessKit asked for": {"AT_SPI_BUS_ADDRESS": reader, "GTK_A11Y": "accesskit"},
        "with the bus gone meanwhile": {"AT_SPI_BUS_ADDRESS": dying, "meanwhile": lambda: gone(of_it)},
    }.items():
        wrong = failed_save(name.replace(" ", "-"), **how)
        with open(top + "/seen.txt", errors="replace") as f:
            now = f.read()
        heard = now[len(seen):].count(told)
        # a GTK made without AccessKit may go to the bus instead: there it only has to stay
        wanted = {"with the bus": 1, "with AccessKit asked for": heard}.get(name, 0)
        seen = now
        if not wrong and heard != wanted:
            wrong = f"{heard} announcements of it on the bus, and not {wanted}"
        print(f"{'fail' if wrong else 'pass'}  Revela, a failed save {name}" + (f": {wrong}" if wrong else f", {heard} announced"))
        if wrong:
            troubles.append(name)
finally:
    for p in reversed(started):
        p.terminate()
    for p in started:
        try:
            p.wait(10)
        except subprocess.TimeoutExpired:
            p.kill()
    # a flow that failed leaves it there, refusing changes
    if os.path.exists(top + "/photos"):
        os.chmod(top + "/photos", 0o700)
    shutil.rmtree(top, ignore_errors=True)

meant = [(how, json.loads(text)) for how, text in re.findall(r"^(?:test .* \.\.\. )?SAID (\w+) (\".*\")$", flow.stdout, re.M)]
# the first number is how it is to be said: 1 politely, 2 now (AtspiLive)
came = [({"1": "politely", "2": "now"}.get(how, how), text) for how, text in re.findall(
    r'^signal [^\n]*member=Announcement\n\s*string "[^\n]*"\n\s*int32 (\d+)\n\s*int32 \d+\n\s*variant\s+string "(.*?)"\n(?=\s*array|\s*dict|signal|\Z)',
    of_the_flow, re.M | re.S)]
for how, text in came:
    print(f"{how:9} {text!r}")
good = flow.returncode == 0 and bool(meant) and came == meant
print(f"{'pass' if good else 'fail'}  the flow ended with {flow.returncode}; {len(meant)} meant, {len(came)} on the bus")
if not good:
    print("\n".join(line for line in flow.stdout.splitlines() if "SAID" not in line)[-2500:])
    for how, text in meant:
        print(f"meant: {how:9} {text!r}")
sys.exit(0 if good and not troubles else 1)
