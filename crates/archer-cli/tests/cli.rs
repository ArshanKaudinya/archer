//! End-to-end checks that run the compiled `archer` binary.

use std::process::Command;

use tempfile::TempDir;

/// `archer`, with a home and XDG directories in `home`, so that it never reads the user's.
fn archer(home: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_archer"));
    command
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("c"))
        .env("XDG_DATA_HOME", home.path().join("d"))
        .env("XDG_STATE_HOME", home.path().join("s"))
        .env("XDG_CACHE_HOME", home.path().join("k"));
    command
}

#[test]
fn version_flag_prints_the_version() {
    let home = TempDir::new().unwrap();
    let output = archer(&home).arg("--version").output().expect("archer should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("version output should be UTF-8");
    assert_eq!(stdout.trim(), format!("archer {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn help_flag_succeeds() {
    let home = TempDir::new().unwrap();
    let output = archer(&home).arg("--help").output().expect("archer should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("help output should be UTF-8");
    assert!(stdout.contains("Usage: archer"));
}

#[test]
fn unknown_flag_is_rejected() {
    let home = TempDir::new().unwrap();
    let output = archer(&home).arg("--no-such-flag").output().expect("archer should run");

    assert!(!output.status.success());
}

#[test]
fn plain_with_a_command_is_a_usage_error() {
    let home = TempDir::new().unwrap();
    let output = archer(&home).args(["--plain", "status"]).output().expect("archer should run");

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).expect("errors should be UTF-8");
    assert!(stderr.contains("--plain is for `archer` with no command"), "{stderr}");
}

#[test]
fn a_usage_error_with_json_is_a_json_error_on_stdout_with_exit_status_2() {
    let home = TempDir::new().unwrap();

    for args in [
        &["--json", "--no-such-flag"][..],
        &["resolve", "43", "--json"],
        &["status", "--plain", "--json"],
    ] {
        let output = archer(&home).args(args).output().expect("archer should run");

        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stdout = String::from_utf8(output.stdout).expect("JSON should be UTF-8");
        let error: serde_json::Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|_| panic!("{args:?} printed no JSON: {stdout:?}"));
        assert_eq!(error["v"], 1, "{error}");
        let causes = error["error"]["causes"].as_array().unwrap();
        assert!(causes.iter().all(|cause| !cause.as_str().unwrap().contains('\n')), "{error}");
        let message = error["error"]["message"].as_str().unwrap();
        assert!(!message.is_empty() && !message.contains('\n'), "{message:?}");
        assert!(!message.starts_with("error:"), "{message:?}");
        assert_eq!(stdout.lines().count(), 1, "{stdout:?}");
    }
}

#[test]
fn a_usage_error_with_json_names_the_missing_arguments_in_its_causes() {
    let home = TempDir::new().unwrap();

    let output = archer(&home).args(["resolve", "--json"]).output().expect("archer should run");

    assert_eq!(output.status.code(), Some(2));
    let stdout = String::from_utf8(output.stdout).expect("JSON should be UTF-8");
    let error: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        error,
        serde_json::json!({
            "v": 1,
            "error": {
                "message": "the following required arguments were not provided:",
                "causes": ["<ID>", "<VERDICT>"],
            },
        })
    );
}

#[test]
fn a_usage_error_without_json_stays_text_on_stderr() {
    let home = TempDir::new().unwrap();

    let output = archer(&home).args(["resolve", "43"]).output().expect("archer should run");

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).expect("errors should be UTF-8");
    assert!(stderr.starts_with("error:"), "{stderr}");
    assert!(stderr.contains("Usage: archer resolve"), "{stderr}");
}
