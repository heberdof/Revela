//! The end of the test programs that use the card. The ordinary one runs what the driver left to be done on exit, which
//! takes it down under its own threads: they may still be compiling shaders a while after the last test is done, and then
//! the process crashes though every test passed. The program itself leaves at once (`leave`, in its `main.rs`); a test
//! program ends in the harness, so it is stopped here, on its way out.

use std::ffi::{c_int, c_void};
use std::io::Write;

unsafe extern "C" {
    fn atexit(handler: extern "C" fn()) -> c_int;
    // of glibc: the handler is told the status of the exit
    fn on_exit(handler: extern "C" fn(c_int, *mut c_void), arg: *mut c_void) -> c_int;
    fn fflush(stream: *mut c_void) -> c_int;
    fn _exit(status: c_int) -> !;
}

extern "C" fn leave(status: c_int, _: *mut c_void) {
    // SAFETY: the C library's own; no stream means all of them.
    unsafe {
        fflush(std::ptr::null_mut());
        _exit(status)
    }
}

/// To be called each time a device is made: what is asked for last is done first, and the driver asks when it is loaded.
pub fn leave_before_the_driver() {
    // SAFETY: the C library's own, which std already links; the handler uses nothing of the program.
    assert_eq!(unsafe { on_exit(leave, std::ptr::null_mut()) }, 0);
}

extern "C" fn taken_down() {
    std::process::abort();
}

/// From here on, a process whose exit goes as far as what was asked for before this call aborts.
pub fn abort_if_the_driver_is_taken_down() {
    // SAFETY: as above.
    assert_eq!(unsafe { atexit(taken_down) }, 0);
}

/// Runs the ignored test `name` (its whole path) in a process of its own, which must end well. What it skipped is said again.
pub fn alone(name: &str) {
    let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["--ignored", "--exact", "--nocapture", name]).output().unwrap();
    let (said, complained) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{said}ended with {}", out.status);
    assert!(said.contains("1 passed") && out.status.success(), "{said}{complained}\nended with {}", out.status);
    for line in complained.lines().filter(|line| line.starts_with("skipped")) {
        // not by `eprintln!`: what that says of a test that passes is not shown
        let _ = writeln!(std::io::stderr(), "{line}");
    }
}
