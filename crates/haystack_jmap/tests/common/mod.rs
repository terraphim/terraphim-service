//! A real JMAP server for the offline tests: the `twin-jmap` digital twin
//! (terraphim/digital-twins, pinned by revision in Cargo.toml) served on an
//! ephemeral loopback port.
//!
//! The helper binds the listener, records which requests reached the twin and
//! can run a second, concurrent writer just before a chosen request arrives.
//! Every answer, including faults, comes from the twin's own router and its
//! documented seams (`/_faults`, `/_admin/*`). Requests the helper makes for
//! setup and inspection carry [`HELPER_HEADER`] and are left out of the log.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use axum::body::Body;
use axum::extract::Request;
use axum::middleware::{self, Next};
use haystack_jmap::JMAPClient;
use serde_json::{Value, json};
use twin_jmap::store::JmapState;

/// The bearer token every fresh twin accepts.
pub const TOKEN: &str = twin_jmap::config::DEFAULT_TOKEN;
/// The fixture user's account (mail and submission).
pub const ACCOUNT: &str = "ue150411c";
/// The fixture's shared account (`jane@example.com`), read-only for the token.
pub const SHARED_ACCOUNT: &str = "u6c6c41ac";
pub const INBOX: &str = "fb666a55";
pub const DRAFTS: &str = "7cb4e8ee-df87-4757-b9c4-2ea1ca41b38e";
pub const SENT: &str = "73dbcb4b-bffc-48bd-8c2a-a2e91ca672f6";
/// The fixture identity for `joe@example.com`.
pub const IDENTITY: &str = "XD-3301-222-11_22AAz";
pub const IDENTITY_EMAIL: &str = "joe@example.com";
/// The fixture draft from the RFC 8621 submission example.
pub const FIXTURE_DRAFT: &str = "M7f6ed5bcfd7e2604d1753f6c";

const HELPER_HEADER: &str = "x-twin-test-helper";
const USING: [&str; 3] = [
    "urn:ietf:params:jmap:core",
    "urn:ietf:params:jmap:mail",
    "urn:ietf:params:jmap:submission",
];

/// One request that reached the twin from the code under test.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    pub path: String,
    /// JMAP method names in the request, for `POST /api/`.
    pub calls: Vec<String>,
}

type Matcher = Box<dyn Fn(&Value) -> bool + Send>;

/// A concurrent write the twin applies just before the first API request
/// that `when` matches.
struct Interleave {
    when: Matcher,
    calls: Value,
}

#[derive(Default)]
struct Shared {
    seen: Mutex<Vec<Seen>>,
    interleaves: Mutex<Vec<Interleave>>,
}

pub struct Twin {
    base: String,
    shared: Arc<Shared>,
    http: reqwest::Client,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Twin {
    /// Starts a twin with the RFC 8621 fixtures on its own thread and
    /// runtime, so blocking tests and spawned processes can both reach it.
    pub fn start() -> Self {
        let shared = Arc::new(Shared::default());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let layer_shared = shared.clone();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("twin runtime");
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("twin listener binds");
                let base = format!("http://{}", listener.local_addr().unwrap());
                let router = twin_jmap::jmap_router(Arc::new(JmapState::new())).layer(
                    middleware::from_fn(move |request: Request, next: Next| {
                        observe(layer_shared.clone(), request, next)
                    }),
                );
                ready_tx.send(base).unwrap();
                axum::serve(listener, router)
                    .with_graceful_shutdown(async {
                        let _ = stopped.await;
                    })
                    .await
                    .expect("twin serves");
            });
        });
        let base = ready_rx.recv().expect("twin started");
        Self {
            base,
            shared,
            http: reqwest::Client::new(),
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// The session resource a client is configured with.
    pub fn session_url(&self) -> String {
        format!("{}/.well-known/jmap", self.base)
    }

    /// A connector client with the twin's token.
    pub async fn client(&self) -> JMAPClient {
        JMAPClient::new(TOKEN.into(), &self.session_url())
            .await
            .expect("client connects to the twin")
    }

    /// Requests from the code under test that reached the twin, in order.
    pub fn seen(&self) -> Vec<Seen> {
        self.shared.seen.lock().unwrap().clone()
    }

    /// How many requests reached the twin for one JMAP method.
    pub fn calls_to(&self, method: &str) -> usize {
        self.seen()
            .iter()
            .flat_map(|s| s.calls.iter())
            .filter(|c| *c == method)
            .count()
    }

    pub fn session_fetches(&self) -> usize {
        self.seen()
            .iter()
            .filter(|s| s.path.ends_with("/.well-known/jmap"))
            .count()
    }

    /// Runs `calls` as a second client just before the first API request
    /// that `when` matches reaches the twin; the request then runs against
    /// the changed state.
    pub fn interleave(&self, when: impl Fn(&Value) -> bool + Send + 'static, calls: Value) {
        self.shared.interleaves.lock().unwrap().push(Interleave {
            when: Box::new(when),
            calls,
        });
    }

    /// Method calls as a second client; panics on any method error.
    pub async fn api(&self, calls: Value) -> Vec<Value> {
        api(&self.http, &self.base, calls).await
    }

    /// The arguments of the single response to one method call.
    pub async fn call(&self, method: &str, args: Value) -> Value {
        let responses = self.api(json!([[method, args, "c"]])).await;
        responses[0][1].clone()
    }

    /// Creates one email and returns its id.
    pub async fn create_email(&self, email: Value) -> String {
        let result = self
            .call(
                "Email/set",
                json!({"accountId": ACCOUNT, "create": {"new": email}}),
            )
            .await;
        result["created"]["new"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("email not created: {result}"))
            .to_owned()
    }

    pub async fn destroy_email(&self, id: &str) {
        let result = self
            .call("Email/set", json!({"accountId": ACCOUNT, "destroy": [id]}))
            .await;
        assert_eq!(result["destroyed"], json!([id]), "{result}");
    }

    /// The current `Email` state string.
    pub async fn email_state(&self) -> String {
        let result = self
            .call("Email/get", json!({"accountId": ACCOUNT, "ids": []}))
            .await;
        result["state"].as_str().unwrap().to_owned()
    }

    /// Uploads bytes as a second client and returns the blob id.
    pub async fn upload(&self, content_type: &str, bytes: Vec<u8>) -> String {
        let response = self
            .admin(reqwest::Method::POST, &format!("/upload/{ACCOUNT}/"))
            .header("Content-Type", content_type)
            .body(bytes)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "{}", response.status());
        let body: Value = response.json().await.unwrap();
        body["blobId"].as_str().unwrap().to_owned()
    }

    /// Arms a `/_faults` rule.
    pub async fn fault(&self, rule: Value) {
        self.seam(reqwest::Method::PUT, "/_faults", rule).await;
    }

    /// Disarms every `/_faults` rule, so the helper can inspect state.
    pub async fn clear_faults(&self) {
        let response = self
            .admin(reqwest::Method::DELETE, "/_faults")
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "{}", response.status());
    }

    /// The armed `/_faults` rules.
    pub async fn faults(&self) -> Vec<Value> {
        let response = self
            .admin(reqwest::Method::GET, "/_faults")
            .send()
            .await
            .unwrap();
        let body: Value = response.json().await.unwrap();
        body["rules"].as_array().unwrap().clone()
    }

    /// Hits left on the rule for `target`, or 0 when it has expired.
    pub async fn fault_hits_left(&self, target: &str) -> u64 {
        self.faults()
            .await
            .iter()
            .find(|r| r["target"] == target)
            .map_or(0, |r| r["remaining"].as_u64().unwrap())
    }

    /// `PUT /_admin/limits`.
    pub async fn limits(&self, patch: Value) {
        self.seam(reqwest::Method::PUT, "/_admin/limits", patch)
            .await;
    }

    /// `PUT /_admin/accounts/{ACCOUNT}`.
    pub async fn account(&self, patch: Value) {
        self.seam(
            reqwest::Method::PUT,
            &format!("/_admin/accounts/{ACCOUNT}"),
            patch,
        )
        .await;
    }

    /// Turns submission off for the fixture account, as a token without send
    /// scope sees it, and returns the session resource the twin then serves.
    ///
    /// The twin derives the top-level `capabilities` and `primaryAccounts`
    /// from the accounts that offer a capability, so once no account offers
    /// submission the server no longer advertises it either. The assertions
    /// pin that shape, so a twin change that lets the server advertise
    /// submission without an account offering it shows up here.
    pub async fn without_submission(&self) -> Value {
        self.account(json!({"capabilities": {"submission": false}}))
            .await;
        let session: Value = self
            .admin(reqwest::Method::GET, "/.well-known/jmap")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let submission = "urn:ietf:params:jmap:submission";
        let account = &session["accounts"][ACCOUNT];
        assert_eq!(
            session["primaryAccounts"]["urn:ietf:params:jmap:mail"],
            ACCOUNT
        );
        assert!(account["accountCapabilities"]["urn:ietf:params:jmap:mail"].is_object());
        assert!(
            account["accountCapabilities"][submission].is_null(),
            "{session}"
        );
        assert_eq!(account["isReadOnly"], false, "{session}");
        assert!(
            session["primaryAccounts"][submission].is_null(),
            "{session}"
        );
        assert!(session["capabilities"][submission].is_null(), "{session}");
        session
    }

    /// Moves submission from the writable fixture account to the read-only
    /// shared account and returns the session resource the twin then serves.
    ///
    /// The twin names as primary for a capability the first personal account
    /// offering it, else the first shared one. With submission off on the
    /// personal account and on for the shared one, the session selects a
    /// read-only submission account distinct from a writable mail account.
    /// The assertions pin that shape, so a twin change that stops expressing
    /// it shows up here rather than as a vacuous pass.
    pub async fn read_only_submission_account(&self) -> Value {
        self.account(json!({"capabilities": {"submission": false}}))
            .await;
        self.seam(
            reqwest::Method::PUT,
            &format!("/_admin/accounts/{SHARED_ACCOUNT}"),
            json!({"capabilities": {"submission": true}}),
        )
        .await;
        let session: Value = self
            .admin(reqwest::Method::GET, "/.well-known/jmap")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let primary = &session["primaryAccounts"];
        assert_eq!(primary["urn:ietf:params:jmap:mail"], ACCOUNT, "{session}");
        assert_eq!(
            primary["urn:ietf:params:jmap:submission"], SHARED_ACCOUNT,
            "{session}"
        );
        assert_eq!(session["accounts"][ACCOUNT]["isReadOnly"], false);
        let shared = &session["accounts"][SHARED_ACCOUNT];
        assert_eq!(shared["isReadOnly"], true, "{session}");
        assert!(
            shared["accountCapabilities"]["urn:ietf:params:jmap:submission"].is_object(),
            "{session}"
        );
        session
    }

    /// `POST /_admin/accounts/{ACCOUNT}/expire-changes`.
    pub async fn expire_changes(&self) {
        self.seam(
            reqwest::Method::POST,
            &format!("/_admin/accounts/{ACCOUNT}/expire-changes"),
            json!({}),
        )
        .await;
    }

    /// The fixture account from `GET /_admin/state`.
    pub async fn state(&self) -> Value {
        let response = self
            .admin(reqwest::Method::GET, "/_admin/state")
            .send()
            .await
            .unwrap();
        let body: Value = response.json().await.unwrap();
        body["accounts"][ACCOUNT].clone()
    }

    /// One stored email as `/_admin/state` reports it.
    pub async fn email(&self, id: &str) -> Option<Value> {
        self.state().await["emails"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .cloned()
    }

    fn admin(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(TOKEN)
            .header(HELPER_HEADER, "1")
    }

    async fn seam(&self, method: reqwest::Method, path: &str, body: Value) {
        let response = self.admin(method, path).json(&body).send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
    }
}

impl Drop for Twin {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn api(http: &reqwest::Client, base: &str, calls: Value) -> Vec<Value> {
    let response = http
        .post(format!("{base}/api/"))
        .bearer_auth(TOKEN)
        .header(HELPER_HEADER, "1")
        .json(&json!({"using": USING, "methodCalls": calls}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    assert!(status.is_success(), "{status} {body}");
    let responses = body["methodResponses"].as_array().unwrap().clone();
    for response in &responses {
        assert_ne!(response[0], "error", "{body}");
    }
    responses
}

/// The logging and interleaving layer in front of the twin's router.
async fn observe(shared: Arc<Shared>, request: Request, next: Next) -> axum::response::Response {
    if request.headers().contains_key(HELPER_HEADER) {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let envelope: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let calls = envelope["methodCalls"]
        .as_array()
        .map(|calls| {
            calls
                .iter()
                .filter_map(|c| c[0].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    shared.seen.lock().unwrap().push(Seen {
        method: parts.method.to_string(),
        path: parts.uri.path().to_owned(),
        calls,
    });
    let due = {
        let mut interleaves = shared.interleaves.lock().unwrap();
        interleaves
            .iter()
            .position(|i| (i.when)(&envelope))
            .map(|index| interleaves.remove(index))
    };
    if let Some(interleave) = due {
        let host = parts.headers["host"].to_str().unwrap().to_owned();
        api(
            &reqwest::Client::new(),
            &format!("http://{host}"),
            interleave.calls,
        )
        .await;
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

/// True when the request's method calls include `method`.
pub fn calls(envelope: &Value, method: &str) -> bool {
    envelope["methodCalls"]
        .as_array()
        .is_some_and(|calls| calls.iter().any(|c| c[0] == method))
}

/// An email the twin accepts in `Email/set` create.
pub fn plain_email(mailbox: &str, subject: &str, received_at: &str) -> Value {
    json!({
        "mailboxIds": {mailbox: true},
        "from": [{"email": "sender@example.org"}],
        "to": [{"email": IDENTITY_EMAIL}],
        "subject": subject,
        "receivedAt": received_at,
        "bodyValues": {"t": {"value": format!("{subject} body")}},
        "textBody": [{"partId": "t", "type": "text/plain"}],
    })
}
