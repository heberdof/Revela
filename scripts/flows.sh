#!/bin/sh
# Usage: scripts/flows.sh [flow name...]
# Runs every window flow of Revela (the ignored tests whose name ends in _flow), one at a time, each with a
# display of its own (gtk4-broadwayd, nothing is shown on any screen) and a throwaway home folder whose
# pictures folder is the one the flow fills. Prints "pass", "fail" or "skip" per flow. Ends with 1 when a
# flow failed, else with 2 when one was skipped for want of an input, else with 0. The logs are kept in the
# folder printed at the end. Inputs, from the environment:
#   REVELA_TEST_ICC         a CMYK printer profile (the paper proof flows)
#   REVELA_PROBE_RAW        a RAW with a lens calibration and a sky (the sky and lens flow)
#   REVELA_PROBE_RAW_PERSON the same with people in it (that flow, for the Person mask)
#   REVELA_PROBE_RAW_SUBJECT the same with one thing that stands out (that flow, for the Subject mask)
#   REVELA_TESTS_WITHOUT_SUBJECT  set where the file of the Subject network is left out on purpose: its flows are skipped
#   REVELA_PROBE_CLOSE      when the closing flow closes its window ("found" if unset)
set -u

here=$(cd "$(dirname "$0")/.." && pwd)
cd "$here" || exit 1
command -v gtk4-broadwayd >/dev/null || { echo "missing: gtk4-broadwayd" >&2; exit 1; }

# the flows that serve every kind of found mask: they run for the sky, then again for the person and the subject
every="the_closed_window_writes_nothing_flow the_search_left_behind_flow the_masks_left_out_flow the_paste_undone_flow
the_sky_that_cannot_be_flow the_window_closed_in_a_search_flow the_sky_and_the_lens_flow"

work=$(mktemp -d "${TMPDIR:-/tmp}/revela-flows.XXXXXX") || exit 1
# the display's socket must have a short path (108 characters at most), whatever TMPDIR and the flow's name are
sockets=$(mktemp -d /tmp/rf.XXXXXX) || exit 1
server=
stop_server() { [ -n "$server" ] && { kill "$server"; wait "$server"; } 2>/dev/null; server=; }
trap 'stop_server; rm -rf "$sockets"' EXIT
trap 'exit 130' INT TERM

build=$(cargo test --offline -p revela --no-run 2>&1) || { echo "$build" >&2; exit 1; }
bin=$(echo "$build" | sed -n 's/^ *Executable unittests .*(\(.*\))$/\1/p')
case $bin in /*) ;; *) bin=$here/$bin ;; esac
tests=$("$bin" --ignored --list | sed -n 's/^\(.*_flow\): test$/\1/p')
[ -n "$tests" ] || { echo "no flow found" >&2; exit 1; }

failed=0 skipped=0 passed=0

skip() { echo "skip  $1 (needs $2)"; skipped=$((skipped + 1)); }

# run <test path> <kind: sky, person or subject>
run() {
    test=$1 kind=$2 name=${1##*::} raw=${REVELA_PROBE_RAW:-}
    label=$name
    lens=REVELA_PROBE_RAW
    case $kind in
        person) label="$name (person)" raw=${REVELA_PROBE_RAW_PERSON:-} lens=REVELA_PROBE_RAW_PERSON ;;
        subject) label="$name (subject)" raw=${REVELA_PROBE_RAW_SUBJECT:-} lens=REVELA_PROBE_RAW_SUBJECT ;;
    esac
    case $kind$name in
        subject* | *the_subject_* | *the_three_kinds_*)
            [ -z "${REVELA_TESTS_WITHOUT_SUBJECT:-}" ] || { skip "$label" subject.bin; return; } ;;
    esac
    case $name in
        *paper_proof*) [ -n "${REVELA_TEST_ICC:-}" ] || { skip "$label" REVELA_TEST_ICC; return; } ;;
        the_sky_and_the_lens_flow)
            [ -n "$raw" ] || { skip "$label" "$lens"; return; } ;;
    esac

    home=$work/$name-$kind
    mkdir -p "$home/config/gtk-4.0" "$home/data" "$home/cache" "$home/state" "$home/photos"
    printf '[Settings]\ngtk-enable-animations=0\n' >"$home/config/gtk-4.0/settings.ini"
    echo "XDG_PICTURES_DIR=\"$home/photos\"" >"$home/config/user-dirs.dirs"

    # :5 is any free number of ours, the folder being new; GTK names its socket number + 1. The 10 s for it
    # to appear, the 600 s a flow may take and the 10 s before it is killed are our own design.
    rm -f "$sockets"/*
    env -i PATH="$PATH" XDG_RUNTIME_DIR="$sockets" gtk4-broadwayd --unixsocket="$sockets/http" :5 >"$work/$name-$kind.server.log" 2>&1 &
    server=$!
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        [ -S "$sockets/broadway6.socket" ] && break
        sleep 1
    done

    log=$work/$name-$kind.log
    # an empty environment: nothing of the session (its display, its bus, its folders) reaches the flow
    env -i PATH="$PATH" HOME="$home" LC_ALL=pt_BR.UTF-8 \
        XDG_RUNTIME_DIR="$sockets" XDG_CONFIG_HOME="$home/config" XDG_DATA_HOME="$home/data" \
        XDG_CACHE_HOME="$home/cache" XDG_STATE_HOME="$home/state" \
        GDK_BACKEND=broadway BROADWAY_DISPLAY=:5 GSK_RENDERER=cairo GDK_DEBUG=no-portals \
        GTK_A11Y=none GSETTINGS_BACKEND=memory DBUS_SESSION_BUS_ADDRESS=disabled: \
        REVELA_PROBE_PHOTOS="$home/photos" REVELA_PROBE_KIND="$kind" REVELA_PROBE_RAW="$raw" \
        REVELA_PROBE_CLOSE="${REVELA_PROBE_CLOSE:-found}" REVELA_TEST_ICC="${REVELA_TEST_ICC:-}" \
        timeout -k 10 600 "$bin" --ignored --exact "$test" --nocapture --test-threads=1 >"$log" 2>&1
    status=$?
    stop_server
    rm -rf "$home"

    why=
    if [ $status -ne 0 ]; then
        why="ended with $status"
    elif grep -q 'panicked at' "$log"; then
        # a thread of the program (the drawing one) can die without the test noticing
        why="a thread panicked"
    elif ! grep -q '^running 1 test' "$log"; then
        why="did not run"
    # what cannot be done with the driver in use, which only the flow itself knows
    elif grep -q 'SKIPPED: ' "$log"; then
        skip "$label" "a graphics card"
        return
    # the closing flow ends the process itself, before the test harness can say its result
    elif [ "$name" != the_window_closed_in_a_search_flow ] && ! grep -q 'test result: ok. 1 passed' "$log"; then
        why="no result"
    fi
    if [ -z "$why" ]; then
        echo "pass  $label"
        passed=$((passed + 1))
    else
        echo "fail  $label ($why)"
        failed=$((failed + 1))
    fi
}

for test in $tests; do
    name=${test##*::}
    if [ $# -gt 0 ]; then
        case " $* " in *" $name "*) ;; *) continue ;; esac
    fi
    run "$test" sky
    case " $(echo $every) " in *" $name "*) run "$test" person; run "$test" subject ;; esac
done

echo "$passed passed, $failed failed, $skipped skipped; logs in $work"
[ $((passed + failed + skipped)) -gt 0 ] || { echo "no flow of that name" >&2; exit 1; }
[ $failed -eq 0 ] || exit 1
[ $skipped -eq 0 ] || exit 2
