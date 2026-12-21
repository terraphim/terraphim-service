//! Exercise the installed CLI's inputs without consulting a real account.
use std::io::Write;
use std::process::{Command, Output, Stdio};

mod common;

use common::{DRAFTS, INBOX, TOKEN, Twin};
use serde_json::{Value, json};

fn run(args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jmap"))
        .args(args)
        .env_remove("JMAP_ACCESS_TOKEN")
        .env_remove("FASTMAIL_API_TOKEN")
        .env_remove("JMAP_ALLOW_WRITES")
        .env_remove("JMAP_ALLOWED_WRITES")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start CLI");
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    child.wait_with_output().unwrap()
}

fn error(output: Output) -> String {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    error["error"].as_str().unwrap().to_owned()
}

#[test]
fn discovers_native_commands_and_flags_without_credentials() {
    let summary = run(&["--help"], "");
    assert!(summary.status.success());
    assert!(
        String::from_utf8(summary.stdout)
            .unwrap()
            .contains("search-emails")
    );
    let help = run(&["get-emails", "--help"], "");
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("--ids"));
    assert!(help.contains("--args-json"));
}

#[test]
fn rejects_malformed_piped_json_and_unknown_fields_before_connecting() {
    let malformed = error(run(&["search-emails", "--args-json", "-"], "{"));
    assert!(malformed.contains("JSON"), "{malformed}");
    let unknown = error(run(&["search-emails", "--args-json", "-"], r#"{"typo":1}"#));
    assert!(unknown.contains("typo"), "{unknown}");
}

#[test]
fn refuses_to_merge_json_and_named_arguments() {
    let message = error(run(
        &["search-emails", "--args-json", "{}", "--query", "test"],
        "",
    ));
    assert!(message.contains("--query"));
    assert!(message.contains("--args-json"));
}

#[test]
fn reports_configuration_as_a_machine_readable_error() {
    let message = error(run(&["list-mailboxes"], ""));
    assert!(message.contains("TOKEN"), "{message}");
}

fn account_cli(twin: &Twin) -> Command {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_jmap"));
    cli.env("JMAP_ACCESS_TOKEN", TOKEN)
        .env("JMAP_SESSION_URL", twin.session_url())
        .env("JMAP_ALLOW_WRITES", "1")
        .env_remove("JMAP_ALLOWED_WRITES")
        .env_remove("FASTMAIL_API_TOKEN");
    cli
}

#[tokio::test]
async fn lists_mailboxes_through_session_discovery_and_jmap() {
    let twin = Twin::start();
    let mut cli = account_cli(&twin);
    let output = tokio::task::spawn_blocking(move || {
        cli.args(["list-mailboxes", "--args-json", "{}"])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let inbox = result["list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == INBOX)
        .unwrap_or_else(|| panic!("no inbox: {result}"));
    assert_eq!(inbox["name"], "Inbox");
    assert_eq!(twin.session_fetches(), 1);
    assert_eq!(twin.calls_to("Mailbox/get"), 1);
}

#[test]
fn rejects_bad_numbers_and_malformed_attachment_objects() {
    let msg = error(run(&["search-emails", "--limit", "huge"], ""));
    assert!(
        msg.contains("--limit expects a non-negative integer"),
        "{msg}"
    );
    let msg = error(run(
        &[
            "create-draft",
            "--from",
            "test@example.org",
            "--to",
            "reader@example.org",
            "--body",
            "hi",
            "--subject",
            "test",
            "--attachments",
            "{",
        ],
        "",
    ));
    assert!(msg.contains("--attachments expects a JSON object"), "{msg}");
}

#[tokio::test]
async fn draft_accepts_multiple_recipients_and_verbatim_piped_body() {
    let twin = Twin::start();
    let body = "First line

Last line
";
    let mut cli = account_cli(&twin);
    let result = tokio::task::spawn_blocking(move || {
        let mut child = cli
            .args([
                "create-draft",
                "--from",
                "writer@example.org",
                "--to",
                "a@example.org",
                "b@example.org",
                "--subject",
                "Notes",
                "--body",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let receipt: Value = serde_json::from_slice(&result.stdout).unwrap();
    let id = receipt["created"]["draft"]["id"].as_str().unwrap();
    let saved = twin.email(id).await.expect("draft stored");
    assert_eq!(
        saved["to"],
        json!([{"name": null, "email": "a@example.org"}, {"name": null, "email": "b@example.org"}]),
        "{saved}"
    );
    assert_eq!(saved["subject"], "Notes");
    assert_eq!(saved["textBody"], json!([body]), "{saved}");
    assert_eq!(saved["keywords"], json!({"$draft": true}));
    assert_eq!(saved["mailboxIds"], json!({DRAFTS: true}));
    assert_eq!(twin.session_fetches(), 1);
}

#[tokio::test]
async fn uploads_and_downloads_binary_data_through_pipes() {
    const FILE: &[u8] = b"\x00\xffattachment\n";
    let twin = Twin::start();
    let mut upload = account_cli(&twin);
    let mut download = account_cli(&twin);
    let (receipt, contents) = tokio::task::spawn_blocking(move || {
        let mut child = upload
            .args([
                "upload-blob",
                "--content-type",
                "application/octet-stream",
                "--file",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(FILE).unwrap();
        let receipt = child.wait_with_output().unwrap();
        let blob: Value = serde_json::from_slice(&receipt.stdout).unwrap_or_default();
        let blob_id = blob["blobId"].as_str().unwrap_or_default().to_owned();
        let contents = download
            .args(["download-blob", "--blob-id", &blob_id, "--raw"])
            .output()
            .unwrap();
        (receipt, contents)
    })
    .await
    .unwrap();
    assert!(
        receipt.status.success(),
        "{}",
        String::from_utf8_lossy(&receipt.stderr)
    );
    let blob_id = serde_json::from_slice::<Value>(&receipt.stdout).unwrap()["blobId"]
        .as_str()
        .unwrap()
        .to_owned();
    let stored = twin.state().await["blobs"].clone();
    assert!(
        stored
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["id"] == blob_id.as_str() && b["size"] == FILE.len()),
        "{stored}"
    );
    assert!(
        contents.status.success(),
        "{}",
        String::from_utf8_lossy(&contents.stderr)
    );
    assert_eq!(contents.stdout, FILE);
    assert_eq!(twin.session_fetches(), 2, "one per process");
}

#[test]
fn writes_are_refused_by_default_and_dry_run_resolves_without_writing() {
    let draft = [
        "create-draft",
        "--from",
        "me@example.org",
        "--to",
        "you@example.org",
        "--subject",
        "Status",
        "--body",
        "Hello",
    ];
    let refused = error(run(&draft, ""));
    assert!(refused.contains("writes are off by default"), "{refused}");
    assert!(
        refused.contains("JMAP_ALLOWED_WRITES=create_draft"),
        "{refused}"
    );

    let mut args = draft.to_vec();
    args.push("--dry-run");
    let preview = run(&args, "");
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(preview["dryRun"], true);
    assert_eq!(preview["operation"], "create_draft");
    assert_eq!(preview["envelope"]["to"], json!(["you@example.org"]));
    assert_eq!(preview["envelope"]["subject"], "Status");
    assert_eq!(preview["envelope"]["sendsImmediately"], false);

    let reads = run(&["search-emails", "--help"], "");
    assert!(
        !String::from_utf8(reads.stdout)
            .unwrap()
            .contains("--dry-run")
    );
}
