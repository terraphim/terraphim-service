use anyhow::Result;
use clap::Parser;
use haystack_jmap::connect_from_env;

/// Command line arguments
#[derive(Parser)]
struct CommandLineArgs {
    /// The search query string
    query: String,

    /// The output format (json or markdown)
    #[arg(long, default_value = "markdown")]
    output_format: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    env_logger::init();

    let command_line_args = CommandLineArgs::parse();

    let jmap_client = connect_from_env().await?;

    let matching_emails = jmap_client
        .search_emails(&command_line_args.query, 50)
        .await?;

    match command_line_args.output_format.as_str() {
        "json" => {
            println!("{}", serde_json::to_string_pretty(&matching_emails)?);
        }
        _ => {
            for email in matching_emails {
                println!("## Email: {}", email.subject.unwrap_or_default());

                if let Some(from_addresses) = email.from {
                    for sender in from_addresses {
                        println!(
                            "**From:** {} <{}>",
                            sender.name.unwrap_or_default(),
                            sender.email
                        );
                    }
                }

                println!("**Received:** {}", email.received_at.unwrap_or_default());
                println!("\n### Content:\n");

                for body_part in &email.text_body {
                    let body_value = body_part
                        .part_id
                        .as_ref()
                        .and_then(|part_id| email.body_values.get(part_id));
                    if let Some(body_value) = body_value {
                        for paragraph in body_value.value.split('\n') {
                            if !paragraph.trim().is_empty() {
                                println!("{}\n", paragraph.trim());
                            }
                        }
                    }
                }
                println!("---\n");
            }
        }
    }

    Ok(())
}
