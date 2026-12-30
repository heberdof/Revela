//! `revela --version` answers with no display and no window.

#[test]
fn it_says_its_version() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_revela"))
        .arg("--version")
        .env_clear()
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("Revela {}\n", env!("CARGO_PKG_VERSION"))
    );
}
