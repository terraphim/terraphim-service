//! Test-only. Runs a test that needs particular environment variables in a child process
//! of the same test binary, so this process's environment is never mutated
//! (terraphim-core #28; terraphim_test_utils is dropped, terraphim-ai#3720).
//! `Command::env` and `Command::env_remove` change only the child.

/// Set by [`run_child_test`] to the child test's name. A child test calls
/// [`require_child_of`] first, so `cargo test -- --ignored` cannot pass one
/// vacuously without the environment its parent gives it.
const CHILD_TEST_MARKER: &str = "TERRAPHIM_CHILD_TEST";

/// Runs the `#[ignore]`d test `name` of this binary in a child process, with
/// each `(key, Some(value))` set and each `(key, None)` removed on the child
/// only, and fails unless exactly that test ran and passed.
pub(crate) fn run_child_test(name: &str, envs: &[(&str, Option<&str>)]) {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            name,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_TEST_MARKER, name);
    for (key, value) in envs {
        match value {
            Some(v) => child.env(key, v),
            None => child.env_remove(key),
        };
    }
    let out = child.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "child test {name} failed:\n{text}");
    assert!(
        text.contains("1 passed"),
        "child test {name} did not run:\n{text}"
    );
}

/// Fails unless this test runs as the child [`run_child_test`] started.
pub(crate) fn require_child_of(name: &str) {
    assert_eq!(
        std::env::var(CHILD_TEST_MARKER).as_deref(),
        Ok(name),
        "{name} runs only as a child of its parent test (run_child_test)"
    );
}
