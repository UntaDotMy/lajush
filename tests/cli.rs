//! End-to-end checks of the `lajush` binary's command line.

use std::process::Command;

fn lajush() -> Command {
    Command::new(env!("CARGO_BIN_EXE_lajush"))
}

#[test]
fn version_flag_prints_package_version_and_succeeds() {
    let out = lajush().arg("--version").output().expect("run lajush");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("lajush {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn unknown_arguments_print_usage_and_exit_2() {
    let out = lajush().arg("--no-such-flag").output().expect("run lajush");
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("usage: lajush --version"));
    assert!(err.contains("lajush run <command>"));
}

#[test]
fn non_utf8_command_is_a_usage_error_not_an_empty_command() {
    use std::os::windows::ffi::OsStringExt;
    // A lone UTF-16 surrogate cannot be converted to UTF-8.
    let bad = std::ffi::OsString::from_wide(&[0xD800]);
    let out = lajush().arg("run").arg(bad).output().expect("run lajush");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: lajush"));
}
