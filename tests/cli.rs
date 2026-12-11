//! End-to-end checks of the `lajush` binary's command line.

use std::process::Command;

fn lajush() -> Command {
    Command::new(env!("CARGO_BIN_EXE_lajush"))
}

/// A build the release workflow did not stamp (this one) is a `dev` build.
#[test]
fn version_flag_prints_package_version_and_lane_and_succeeds() {
    let out = lajush().arg("--version").output().expect("run lajush");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), format!("lajush {} (dev)", env!("CARGO_PKG_VERSION")));
}

/// Only builds of a release lane update themselves.
#[test]
fn a_dev_build_does_not_update_itself() {
    let out = lajush().arg("update").output().expect("run lajush");
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("dev build"), "{err}");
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
    // A lone UTF-16 surrogate (Windows) or a stray byte (Unix) cannot be
    // converted to UTF-8.
    #[cfg(windows)]
    let bad = <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&[0xD800]);
    #[cfg(unix)]
    let bad = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(vec![0xff]);
    let out = lajush().arg("run").arg(bad).output().expect("run lajush");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: lajush"));
}

/// `timeout` ends everything its command started, not just the command: the
/// inner `timeout`'s own lajush and its `sleep` hold the output pipe, so it
/// closes early only if they end with the outer deadline.
#[test]
fn timeout_ends_the_whole_process_tree() {
    let start = std::time::Instant::now();
    let out = lajush().args(["run", "timeout 0.5 timeout 60 sleep 60; echo $?"]).output().expect("run lajush");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "124\n");
    assert_eq!(out.status.code(), Some(0));
    assert!(start.elapsed() < std::time::Duration::from_secs(30), "took {:?}", start.elapsed());
}
