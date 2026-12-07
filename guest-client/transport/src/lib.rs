//! Service-account authentication and versioned guest messages over Pub/Sub.
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ring::{digest, rand, signature};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    error::Error,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod files;
pub use files::{Attachment, BlobStore, Chunk, FILE_LIMIT, MAX_FILES};

pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

const PUBSUB: &str = "https://pubsub.googleapis.com/v1";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const SCOPE: &str = "https://www.googleapis.com/auth/pubsub";
// Six valid frames fit, including Base64 expansion. A single-message
// fallback can still discard a malformed delivery up to Pub/Sub's 10 MB cap.
const RESPONSE_LIMIT: u64 = 15 * 1024 * 1024;
const WIRE_LIMIT: usize = 2 * 1024 * 1024;
pub const GUEST_BODY_LIMIT: usize = 8 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub project_id: String,
    pub service_account_email: String,
    pub credentials_file: PathBuf,
    pub publish_topic: String,
    pub receive_subscription: String,
}

#[derive(Deserialize)]
struct KeyFile {
    #[serde(rename = "type")]
    kind: String,
    client_email: String,
    private_key_id: String,
    private_key: String,
}

impl KeyFile {
    fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() {
            return Err("The credential file is empty (0 bytes).".into());
        }
        if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
            return Err("The credential file starts with a UTF-8 byte-order mark (BOM).".into());
        }
        let text = std::str::from_utf8(bytes).map_err(|error| {
            format!(
                "The credential file is not UTF-8. Invalid encoding starts at byte {}.",
                error.valid_up_to() + 1
            )
        })?;
        match serde_json::from_str(text) {
            Ok(key) => Ok(key),
            Err(error) if error.is_data() => Err(Self::shape_error(text).into()),
            Err(error) => Err(format!(
                "Credential JSON {} at line {}, column {} ({} bytes read).",
                if error.is_eof() {
                    "ended early"
                } else {
                    "is invalid"
                },
                error.line(),
                error.column(),
                bytes.len()
            )
            .into()),
        }
    }

    // Serde's data errors can contain values from the credential file. Only
    // report known field names and types, never the unfiltered parser error.
    fn shape_error(text: &str) -> String {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return "The credential file contains malformed JSON.".into();
        };
        let Some(fields) = value.as_object() else {
            return "Credential JSON must be an object.".into();
        };
        for name in ["type", "client_email", "private_key_id", "private_key"] {
            match fields.get(name) {
                None => return format!("Credential JSON is missing the `{name}` field."),
                Some(Value::String(_)) => {}
                Some(_) => return format!("Credential field `{name}` must be a string."),
            }
        }
        "Credential JSON contains a duplicate service-account field.".into()
    }
}

#[cfg(test)]
mod credential_tests {
    use super::KeyFile;

    #[test]
    fn reports_credential_parse_failures_without_including_values() {
        let cases: &[(&[u8], &str)] = &[
            (b"", "empty (0 bytes)"),
            (b"\xef\xbb\xbf{}", "byte-order mark"),
            (b"\xff{}", "Invalid encoding starts at byte 1"),
            (b"{\n \"type\":", "ended early at line 2"),
            (b"{invalid}", "is invalid at line 1"),
            (b"{}", "missing the `type` field"),
            (
                br#"{"type":"service_account","client_email":"sample","private_key_id":"id","private_key":["never-print-this"]}"#,
                "field `private_key` must be a string",
            ),
            (
                br#"{"type":"service_account","client_email":"sample","private_key_id":"id","private_key":"never-print-this","private_key":"never-print-this"}"#,
                "duplicate service-account field",
            ),
        ];
        for (input, expected) in cases {
            let error = KeyFile::parse(input).err().expect("credential should fail");
            let message = error.to_string();
            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("never-print-this"));
        }
    }
}

pub struct Connection {
    agent: ureq::Agent,
    account: String,
    key_id: String,
    key: signature::RsaKeyPair,
    scope_id: String,
    topic: String,
    subscription: String,
    token: Option<(String, Instant)>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    version: u32,
    pub id: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<Attachment>,
}

impl Message {
    pub fn new(id: String, body: String, attachment_names: Vec<String>) -> Self {
        Self {
            version: 1,
            id,
            body,
            attachment_names,
            files: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != 1
            || self.id.len() != 64
            || !self
                .id
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
            || (self.body.trim().is_empty()
                && self.attachment_names.is_empty()
                && self.files.is_empty())
            || self.files.len() > MAX_FILES
            || self.attachment_names.len() > 8
            || self
                .attachment_names
                .iter()
                .any(|name| name.is_empty() || name.len() > 1024)
        {
            return Err("invalid guest message envelope".into());
        }
        for file in &self.files {
            file.validate()?;
        }
        Ok(())
    }

    pub fn validate_guest_submission(&self) -> Result<()> {
        self.validate()?;
        if !self.attachment_names.is_empty() || self.body.len() > GUEST_BODY_LIMIT {
            return Err("guest messages carry up to 8 KiB of text and verified attachments".into());
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Packet {
    Message(Message),
    Control(Control),
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Control {
    File(Chunk),
    PresenceProbe {
        sent_at: u64,
    },
    Presence {
        sent_at: u64,
        name: String,
        state: Presence,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Presence {
    Offline,
    Ready,
    Working,
}

pub fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn fresh_presence(sent_at: u64) -> bool {
    let now = now_seconds();
    sent_at <= now.saturating_add(15) && now.saturating_sub(sent_at) < 45
}

/// File parts and their message can arrive in either order. Keep an
/// unacknowledged message available while parts arrive, without waiting for
/// Pub/Sub to redeliver it. A process restart leaves delivery with Pub/Sub.
#[derive(Default)]
pub struct PendingMessages(std::collections::VecDeque<(String, Message)>);

impl PendingMessages {
    pub fn insert(&mut self, ack_id: String, message: Message) -> Result<bool> {
        if let Some((receipt, prior)) = self.0.iter_mut().find(|(_, prior)| prior.id == message.id)
        {
            if *prior != message {
                return Err("conflicting pending guest message".into());
            }
            *receipt = ack_id;
        } else if self.0.len() < 128 {
            self.0.push_back((ack_id, message));
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    pub fn deliver(
        &mut self,
        connection: &mut Connection,
        mut accept: impl FnMut(&Message) -> Result<bool>,
    ) -> Result<()> {
        let mut first_error = None;
        for _ in 0..self.0.len() {
            let (receipt, message) = self.0.front().expect("pending message");
            match accept(message) {
                Ok(true) => {
                    if let Err(error) = connection.ack(std::slice::from_ref(receipt)) {
                        self.0.rotate_left(1);
                        return Err(error);
                    }
                    self.0.pop_front();
                }
                Ok(false) => self.0.rotate_left(1),
                Err(error) => {
                    self.0.rotate_left(1);
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Delivery {
    pub ack_id: String,
    message: PubSubMessage,
}

pub struct PullBatch {
    pub deliveries: Vec<Delivery>,
    pub reduced_batch: bool,
    pub wait_elapsed: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullResponse {
    #[serde(default)]
    received_messages: Vec<Delivery>,
}

fn decode_pull(bytes: &[u8]) -> Result<PullResponse> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(PullResponse::default());
    }
    serde_json::from_slice(bytes).map_err(|_| InvalidResponse("pull").into())
}

#[cfg(test)]
#[test]
fn pull_accepts_empty_responses_and_rejects_malformed_responses() {
    for bytes in [
        b"".as_slice(),
        b"  \n",
        b"{}",
        br#"{"receivedMessages":[]}"#,
    ] {
        assert!(decode_pull(bytes).unwrap().received_messages.is_empty());
    }
    assert!(decode_pull(b"{").is_err());
    let response = decode_pull(br#"{"receivedMessages":[{"ackId":"test","message":{}}]}"#).unwrap();
    assert_eq!(response.received_messages[0].ack_id, "test");
}

#[derive(Deserialize)]
struct PubSubMessage {
    #[serde(default)]
    data: String,
}

impl Delivery {
    pub fn decode(&self) -> Result<Packet> {
        // Reject an oversized encoded body before allocating its decoded bytes.
        if self.message.data.len() > WIRE_LIMIT.div_ceil(3) * 4 {
            return Err("oversized guest message".into());
        }
        let bytes = STANDARD.decode(&self.message.data)?;
        if bytes.len() > WIRE_LIMIT {
            return Err("oversized guest message".into());
        }
        let packet: Packet = serde_json::from_slice(&bytes)?;
        if let Packet::Message(message) = &packet {
            message.validate()?;
        }
        Ok(packet)
    }
}

impl Connection {
    pub fn open(path: &Path) -> Result<Self> {
        let path = host_path(path);
        let config: Config =
            read_json(&path).map_err(|_| "could not read guest connection settings")?;
        let bytes = fs::read(resolve_key_path(&path, &config.credentials_file))
            .map_err(|_| "could not read guest service account credentials")?;
        Self::from_key(&config, KeyFile::parse(&bytes)?)
    }

    /// Builds a connection from the exact bytes that first-run setup will save.
    /// The account identity comes from the selected service-account file.
    pub fn for_setup(config: &mut Config, credential: &[u8]) -> Result<Self> {
        let key = KeyFile::parse(credential)?;
        config.service_account_email = key.client_email.clone();
        Self::from_key(config, key)
    }

    fn from_key(config: &Config, key: KeyFile) -> Result<Self> {
        if config.project_id.is_empty()
            || !config
                .project_id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            || !resource_id(&config.publish_topic)
            || !resource_id(&config.receive_subscription)
        {
            return Err("Check the project, outgoing topic, and incoming subscription IDs.".into());
        }
        if key.kind != "service_account" {
            return Err("Credential field `type` must be `service_account`.".into());
        }
        for (name, value) in [
            ("client_email", &key.client_email),
            ("private_key_id", &key.private_key_id),
            ("private_key", &key.private_key),
        ] {
            if value.trim().is_empty() {
                return Err(format!("Credential field `{name}` is empty.").into());
            }
        }
        if key.client_email != config.service_account_email {
            return Err("credential does not match the configured guest service account".into());
        }
        let pem = key
            .private_key
            .trim()
            .strip_prefix("-----BEGIN PRIVATE KEY-----")
            .and_then(|pem| pem.strip_suffix("-----END PRIVATE KEY-----"))
            .ok_or("guest service account key must use PKCS#8")?;
        let der = STANDARD
            .decode(pem.split_whitespace().collect::<String>())
            .map_err(|_| "could not decode the service account key")?;
        let rsa = signature::RsaKeyPair::from_pkcs8(&der)
            .map_err(|_| "invalid service account RSA key")?;
        let project = &config.project_id;
        let topic = format!(
            "{PUBSUB}/projects/{project}/topics/{}",
            config.publish_topic.replace('%', "%25")
        );
        let subscription = format!(
            "{PUBSUB}/projects/{project}/subscriptions/{}",
            config.receive_subscription.replace('%', "%25")
        );
        let scope_id = hash_id(&serde_json::to_vec(&(
            &key.client_email,
            &topic,
            &subscription,
        ))?);
        Ok(Self {
            agent: ureq::Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(12)))
                .build()
                .into(),
            account: key.client_email,
            key_id: key.private_key_id,
            key: rsa,
            scope_id,
            topic,
            subscription,
            token: None,
        })
    }

    pub fn scope_id(&self) -> &str {
        &self.scope_id
    }

    pub fn authenticate(&mut self) -> Result<()> {
        if self
            .token
            .as_ref()
            .is_some_and(|(_, expires)| Instant::now() < *expires)
        {
            return Ok(());
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let header = json!({"alg":"RS256","typ":"JWT","kid":self.key_id});
        let claims =
            json!({"iss":self.account,"scope":SCOPE,"aud":TOKEN_URL,"iat":now,"exp":now + 300});
        let mut jwt = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?),
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?),
        );
        let mut bytes = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &signature::RSA_PKCS1_SHA256,
                &rand::SystemRandom::new(),
                jwt.as_bytes(),
                &mut bytes,
            )
            .map_err(|_| "could not sign guest OAuth assertion")?;
        jwt.push('.');
        URL_SAFE_NO_PAD.encode_string(bytes, &mut jwt);
        #[derive(Deserialize)]
        struct Token {
            access_token: String,
            expires_in: u64,
        }
        let response = self
            .agent
            .post(TOKEN_URL)
            .send_form([
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", &jwt),
            ])
            .map_err(|error| request_failure("guest OAuth exchange", &error))?;
        let token: Token = response
            .into_body()
            .with_config()
            .limit(16384)
            .read_json()
            .map_err(|_| "invalid guest OAuth response")?;
        if token.access_token.is_empty() || token.expires_in == 0 {
            return Err("guest OAuth returned an empty or expired token".into());
        }
        self.token = Some((
            token.access_token,
            Instant::now() + Duration::from_secs(token.expires_in.min(3600).saturating_sub(60)),
        ));
        Ok(())
    }

    pub fn publish(&mut self, message: &Message) -> Result<()> {
        message.validate()?;
        self.publish_frame(message)
    }

    pub fn control(&mut self, packet: &Control) -> Result<()> {
        self.publish_frame(packet)
    }

    fn publish_frame(&mut self, packet: &impl Serialize) -> Result<()> {
        self.publish_frames(std::iter::once(packet))
    }

    fn publish_frames<S: Serialize>(&mut self, packets: impl IntoIterator<Item = S>) -> Result<()> {
        let mut messages = Vec::new();
        for packet in packets {
            let bytes = serde_json::to_vec(&packet)?;
            if bytes.len() > WIRE_LIMIT {
                return Err("oversized guest message".into());
            }
            messages.push(json!({"data": STANDARD.encode(bytes)}));
        }
        let count = messages.len();
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Published {
            message_ids: Vec<String>,
        }
        let published: Published = self.post(
            "publish",
            format!("{}:publish", self.topic),
            json!({"messages":messages}),
        )?;
        if published.message_ids.len() != count
            || published.message_ids.iter().any(String::is_empty)
        {
            return Err("guest publication outcome is uncertain".into());
        }
        Ok(())
    }

    pub fn check_permissions(&mut self) -> Result<()> {
        for (resource, permission) in [
            (self.topic.clone(), "pubsub.topics.publish"),
            (self.subscription.clone(), "pubsub.subscriptions.consume"),
        ] {
            let response: Value = self.post(
                "check permissions",
                format!("{resource}:testIamPermissions"),
                json!({"permissions":[permission]}),
            )?;
            if !response["permissions"]
                .as_array()
                .is_some_and(|grants| grants.iter().any(|grant| grant == permission))
            {
                return Err(format!("configured guest principal lacks {permission}").into());
            }
        }
        Ok(())
    }

    pub fn pull(&mut self) -> Result<Vec<Delivery>> {
        match self.pull_batch(false) {
            Ok(batch) => Ok(batch.deliveries),
            Err(error) if error.is::<PullTimeout>() => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    pub fn pull_batch(&mut self, wait: bool) -> Result<PullBatch> {
        let url = format!("{}:pull", self.subscription);
        let request = |max| {
            if wait {
                json!({"maxMessages":max})
            } else {
                json!({"maxMessages":max,"returnImmediately":true})
            }
        };
        let batch = self.pull_response(&url, request(6));
        let reduced_batch = batch
            .as_ref()
            .is_err_and(|error| error.is::<InvalidResponse>());
        let batch = match batch {
            Err(_) if reduced_batch => self.pull_response(&url, request(1)),
            result => result,
        };
        match batch {
            Ok(response) => Ok(PullBatch {
                deliveries: response.received_messages,
                reduced_batch,
                wait_elapsed: false,
            }),
            Err(error) if wait && error.is::<PullTimeout>() => Ok(PullBatch {
                deliveries: Vec::new(),
                reduced_batch,
                wait_elapsed: true,
            }),
            Err(error) => Err(error),
        }
    }

    fn pull_response(&mut self, url: &str, body: Value) -> Result<PullResponse> {
        let bytes = self
            .post_response("pull", url, body)?
            .into_body()
            .with_config()
            .limit(RESPONSE_LIMIT)
            .read_to_vec()
            .map_err(|error| match error {
                ureq::Error::BodyExceedsLimit(_) => InvalidResponse("pull").into(),
                _ => request_failure("read pull response", &error),
            })?;
        decode_pull(&bytes)
    }

    pub fn ack(&mut self, ids: &[String]) -> Result<()> {
        if !ids.is_empty() {
            self.post::<Value>(
                "acknowledge",
                format!("{}:acknowledge", self.subscription),
                json!({"ackIds":ids}),
            )?;
        }
        Ok(())
    }

    fn post<T: DeserializeOwned>(
        &mut self,
        operation: &'static str,
        url: String,
        body: Value,
    ) -> Result<T> {
        self.post_response(operation, &url, body)?
            .into_body()
            .with_config()
            .limit(RESPONSE_LIMIT)
            .read_json()
            .map_err(|_| InvalidResponse(operation).into())
    }

    fn post_response(
        &mut self,
        operation: &'static str,
        url: &str,
        body: Value,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        self.authenticate()?;
        let token = &self
            .token
            .as_ref()
            .ok_or("guest OAuth token unavailable")?
            .0;
        let mut request = self
            .agent
            .post(url)
            .header("Authorization", &format!("Bearer {token}"));
        if operation == "pull" {
            request = request
                .config()
                .timeout_global(Some(Duration::from_secs(5)))
                .timeout_recv_response(Some(Duration::from_secs(4)))
                .build();
        }
        let response = request.send_json(body);
        if matches!(response, Err(ureq::Error::StatusCode(401))) {
            self.token = None;
        }
        if operation == "pull"
            && matches!(
                response,
                Err(ureq::Error::Timeout(ureq::Timeout::RecvResponse))
            )
        {
            return Err(PullTimeout.into());
        }
        response.map_err(|error| request_failure(operation, &error))
    }
}

#[derive(Debug)]
struct PullTimeout;

impl std::fmt::Display for PullTimeout {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str("Pub/Sub pull waited for messages")
    }
}

impl Error for PullTimeout {}

#[derive(Debug)]
struct InvalidResponse(&'static str);

impl std::fmt::Display for InvalidResponse {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(fmt, "invalid Pub/Sub {} response", self.0)
    }
}

impl Error for InvalidResponse {}

#[derive(Debug)]
struct RequestFailure(String);

impl std::fmt::Display for RequestFailure {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str(&self.0)
    }
}

impl Error for RequestFailure {}

/// Only returns descriptions composed by this transport from operation names,
/// fixed error categories and HTTP status codes.
pub fn diagnostic_error(error: &(dyn Error + 'static)) -> Option<String> {
    if let Some(error) = error.downcast_ref::<RequestFailure>() {
        return Some(error.to_string());
    }
    if error.is::<InvalidResponse>() || error.is::<PullTimeout>() {
        return Some(error.to_string());
    }
    if error.is::<base64::DecodeError>() {
        return Some("invalid_base64".into());
    }
    if error.is::<serde_json::Error>() {
        return Some("invalid_envelope_json".into());
    }
    None
}

fn request_failure(operation: &str, error: &ureq::Error) -> Box<dyn Error + Send + Sync> {
    let description = match error {
        ureq::Error::StatusCode(code) => format!("{operation} failed (HTTP {code})"),
        ureq::Error::Timeout(_) => format!("{operation} timed out"),
        ureq::Error::HostNotFound => format!("{operation} DNS lookup failed"),
        _ => format!("{operation} network request failed"),
    };
    RequestFailure(description).into()
}

fn resource_id(id: &str) -> bool {
    (3..=255).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphabetic()
        && !id.starts_with("goog")
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.~+%".contains(&c))
}

// Rust on APE uses a Unix path parser even when the loader selects Windows.
pub fn host_path(path: &Path) -> PathBuf {
    #[cfg(cosmo)]
    {
        unsafe extern "C" {
            static __hostos: std::ffi::c_int;
        }
        // Cosmopolitan sets this once at startup. Four is its Windows bit.
        if unsafe { __hostos } == 4 {
            return PathBuf::from(path.to_string_lossy().replace('\\', "/"));
        }
    }
    path.to_path_buf()
}

fn resolve_key_path(config: &Path, key: &Path) -> PathBuf {
    let key = host_path(key);
    if key.is_absolute() || drive_absolute(key.as_os_str().as_encoded_bytes()) {
        key
    } else {
        config.parent().unwrap_or_else(|| Path::new("")).join(key)
    }
}

fn drive_absolute(path: &[u8]) -> bool {
    matches!(path, [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

/// The caller retains this handle for the lifetime of the channel session.
pub fn lock_channel(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let lock = opts.open(path)?;
    // Cosmopolitan's Windows flock locks the current file length.
    if lock.metadata()?.len() == 0 {
        lock.set_len(1)?;
    }
    try_lock(&lock)?;
    Ok(lock)
}

#[cfg(not(cosmo))]
fn try_lock(file: &File) -> std::io::Result<()> {
    fs2::FileExt::try_lock_exclusive(file)
}

#[cfg(cosmo)]
fn try_lock(file: &File) -> std::io::Result<()> {
    use std::{ffi::c_int, os::fd::AsRawFd};
    unsafe extern "C" {
        fn flock(fd: c_int, op: c_int) -> c_int;
        static LOCK_NB: c_int;
    }
    // Linux Rust bakes in LOCK_NB=4, while Cosmopolitan's Windows
    // implementation reads the Win32 nonblocking flag. LOCK_EX is 2.
    if unsafe { flock(file.as_raw_fd(), 2 | LOCK_NB) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 64 * 1024 {
        return Err("guest configuration file is too large".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn hash_id(bytes: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, bytes).as_ref())
}

pub fn new_id() -> Result<String> {
    use ring::rand::SecureRandom;
    let mut bytes = [0; 32];
    rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "could not generate a guest message ID")?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
