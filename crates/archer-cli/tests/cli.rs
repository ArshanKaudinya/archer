//! End-to-end checks that run the compiled `archer` binary.

use std::process::Command;

fn archer() -> Command {
    Command::new(env!("CARGO_BIN_EXE_archer"))
}

#[test]
fn version_flag_prints_the_version() {
    let output = archer().arg("--version").output().expect("archer should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("version output should be UTF-8");
    assert_eq!(stdout.trim(), format!("archer {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn help_flag_succeeds() {
    let output = archer().arg("--help").output().expect("archer should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("help output should be UTF-8");
    assert!(stdout.contains("Usage: archer"));
}

#[test]
fn unknown_flag_is_rejected() {
    let output = archer().arg("--no-such-flag").output().expect("archer should run");

    assert!(!output.status.success());
}
