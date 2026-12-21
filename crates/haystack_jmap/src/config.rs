//! Environment settings shared by the connector entry points.
use crate::JMAPClient;
use anyhow::{Context, Result, ensure};
use std::net::IpAddr;
use std::{collections::BTreeSet, env};

const FASTMAIL_SESSION: &str = "https://api.fastmail.com/jmap/session";

/// Discover the configured account. Stdio adapters call this on first use so
/// that help and protocol discovery also work before credentials are installed.
pub async fn connect_from_env() -> Result<JMAPClient> {
    let token = ["JMAP_ACCESS_TOKEN", "FASTMAIL_API_TOKEN"]
        .into_iter()
        .filter_map(|name| env::var(name).ok())
        .find(|token| !token.trim().is_empty())
        .context("Set JMAP_ACCESS_TOKEN or FASTMAIL_API_TOKEN to connect a mail account")?;
    let session_url = env::var("JMAP_SESSION_URL").unwrap_or_else(|_| FASTMAIL_SESSION.to_owned());
    JMAPClient::new(token, &session_url).await
}

/// Operations an agent host may issue for this account. Read access is always
/// available for the published read tools. Only an operator can grant writes.
#[derive(Clone, Debug)]
pub struct AgentPermissions {
    all_writes: bool,
    writes: BTreeSet<String>,
}

impl AgentPermissions {
    /// Read once at launch. An explicit list takes precedence over the blanket grant.
    pub fn from_env() -> Result<Self> {
        let list = match env::var("JMAP_ALLOWED_WRITES") {
            Ok(value) => Some(value),
            Err(env::VarError::NotPresent) => None,
            Err(error) => return Err(error).context("Invalid JMAP_ALLOWED_WRITES"),
        };
        Self::new(
            env::var("JMAP_ALLOW_WRITES").as_deref() == Ok("1"),
            list.as_deref(),
        )
    }

    fn new(all_writes: bool, list: Option<&str>) -> Result<Self> {
        let mut writes = BTreeSet::new();
        if let Some(list) = list {
            for name in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                ensure!(
                    crate::operations::is_mutating(name)?,
                    "{name} is already a read-only operation"
                );
                writes.insert(name.to_owned());
            }
        }
        Ok(Self {
            all_writes: all_writes && list.is_none(),
            writes,
        })
    }

    /// Check an operation before discovery or dispatch; unknown names fail closed.
    pub fn allows(&self, name: &str) -> bool {
        match crate::operations::is_mutating(name) {
            Ok(false) => true,
            Ok(true) => self.all_writes || self.writes.contains(name),
            Err(_) => false,
        }
    }
}

/// Bearer-authenticated requests require TLS, except for a loopback mail server.
pub(crate) fn validate_endpoint(endpoint: &str) -> Result<()> {
    let url = reqwest::Url::parse(endpoint).context("Invalid JMAP endpoint URL")?;
    let host = url.host_str().context("JMAP endpoint requires a host")?;
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "JMAP endpoint must not include user information"
    );
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && loopback),
        "JMAP requires HTTPS or a loopback HTTP endpoint"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_endpoint;

    #[test]
    fn grants_cannot_be_broadened_by_a_client_or_blank_allowlist() {
        use super::AgentPermissions;
        for (all, list, mark, send) in [
            (false, None, false, false),
            (true, None, true, true),
            (true, Some(""), false, false),
            (true, Some("set_keyword"), true, false),
        ] {
            let policy = AgentPermissions::new(all, list).unwrap();
            assert!(policy.allows("search_emails"));
            assert_eq!(policy.allows("set_keyword"), mark);
            assert_eq!(policy.allows("submit_draft"), send);
            assert!(!policy.allows("unknown"));
        }
        assert!(AgentPermissions::new(false, Some("typo")).is_err());
    }

    #[test]
    fn credentials_only_travel_over_https_or_loopback() {
        for url in [
            "https://api.fastmail.com/jmap/session",
            "http://127.0.0.1:8000/api",
            "http://[::1]/api",
        ] {
            assert!(validate_endpoint(url).is_ok(), "{url}");
        }
        for url in [
            "http://mail.example/api",
            "ftp://localhost/api",
            "https://user:pass@mail.example/api",
            "/relative",
        ] {
            assert!(validate_endpoint(url).is_err(), "{url}");
        }
    }
}
