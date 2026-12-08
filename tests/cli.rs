//! End-to-end checks of the `fastrun` binary's command line.

use std::process::Command;

fn fastrun() -> Command {
    Command::new(env!("CARGO_BIN_EXE_fastrun"))
}

#[test]
fn version_flag_prints_package_version_and_succeeds() {
    let out = fastrun().arg("--version").output().expect("run fastrun");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("fastrun {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn unknown_arguments_print_usage_and_exit_2() {
    let out = fastrun().arg("--no-such-flag").output().expect("run fastrun");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: fastrun"));
}
