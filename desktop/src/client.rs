use crate::model::Destination;
use eframe::egui;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::Duration,
};

#[derive(Clone)]
pub struct Client {
    origin: String,
    token: String,
    agent: ureq::Agent,
    local_key: Arc<std::sync::OnceLock<String>>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Pending {
    pub destination: Destination,
    pub spec: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_update: Option<String>,
}
#[derive(Debug)]
pub struct SubmitError {
    pub detail: String,
    // An attachment copy failure never dispatches the start. Only known
    // pre-publication start rejections allow a fresh ID.
    pub safe_to_edit: bool,
}

pub enum Update {
    Campfire(String, Result<Value, String>),
    Runtimes(Destination, u64, Result<crate::runtimes::Catalog, String>),
    RepoObserved(crate::model::ThreadKey, String, Result<Value, String>),
    ModelCatalog(
        crate::model_catalogs::Query,
        Destination,
        u64,
        Result<crate::model_catalogs::Catalog, String>,
    ),
    ThreadReasoning(crate::model::ThreadKey, Result<Value, String>),
    ToolApprovals(String, Result<Value, String>),
    Mail(crate::correspondence::MailUpdate),
    Files(crate::attachments::FileUpdate),
    Steered(crate::model::ThreadKey, String, Result<Value, String>, bool),
    SendChecked(
        crate::thread_view::SendIntent,
        Destination,
        Result<Value, String>,
    ),
    Moved(crate::model::ThreadKey, Result<Value, String>),
    Discovered(Result<Value, String>),
    MachineRenamed(crate::connections::Edit, Result<String, String>),
    Catalog(Destination, Result<Vec<Value>, String>),
    Batch(String, u64, Value),
    WatchError(String, u64, String),
    Followup(String, Result<Pending, String>),
    Submitted(String, Result<Value, SubmitError>),
    Controlled(String, Destination, String, Result<Value, String>),
    AnswerSubmitted(String, Result<Value, String>),
    Held(crate::hold::Reply),
}
pub struct Bus {
    pub tx: SyncSender<Update>,
    pub rx: Receiver<Update>,
    pub ctx: egui::Context,
}
impl Bus {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::sync_channel(256);
        Self { tx, rx, ctx }
    }
    pub fn publisher(&self) -> Publisher {
        Publisher {
            tx: self.tx.clone(),
            ctx: self.ctx.clone(),
        }
    }
}
#[derive(Clone)]
pub struct Publisher {
    tx: SyncSender<Update>,
    ctx: egui::Context,
}
impl Publisher {
    pub(crate) fn send(&self, event: Update) -> bool {
        if self.tx.send(event).is_err() {
            return false;
        }
        self.ctx.request_repaint();
        true
    }
}
impl Client {
    pub fn conversation_head(
        &self,
        destination: &Destination,
        thread: &str,
    ) -> Result<Value, String> {
        match self.operation(destination, json!({"op":"thread_head","thread_id":thread})) {
            Err(error) if error.trim_end().ends_with("unknown peer operation") => {
                let rows = self.run_catalog(destination, &AtomicBool::new(false))?;
                let threads = crate::model::catalog(&destination.key, &rows);
                let head = threads
                    .iter()
                    .find(|entry| entry.key.id == thread)
                    .and_then(|entry| entry.runs.last())
                    .and_then(|run| run["record"]["spec"]["id"].as_str())
                    .ok_or("Conversation is unavailable")?;
                self.operation(destination, json!({"op":"get","id":head}))
            }
            result => result,
        }
    }

    pub fn runtimes(&self, destination: Destination, serial: u64, publisher: Publisher) {
        let client = self.clone();
        std::thread::spawn(move || {
            let result = client
                .operation(&destination, json!({"op":"runtime_info"}))
                .and_then(|value| serde_json::from_value(value).map_err(|error| error.to_string()));
            publisher.send(Update::Runtimes(destination, serial, result));
        });
    }
    pub fn model_catalog(
        &self,
        query: crate::model_catalogs::Query,
        destination: Destination,
        serial: u64,
        publisher: Publisher,
    ) {
        let client = self.clone();
        std::thread::spawn(move || {
            let result = client
                .operation(
                    &destination,
                    json!({"op":query.operation(), "model":query.model}),
                )
                .and_then(|value| serde_json::from_value(value).map_err(|error| error.to_string()));
            publisher.send(Update::ModelCatalog(query, destination, serial, result));
        });
    }
    pub fn tool_approvals(&self, destination: Destination, args: Value, publisher: Publisher) {
        let client = self.clone();
        std::thread::spawn(move || {
            let result = client.operation(&destination, json!({"op":"tool_approvals","args":args}));
            publisher.send(Update::ToolApprovals(destination.key, result));
        });
    }
    pub fn new(origin: String, home: &Path) -> Result<Self, String> {
        // A local capability is never transmitted to a peer or an arbitrary URL.
        let authority = origin
            .strip_prefix("http://")
            .unwrap_or("")
            .trim_end_matches('/');
        let loopback = authority
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|a| a.ip().is_loopback() && a.port() != 0);
        if !loopback {
            return Err("The desktop connection requires a loopback HTTP origin".into());
        }
        let token = std::fs::read_to_string(home.join("control-token"))
            .map_err(|e| format!("Cannot read daemon capability: {e}"))?;
        Ok(Self {
            origin: origin.trim_end_matches('/').into(),
            token: token.trim().into(),
            local_key: Default::default(),
            agent: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(8)))
                .build()
                .into(),
        })
    }
    pub fn discover(&self, publisher: Publisher) {
        let client = self.clone();
        std::thread::spawn(move || {
            publisher.send(Update::Discovered(client.status()));
        });
    }
    pub fn status(&self) -> Result<Value, String> {
        let mut response = self
            .agent
            .get(format!("{}/api/status", self.origin))
            .header("Authorization", format!("Bearer {}", self.token))
            .call()
            .map_err(safe_error)?;
        if !response.status().is_success() {
            return Err(format!("Daemon status: {}", response.status()));
        }
        let status: Value = response.body_mut().read_json().map_err(safe_error)?;
        if let Some(id) = status["identity"].as_str() {
            let _ = self.local_key.set(id.into());
        }
        Ok(status)
    }
    pub fn local(&self) -> Destination {
        Destination {
            key: self.local_key.get().cloned().unwrap_or_default(),
            address: String::new(),
            label: "This machine".into(),
        }
    }
    pub fn operation(&self, dest: &Destination, request: Value) -> Result<Value, String> {
        let mut response = self
            .agent
            .post(format!("{}/api/operation", self.origin))
            .header("Authorization", format!("Bearer {}", self.token))
            .send_json(json!({"peer":dest.key,"address":dest.address,"request":request}))
            .map_err(safe_error)?;
        if !response.status().is_success() {
            let code = response.status().as_u16();
            let detail = response
                .body_mut()
                .with_config()
                .limit(4096)
                .read_to_string()
                .unwrap_or_default();
            return Err(format!("HTTP {code}: {detail}"));
        }
        response.body_mut().read_json().map_err(safe_error)
    }
    pub fn catalog(&self, dest: Destination, publisher: Publisher, stop: Arc<AtomicBool>) {
        let client = self.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let result = client.run_catalog(&dest, &stop);
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                if !publisher.send(Update::Catalog(dest.clone(), result)) {
                    break;
                }
                for _ in 0..20 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
    }
    fn run_catalog(&self, dest: &Destination, stop: &AtomicBool) -> Result<Vec<Value>, String> {
        let mut runs = Vec::new();
        let mut after = Value::Null;
        while !stop.load(Ordering::Relaxed) {
            let page = self.operation(dest, json!({"op":"list","summary_page":{"after":after}}))?;
            // An older daemon treats this as a full list request.
            if after.is_null()
                && let Some(legacy) = page.as_array()
            {
                return Ok(legacy.clone());
            }
            runs.extend(
                page["summaries"]
                    .as_array()
                    .ok_or("Invalid run summaries")?
                    .iter()
                    .cloned(),
            );
            let next = page.get("next_after").ok_or("Missing run summary cursor")?;
            if next.is_null() {
                return Ok(runs);
            }
            let cursor =
                |v: &Value| Some((v["created_at"].as_u64()?, v["id"].as_str()?.to_owned()));
            if cursor(next).is_none_or(|next| Some(next) <= cursor(&after)) {
                return Err("Run summary cursor did not advance".into());
            }
            after = next.clone();
        }
        Err("Run catalog poll stopped".into())
    }
    pub fn followup(
        &self,
        destination: Destination,
        previous: String,
        id: String,
        text: String,
        files: Vec<crate::attachments::FileRef>,
        settings: crate::thread_view::RunSettings,
        publisher: Publisher,
    ) {
        let client = self.clone();
        std::thread::spawn(move || {
            let tag = run_key(&destination.key, &previous);
            let result = client
                .operation(&destination, json!({"op":"get","id":previous}))
                .and_then(|snapshot| {
                    let mut spec = snapshot["record"]["spec"].clone();
                    if spec["id"] != previous || !spec["thread_id"].is_string() {
                        return Err("Invalid follow-up source run".into());
                    }
                    let placement = match client.operation(
                        &destination,
                        json!({"op":"thread_placement","thread_id":spec["thread_id"]}),
                    ) {
                        Ok(place) => Some(place),
                        Err(error) if error.ends_with("unknown peer operation") => None,
                        Err(error) => return Err(error),
                    };
                    if let Some(place) = placement
                        .filter(|p| p["machine"] == destination.key && p["head"] == previous)
                    {
                        spec["cwd"] = place["cwd"].clone();
                        spec["model"] = place["model"].clone();
                    } else if snapshot["record"]["automatic_cwd"] == true {
                        spec["cwd"] = json!("");
                    }
                    if let Some(cwd) = settings.cwd {
                        spec["cwd"] = json!(cwd);
                    }
                    if let Some(model) = settings.model {
                        spec["model"] = json!(model);
                    }
                    if let Some(spec) = spec.as_object_mut() {
                        // The first submission's effort initializes the thread. Later
                        // runs inherit the effort saved on the executing daemon.
                        spec.remove("reasoning_effort");
                        spec.remove("completion_handoff");
                    }
                    spec["id"] = json!(id);
                    spec["prompt"] = json!(text);
                    if files.is_empty() {
                        if let Some(spec) = spec.as_object_mut() {
                            spec.remove("attachments");
                        }
                    } else {
                        spec["attachments"] = json!(files);
                    }
                    Ok(Pending {
                        destination,
                        spec,
                        after: Some(previous),
                        refused_update: None,
                    })
                });
            publisher.send(Update::Followup(tag, result));
        });
    }
    pub fn watch(
        &self,
        dest: Destination,
        id: String,
        after: u64,
        epoch: u64,
        publisher: Publisher,
        stop: Arc<AtomicBool>,
    ) {
        let client = self.clone();
        std::thread::spawn(move || {
            let tag = run_key(&dest.key, &id);
            let result = (|| -> Result<(), String> {
                #[cfg(not(test))]
                let lease = Duration::from_secs(8);
                #[cfg(test)]
                let lease = Duration::from_millis(500);
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_connect(Some(Duration::from_secs(3)))
                    // The loopback controller authenticates the remote peer before
                    // sending headers; address-family fallback can take more than five seconds.
                    .timeout_recv_response(Some(Duration::from_secs(12)))
                    .timeout_recv_body(Some(lease))
                    .build()
                    .into();
                let mut cursor = after;
                'connect: while !stop.load(Ordering::Relaxed) {
                    let mut response=agent.post(format!("{}/api/watch",client.origin)).header("Authorization",format!("Bearer {}",client.token)).send_json(json!({"peer":dest.key,"address":dest.address,"request":{"id":id,"after":cursor}})).map_err(safe_error)?;

                    let mut reader = BufReader::new(response.body_mut().as_reader());
                    while !stop.load(Ordering::Relaxed) {
                        let mut line = String::new();
                        let n = match std::io::Read::take(&mut reader, 8 * 1024 * 1024)
                            .read_line(&mut line)
                        {
                            Ok(n) => n,
                            // A finite observation lease bounds detached workers. Renewals resume
                            // immediately at the last losslessly published sequence, without a UI outage.
                            Err(ref e)
                                if e.get_ref()
                                    .and_then(|e| e.downcast_ref::<ureq::Error>())
                                    .is_some_and(|e| {
                                        matches!(e, ureq::Error::Timeout(ureq::Timeout::RecvBody))
                                    }) =>
                            {
                                continue 'connect;
                            }
                            Err(e) => return Err(safe_error(e)),
                        };
                        if n == 0 {
                            return Err("Observation connection ended; reconnecting".into());
                        }
                        if !line.ends_with('\n') {
                            return Err("Observation batch exceeded the client bound".into());
                        }
                        let batch: Value = serde_json::from_str(&line).map_err(safe_error)?;
                        if let Some(error) = batch["error"].as_str() {
                            return Err(error.into());
                        }
                        let done = batch["done"] == true;
                        if let Some(seq) = batch["events"]
                            .as_array()
                            .and_then(|a| a.last())
                            .and_then(|e| e["seq"].as_u64())
                        {
                            cursor = seq;
                        }
                        if !publisher.send(Update::Batch(tag.clone(), epoch, batch)) {
                            return Ok(());
                        }
                        if done {
                            return Ok(());
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                publisher.send(Update::WatchError(tag, epoch, error));
            }
        });
    }
    pub fn submit(&self, pending: Pending, retry: bool, publisher: Publisher) {
        let client = self.clone();
        std::thread::spawn(move || {
            let id = pending.spec["id"].as_str().unwrap_or("").to_owned();
            let result = client
                .copy_files(&pending.destination, &pending.spec["attachments"])
                .map_err(|detail| SubmitError { detail, safe_to_edit: !retry })
                .and_then(|_| {
                    let operation = if pending.spec["completion_handoff"].is_object() {
                        "start_until_handoff"
                    } else if pending.spec["required_capabilities"]
                        .as_array()
                        .is_some_and(|capabilities| !capabilities.is_empty())
                    {
                        "start_checked"
                    } else {
                        "start"
                    };
                    let mut request = json!({"op":operation,"spec":pending.spec});
                    if let Some(after) = pending.after {
                        request["after"] = json!(after);
                    }
                    client.operation(&pending.destination, request).map_err(|detail| {
                        let safe_to_edit = detail.strip_prefix("HTTP 422: ").is_some_and(|reason| {
                            matches!(reason,
                                "working directory must exist on the executing machine and be absolute"
                                | "automatic working directory cannot be a symbolic link"
                                | "working directory requires a UTF-8 path"
                                | "this prototype allows eight active runs per machine"
                                | "OpenRouter credential file is unavailable on the executing machine"
                                | "OpenRouter credential is not UTF-8"
                                | "OpenRouter credential file contains no single valid key"
                                | "follow-up source is no longer the latest anonymous run"
                                | "thread already has an active run; another request is accepted after it ends, and steering is a separate control operation")
                        });
                        SubmitError { detail, safe_to_edit }
                    })
                });
            publisher.send(Update::Submitted(id, result));
        });
    }
    pub fn respond(&self, destination: Destination, request: Value, publisher: Publisher) {
        let client = self.clone();
        std::thread::spawn(move || {
            let attempt = request["attempt_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let result = client.operation(&destination, request);
            publisher.send(Update::AnswerSubmitted(attempt, result));
        });
    }

    pub fn control(&self, dest: Destination, id: String, action: Value, publisher: Publisher) {
        let client = self.clone();
        std::thread::spawn(move || {
            let text = action["text"].as_str().unwrap_or("").to_owned();
            let result = client.operation(&dest, json!({"op":"control","id":id,"action":action}));
            publisher.send(Update::Controlled(id, dest, text, result));
        });
    }
}
fn safe_error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn run_key(peer: &str, id: &str) -> String {
    format!("{peer}:{id}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delayed_remote_setup_still_delivers_the_retained_batch() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        let home = std::env::temp_dir().join(format!("boxen-delayed-view-{}", crate::new_id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("control-token"), "fixture-only").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            std::thread::sleep(Duration::from_secs(6));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n{\"events\":[{\"seq\":1,\"kind\":\"status\",\"data\":{\"status\":\"completed\"}}],\"done\":true}\n").unwrap();
        });
        let client = Client::new(format!("http://{address}"), &home).unwrap();
        let bus = Bus::new(egui::Context::default());
        client.watch(
            Destination {
                key: "peer".into(),
                label: "Host".into(),
                address: "example.invalid:42424".into(),
            },
            "run".into(),
            0,
            42,
            bus.publisher(),
            Arc::new(AtomicBool::new(false)),
        );
        match bus.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            Update::Batch(_, 42, batch) => assert_eq!(batch["events"][0]["seq"], 1),
            _ => panic!("Delayed setup did not produce a retained batch"),
        }
        server.join().unwrap();
        std::fs::remove_dir_all(home).unwrap();
    }
    #[test]
    fn capability_stays_on_loopback() {
        for url in [
            "https://example.com",
            "http://127.0.0.1:80.evil.test",
            "http://127.0.0.1:80@evil.test",
            "http://127.0.0.1:80/path",
            "http://192.168.1.1:80",
        ] {
            assert!(
                Client::new(url.into(), Path::new("/does-not-exist"))
                    .unwrap_err_or_message()
                    .contains("loopback")
            );
        }
    }
    trait ErrorMessage {
        fn unwrap_err_or_message(self) -> String;
    }
    impl ErrorMessage for Result<Client, String> {
        fn unwrap_err_or_message(self) -> String {
            match self {
                Err(e) => e,
                Ok(_) => panic!("Untrusted capability destination accepted"),
            }
        }
    }
    #[test]
    #[ignore = "scripts/desktop-smoke.py supplies private paired daemons"]
    fn real_daemon_boundary() {
        let home = std::path::PathBuf::from(
            std::env::var_os("BOXEN_GUI_TEST_HOME").expect("fixture home"),
        );
        let client = Client::new(std::env::var("BOXEN_GUI_TEST_URL").unwrap(), &home).unwrap();
        let dest: Destination =
            serde_json::from_str(&std::env::var("BOXEN_GUI_TEST_DEST").unwrap()).unwrap();
        client.status().unwrap();
        let local = client.local();
        let models = Bus::new(egui::Context::default());
        use crate::model_catalogs::Runtime;
        client.model_catalog(Runtime::Codex.into(), local.clone(), 1, models.publisher());
        client.model_catalog(Runtime::Codex.into(), dest.clone(), 2, models.publisher());
        for _ in 0..2 {
            let Update::ModelCatalog(query, machine, _, result) =
                models.rx.recv_timeout(Duration::from_secs(12)).unwrap()
            else {
                panic!("Expected a Codex catalog result");
            };
            assert_eq!(query, Runtime::Codex.into());
            let prefix = if machine.key == local.key {
                "local"
            } else {
                assert_eq!(machine.key, dest.key);
                "remote"
            };
            let catalog = result.unwrap();
            assert_eq!(catalog.models.len(), 2);
            assert_eq!(catalog.models[0].model, format!("{prefix}-primary"));
            assert_eq!(catalog.models[1].model, format!("{prefix}-secondary"));
            let mut catalogs = crate::model_catalogs::Catalogs::default();
            // Real local HTTP or authenticated peer transport delivered the catalog.
            let serial = catalogs.begin(&Runtime::Codex.into(), &machine).unwrap();
            catalogs.received(Runtime::Codex.into(), machine.clone(), serial, Ok(catalog));
            assert!(catalogs.can_choose_reasoning(
                Some(&machine), "codex", &format!("{prefix}-secondary"), "persistent",
            ));
            assert!(!catalogs.can_choose_reasoning(Some(&machine), "codex", "", "persistent"));
            assert!(catalogs.can_choose_reasoning(Some(&machine), "codex", "", "ultra"));
        }
        for (runtime, expected) in [
            (Runtime::Antigravity, ["fixture-default", "fixture-model"]),
            (Runtime::Claude, ["fixture-default", "fixture-other"]),
        ] {
            client.model_catalog(runtime.into(), local.clone(), 3, models.publisher());
            client.model_catalog(runtime.into(), dest.clone(), 4, models.publisher());
            for _ in 0..2 {
                let Update::ModelCatalog(actual, machine, serial, result) =
                    models.rx.recv_timeout(Duration::from_secs(12)).unwrap()
                else {
                    panic!("Expected a managed runtime catalog result");
                };
                assert_eq!(actual, runtime.into());
                if machine.key == local.key {
                    assert_eq!(serial, 3);
                    assert!(result.unwrap_err().contains("unavailable"));
                } else {
                    assert_eq!(machine.key, dest.key);
                    assert_eq!(serial, 4);
                    let catalog = result.unwrap();
                    let ids = catalog
                        .models
                        .iter()
                        .map(|model| model.model.as_str())
                        .collect::<Vec<_>>();
                    assert_eq!(ids, expected);
                }
            }
        }
        client.runtimes(local.clone(), 1, models.publisher());
        client.runtimes(dest.clone(), 2, models.publisher());
        let mut seen = std::collections::HashSet::new();
        for _ in 0..2 {
            let Update::Runtimes(machine, serial, result) =
                models.rx.recv_timeout(Duration::from_secs(12)).unwrap()
            else {
                panic!("Expected a host runtime catalog");
            };
            assert!(seen.insert(machine.key.clone()));
            let catalog = result.unwrap();
            let configured = catalog.available().collect::<Vec<_>>();
            if machine.key == local.key {
                assert_eq!(serial, 1);
                assert_eq!(configured, ["codex"]);
            } else {
                assert_eq!(machine.key, dest.key);
                assert_eq!(serial, 2);
                assert_eq!(configured, ["codex", "antigravity", "claude"]);
            }
        }
        let id = crate::new_id();
        let spec = json!({"id":id,"thread_id":id,"backend":"codex","cwd":home,"model":"remote-secondary","reasoning_effort":"low","prompt":"SLOW desktop transport proof"});
        let first = client
            .operation(&dest, json!({"op":"start","spec":spec}))
            .unwrap();
        assert_eq!(first["record"]["spec"]["id"], id);
        let bus = Bus::new(egui::Context::default());
        let stop = Arc::new(AtomicBool::new(false));
        client.watch(
            dest.clone(),
            id.clone(),
            0,
            0,
            bus.publisher(),
            stop.clone(),
        );
        let mut transcript = crate::model::Transcript::default();
        let mut saw_live = false;
        while !saw_live {
            match bus.rx.recv_timeout(Duration::from_secs(12)).unwrap() {
                Update::Batch(_, _, batch) => {
                    for event in batch["events"].as_array().unwrap() {
                        transcript.apply(event).unwrap();
                        if event["data"]["method"] == "item/commandExecution/outputDelta" {
                            saw_live = true;
                            assert_ne!(batch["done"], true);
                        }
                    }
                }
                Update::WatchError(_, _, error) => panic!("{error}"),
                _ => {}
            }
        }
        assert_eq!(
            transcript.context,
            Some(crate::model::ContextMeasure::Codex {
                tokens: 88,
                window: 100
            })
        );
        stop.store(true, Ordering::Relaxed);
        let cursor = transcript.seq;
        let replay = Bus::new(egui::Context::default());
        client.watch(
            dest.clone(),
            id.clone(),
            cursor,
            0,
            replay.publisher(),
            Arc::new(AtomicBool::new(false)),
        );
        loop {
            match replay.rx.recv_timeout(Duration::from_secs(12)).unwrap() {
                Update::Batch(_, _, batch) => {
                    for event in batch["events"].as_array().unwrap() {
                        assert!(event["seq"].as_u64().unwrap() > cursor);
                        transcript.apply(event).unwrap();
                    }
                    if batch["done"] == true {
                        break;
                    }
                }
                Update::WatchError(_, _, error) => panic!("{error}"),
                _ => {}
            }
        }
        assert!(transcript.rows.iter().any(|r| r.label == "Thinking"));
        assert_eq!(
            transcript.context,
            Some(crate::model::ContextMeasure::Codex {
                tokens: 22,
                window: 100
            })
        );
        assert_eq!(
            transcript
                .rows
                .iter()
                .filter(|row| row.text == "Codex reported compaction")
                .count(),
            1
        );
        assert!(
            transcript
                .rows
                .iter()
                .any(|r| r.text.contains("Fixture result"))
        );
        let rejected = client
            .operation(
                &dest,
                json!({"op":"control","id":id,"action":{"type":"steer","text":"late update"}}),
            )
            .unwrap_err();
        assert_eq!(rejected.trim_end(), "HTTP 422: run is no longer active");
        let settled = client.conversation_head(&dest, &id).unwrap();
        assert_eq!(settled["record"]["spec"]["id"], id);
        assert_eq!(settled["status"], "completed");
        assert_eq!(settled["last_seq"], transcript.seq);
        // Same-ID submission is an observation-safe reconciliation, never a second accepted effect.
        client
            .operation(&dest, json!({"op":"start","spec":spec}))
            .unwrap();
        let runs = client.run_catalog(&dest, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            runs.iter()
                .filter(|r| r["record"]["spec"]["id"] == id)
                .count(),
            1
        );
        let next = crate::new_id();
        let followup = Bus::new(egui::Context::default());
        use base64::{Engine, engine::general_purpose::STANDARD};
        use sha2::{Digest, Sha256};
        let original = b"fixture follow-up attachment";
        let file = crate::attachments::FileRef {
            name: "fixture.txt".into(),
            digest: format!("{:x}", Sha256::digest(original)),
            size: original.len() as u64,
        };
        client.status().unwrap();
        client.operation(&client.local(),json!({"op":"attachment","action":"write","file":file,"offset":0,"data":STANDARD.encode(original)})).unwrap();
        let repo = home.parent().unwrap().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let selected_model = "fixture-second-model";
        let cwd = repo.to_str().unwrap().to_owned();
        client.followup(
            dest.clone(),
            id.clone(),
            next.clone(),
            "WORKSPACE_SETTINGS_FIXTURE".into(),
            vec![file.clone()],
            crate::thread_view::RunSettings {
                target: None,
                cwd: Some(cwd.clone()),
                model: Some(selected_model.into()),
            },
            followup.publisher(),
        );
        let pending = match followup.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            Update::Followup(_, result) => result.unwrap(),
            _ => panic!("Catalog entry could not prepare a follow-up"),
        };
        let mut expected = first["record"]["spec"].clone();
        expected.as_object_mut().unwrap().remove("reasoning_effort");
        expected["id"] = json!(next);
        expected["prompt"] = json!("WORKSPACE_SETTINGS_FIXTURE");
        expected["cwd"] = json!(cwd);
        expected["model"] = json!(selected_model);
        expected["attachments"] = json!([file]);
        assert_eq!(pending.spec, expected);
        let submitted = Bus::new(egui::Context::default());
        assert_eq!(pending.after.as_deref(), Some(id.as_str()));
        client.submit(pending.clone(), false, submitted.publisher());
        match submitted.rx.recv_timeout(Duration::from_secs(20)).unwrap() {
            Update::Submitted(id, result) => {
                assert_eq!(id, next);
                assert_eq!(result.unwrap()["record"]["spec"], expected);
            }
            _ => panic!("Follow-up with the original was not accepted"),
        }
        let replay = Bus::new(egui::Context::default());
        client.watch(
            dest.clone(),
            next.clone(),
            0,
            0,
            replay.publisher(),
            Arc::new(AtomicBool::new(false)),
        );
        let mut settings_changed = false;
        let mut confirmed_model = false;
        loop {
            match replay.rx.recv_timeout(Duration::from_secs(12)).unwrap() {
                Update::Batch(_, _, batch) => {
                    for event in batch["events"].as_array().unwrap() {
                        settings_changed |= event["kind"] == "execution_settings_changed"
                            && event["data"]["previous_run_id"] == id;
                        confirmed_model |= event["kind"] == "backend_thread"
                            && event["data"]["model"] == selected_model;
                    }
                    if batch["done"] == true {
                        assert_eq!(batch["snapshot"]["status"], "completed");
                        break;
                    }
                }
                Update::WatchError(_, _, error) => panic!("{error}"),
                _ => {}
            }
        }
        assert!(settings_changed && confirmed_model);
        let retry = client
            .operation(&dest, json!({"op":"start","after":id,"spec":pending.spec}))
            .unwrap();
        assert_eq!(retry["status"], "completed");
        let mut stale = pending.spec;
        stale["id"] = json!(crate::new_id());
        assert!(
            client
                .operation(&dest, json!({"op":"start","after":id,"spec":stale}))
                .unwrap_err()
                .contains("no longer the latest")
        );
        let runs = client.run_catalog(&dest, &AtomicBool::new(false)).unwrap();
        let conversations = crate::model::catalog(&dest.key, &runs);
        let reopened = conversations
            .iter()
            .find(|thread| thread.key.id == id)
            .unwrap();
        assert_eq!(reopened.runs.len(), 2);
        let head = client.conversation_head(&dest, &id).unwrap();
        assert_eq!(head["record"]["spec"]["id"], next);
        let retained = client
            .operation(
                &dest,
                json!({"op":"attachment","action":"read","file":file,"offset":0}),
            )
            .unwrap();
        assert_eq!(
            STANDARD.decode(retained["data"].as_str().unwrap()).unwrap(),
            original
        );
        println!(
            "Remote native client: thinking, incremental tool output, detached replay, final response, exact-ID retry and attachment follow-up passed"
        );
    }
}
