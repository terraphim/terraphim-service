//! Command-line transport for the shared mail operations.
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use clap::{Arg, ArgAction, ArgMatches, ColorChoice, Command, error::ErrorKind};
use haystack_jmap::{AgentPermissions, MAX_UPLOAD_BYTES, connect_from_env, operations};
use serde_json::{Map, Value, json};

const JSON_INPUT: &str = "args-json";
const DRY_RUN: &str = "dry-run";

fn main_command(tools: &[Value]) -> Command {
    let mut app = Command::new("jmap")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Manage Fastmail or another JMAP mailbox")
        .after_help("Results are JSON by default. Set JMAP_ACCESS_TOKEN or FASTMAIL_API_TOKEN. JMAP_SESSION_URL overrides the Fastmail session endpoint. Writes are off by default: grant them with JMAP_ALLOWED_WRITES=<op>,... or JMAP_ALLOW_WRITES=1, and preview any write with --dry-run.")
        .color(ColorChoice::Never)
        .subcommand_required(true);
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        let schema = &tool["inputSchema"];
        let fields = || schema["properties"].as_object().into_iter().flatten();
        let mut command = Command::new(name.replace('_', "-"))
            .about(tool["description"].as_str().unwrap().to_owned())
            .arg(
                Arg::new(JSON_INPUT)
                    .long(JSON_INPUT)
                    .value_name("OBJECT|-")
                    .help("Supply the complete arguments as JSON. Use - to read JSON from stdin.")
                    .conflicts_with_all(fields().map(|(name, _)| name.clone())),
            );
        for (key, field) in fields() {
            let mut arg = Arg::new(key.clone()).long(key.replace('_', "-"));
            let is_required = schema["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|item| item == key));
            let mut help = field["description"].as_str().unwrap_or_default().to_owned();
            if name == "upload_blob" && key == "data_base64" {
                arg = arg.required_unless_present_any([JSON_INPUT, "file"]);
                help.push_str(" Supply this or --file.");
            } else if is_required {
                arg = arg.required_unless_present(JSON_INPUT);
                help.push_str(" Required with named flags.");
            }
            match field["type"].as_str() {
                Some("array") => {
                    arg = arg.action(ArgAction::Append).num_args(1..);
                    if field["items"]["type"] == "object" {
                        help.push_str(" Pass each item as a JSON object.");
                    } else {
                        help.push_str(" Accepts one or more values.");
                    }
                }
                Some("boolean") => arg = arg.value_parser(["true", "false"]),
                Some("string") if key == "body" => {
                    help.push_str(" Use - to read the body from stdin.")
                }
                _ => (),
            }
            command = command.arg(arg.help(help.trim().to_owned()));
        }
        if tool["annotations"]["readOnlyHint"] == false {
            command = command.arg(
                Arg::new(DRY_RUN)
                    .long(DRY_RUN)
                    .action(ArgAction::SetTrue)
                    .help("Resolve and print what this write would do, including recipients, subject and attachments, without performing it."),
            );
        }
        command = match name {
            "upload_blob" => command.arg(
                Arg::new("file")
                    .long("file")
                    .value_name("PATH|-")
                    .value_parser(clap::value_parser!(PathBuf))
                    .conflicts_with_all(["data_base64", JSON_INPUT])
                    .help("Read the attachment as raw bytes. Use - for stdin."),
            ),
            "download_blob" => command.arg(
                Arg::new("raw")
                    .long("raw")
                    .action(ArgAction::SetTrue)
                    .help("Write the attachment bytes directly to stdout."),
            ),
            _ => command,
        };
        app = app.subcommand(command);
    }
    app
}

fn stdin_text() -> Result<String> {
    let mut text = String::new();
    io::stdin()
        .read_to_string(&mut text)
        .context("reading UTF-8 input from stdin")?;
    Ok(text)
}

fn field_value(key: &str, field: &Value, text: &str) -> Result<Value> {
    Ok(match field["type"].as_str() {
        Some("boolean") => Value::Bool(
            text.parse()
                .with_context(|| format!("--{} expects true or false", key.replace('_', "-")))?,
        ),
        Some("integer") => Value::Number(
            text.parse::<u64>()
                .with_context(|| {
                    format!("--{} expects a non-negative integer", key.replace('_', "-"))
                })?
                .into(),
        ),
        Some("string") => Value::String(text.to_owned()),
        Some("object") => Value::Object(
            serde_json::from_str::<Map<String, Value>>(text)
                .with_context(|| format!("--{} expects a JSON object", key.replace('_', "-")))?,
        ),
        _ => bail!("unsupported argument type for {key}"),
    })
}

fn encoded_file(path: &Path) -> Result<String> {
    let reader: Box<dyn Read> = if path == Path::new("-") {
        Box::new(io::stdin().lock())
    } else {
        Box::new(File::open(path).with_context(|| format!("opening {}", path.display()))?)
    };
    let mut bytes = Vec::new();
    reader
        .take(MAX_UPLOAD_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("reading attachment")?;
    ensure!(
        bytes.len() <= MAX_UPLOAD_BYTES,
        "attachment exceeds the {MAX_UPLOAD_BYTES}-byte upload limit"
    );
    Ok(STANDARD.encode(bytes))
}

fn input_arguments(name: &str, matches: &ArgMatches, schema: &Value) -> Result<Value> {
    if let Some(raw) = matches.get_one::<String>(JSON_INPUT) {
        let input = if raw == "-" {
            stdin_text()?
        } else {
            raw.to_owned()
        };
        return serde_json::from_str(&input).context("invalid JSON for --args-json");
    }
    let mut arguments = Map::new();
    for (key, field) in schema["properties"].as_object().into_iter().flatten() {
        let Some(mut values) = matches.get_many::<String>(key) else {
            continue;
        };
        let value = if field["type"] == "array" {
            Value::Array(
                values
                    .map(|raw| field_value(key, &field["items"], raw))
                    .collect::<Result<Vec<_>>>()?,
            )
        } else {
            let raw = values.next().unwrap();
            if key == "body" && raw == "-" {
                Value::String(stdin_text()?)
            } else {
                field_value(key, field, raw)?
            }
        };
        arguments.insert(key.clone(), value);
    }
    if name == "upload_blob"
        && let Some(path) = matches.get_one::<PathBuf>("file")
    {
        arguments.insert("data_base64".to_owned(), Value::String(encoded_file(path)?));
    }
    Ok(Value::Object(arguments))
}

async fn run() -> Result<()> {
    let tools = operations::catalogue();
    let parsed = match main_command(&tools).try_get_matches() {
        Ok(matches) => matches,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            error.print()?;
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let (command, matches) = parsed.subcommand().context("missing operation")?;
    let name = command.replace('-', "_");
    let tool = tools
        .iter()
        .find(|t| t["name"] == name)
        .context("missing operation schema")?;
    let arguments = input_arguments(&name, matches, &tool["inputSchema"])?;
    operations::validate(&name, &arguments)?;
    let mutating = operations::is_mutating(&name)?;
    let dry_run = mutating && matches.get_flag(DRY_RUN);
    // The CLI honours the same write allowlist as the MCP and ACP processes,
    // so an agent with a shell gains no write it was not granted.
    if mutating && !dry_run && !AgentPermissions::from_env()?.allows(&name) {
        bail!(
            "{name} is a write and writes are off by default. Grant it with JMAP_ALLOWED_WRITES={name} (or JMAP_ALLOW_WRITES=1), or preview it with --dry-run"
        );
    }
    let result = if dry_run {
        let client = if operations::preview_needs_account(&name) {
            Some(connect_from_env().await?)
        } else {
            connect_from_env().await.ok()
        };
        let mut preview = operations::preview(client.as_ref(), &name, arguments).await?;
        preview["dryRun"] = json!(true);
        preview
    } else {
        let client = connect_from_env().await?;
        operations::execute(&client, &name, arguments).await?
    };
    let mut output = io::stdout().lock();
    if name == "download_blob" && matches.get_flag("raw") {
        let encoded = result["data"]
            .as_str()
            .context("missing blob data in download result")?;
        output.write_all(&STANDARD.decode(encoded)?)?;
    } else {
        serde_json::to_writer_pretty(&mut output, &result)?;
        writeln!(output)?;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    env_logger::init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", json!({"error":format!("{error:#}")}));
            ExitCode::FAILURE
        }
    }
}
