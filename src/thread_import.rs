//! Read-only history import; future execution resumes the original native thread.
use super::*;
use crate::codex_reader::NativeReader;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::time::Instant;

#[path = "claude_history.rs"]
mod claude_history;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum NativeBackend {
    #[default]
    Codex,
    Claude,
}

impl NativeBackend {
    fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: String,
    pub backend_thread_id: String,
    #[serde(default)]
    backend: NativeBackend,
    cwd: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Provenance {
    pub backend_thread_id: String,
    pub metadata: Value,
    pub imported_at: u64,
    pub history_sha256: String,
    pub turn_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_cwd: Option<String>,
}

fn native_id(id: &str) -> Result<()> {
    if id.len() != 36
        || !id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err("native thread import requires a UUID session ID".into());
    }
    Ok(())
}

impl Jobs {
    fn prior_import(&self, owner: &str, spec: &Request) -> Result<Option<Snapshot>> {
        valid_id(&spec.id)?;
        native_id(&spec.backend_thread_id)?;
        match (spec.backend, spec.cwd.as_deref()) {
            (NativeBackend::Codex, None) => {}
            (NativeBackend::Claude, Some(cwd)) if Path::new(cwd).is_absolute() && cwd.len() <= 4096 => {}
            _ => return Err("Claude Code import takes an absolute working directory; Codex obtains it from the native thread".into()),
        }
        let runs = self.runs.lock().unwrap();
        if let Some(run) = runs.get(&spec.id) {
            let old = run.snapshot();
            if old.record.owner == owner
                && old.record.spec.backend == spec.backend.id()
                && old.record.imported.as_ref().is_some_and(|p| {
                    p.backend_thread_id == spec.backend_thread_id && p.source_cwd == spec.cwd
                })
            {
                return Ok(Some(old));
            }
            return Err("import ID already belongs to a different request or owner".into());
        }
        if runs.values().any(|run| {
            let inner = run.inner.lock().unwrap();
            let snapshot = &inner.snapshot;
            snapshot.record.spec.backend == spec.backend.id()
                && snapshot
                    .backend_thread
                    .as_ref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&spec.backend_thread_id))
        }) {
            return Err("native thread is already registered on this daemon; its existing Boxen conversation retains ownership".into());
        }
        if self.residents.all().iter().any(|r| r.id == spec.id) {
            return Err("import ID already belongs to a resident".into());
        }
        Ok(None)
    }

    pub fn import_native(&self, owner: &str, mut spec: Request) -> Result<Snapshot> {
        if spec.backend == NativeBackend::Claude {
            spec.backend_thread_id.make_ascii_lowercase();
        }
        self.read_and_import(owner, &spec).inspect_err(|_| {
            logging::record(
                Level::Warn,
                Target::Workload,
                "thread_import.rejected",
                Context::run(&spec.id, &spec.id, owner),
                || json!({"backend":spec.backend.id()}),
                || Value::Null,
            );
        })
    }

    fn read_and_import(&self, owner: &str, spec: &Request) -> Result<Snapshot> {
        logging::record(
            Level::Info,
            Target::Workload,
            "thread_import.requested",
            Context::run(&spec.id, &spec.id, owner),
            || json!({"backend":spec.backend.id(),"backend_thread_id":spec.backend_thread_id}),
            || Value::Null,
        );
        if let Some(old) = self.prior_import(owner, spec)? {
            logging::record(
                Level::Debug,
                Target::Workload,
                "thread_import.reused",
                Context::run(&spec.id, &spec.id, owner),
                || json!({"backend_thread_id":spec.backend_thread_id}),
                || Value::Null,
            );
            return Ok(old);
        }
        // Native I/O never holds the workload admission/transition mutex.
        let execution = crate::execution::Execution::capture(
            self.directory.parent().ok_or("run directory has no home")?,
        )?;
        if execution.desktop_available == Some(false)
            && execution.mode == crate::execution::Mode::UserSession
        {
            return Err(
                "native history import awaits the configured account's macOS login session".into(),
            );
        }
        let (metadata, turns) = match spec.backend {
            NativeBackend::Codex => self.read_codex_history(owner, spec, &execution)?,
            NativeBackend::Claude => {
                if self.claude_path.is_none() {
                    return Err("Claude Code is unavailable on the executing machine".into());
                }
                let source = claude_history::read(
                    &execution,
                    &spec.backend_thread_id,
                    spec.cwd.as_deref().unwrap(),
                )?;
                logging::record(
                    Level::Debug,
                    Target::Runtime,
                    "thread_import.claude_history_read",
                    Context::run(&spec.id, &spec.id, owner),
                    || json!({"backend_thread_id":spec.backend_thread_id,"turns":source.1.len()}),
                    || Value::Null,
                );
                source
            }
        };
        let cwd = metadata["cwd"]
            .as_str()
            .filter(|cwd| Path::new(cwd).is_absolute())
            .ok_or("native working directory is not absolute on this host")?
            .to_owned();
        let model = metadata["model"].as_str().unwrap_or("").to_owned();
        let digest = state::hex(&Sha256::digest(serde_json::to_vec(&turns)?));
        let _transition = self.transitions.lock().unwrap();
        if let Some(old) = self.prior_import(owner, spec)? {
            logging::record(
                Level::Debug,
                Target::Workload,
                "thread_import.reused",
                Context::run(&spec.id, &spec.id, owner),
                || json!({"backend_thread_id":spec.backend_thread_id}),
                || Value::Null,
            );
            return Ok(old);
        }
        let mut runs = self.runs.lock().unwrap();
        let at = now().max(
            runs.values()
                .map(|r| r.snapshot().record.created_at)
                .max()
                .unwrap_or(0)
                .saturating_add(1),
        );
        let record = Record {
            delegated_from: None,
            reasoning_effort: None,
            execution: None,
            automatic_cwd: false,
            after: None,
            execution_change: None,
            transcript_import: None,
            runtime_policy: Default::default(),
            resolved_inference_model: None,
            imported: Some(Provenance {
                backend_thread_id: spec.backend_thread_id.clone(),
                metadata,
                imported_at: at,
                history_sha256: digest,
                turn_count: turns.len(),
                source_cwd: spec.cwd.clone(),
            }),
            observations: Vec::new(),
            scheduled: None,
            resident: None,
            recovery: None,
            mailbox: None,
            spec: Spec {
                completion_handoff: None,
                required_capabilities: Default::default(),
                reasoning_effort: None,
                attachments: vec![],
                context: None,
                resident_id: None,
                id: spec.id.clone(),
                thread_id: spec.id.clone(),
                backend: spec.backend.id().into(),
                cwd,
                model,
                prompt: String::new(),
            },
            owner: owner.into(),
            created_at: at,
        };
        let mut events = vec![
            Event {
                seq: 1,
                at,
                kind: "thread_imported".into(),
                data: json!({"backend":spec.backend.id(),"backend_thread_id":spec.backend_thread_id,"history":match spec.backend { NativeBackend::Codex => "Public native turn/item snapshot", NativeBackend::Claude => "Active native branch user and assistant text snapshot" },"turn_count":turns.len()}),
            },
            Event {
                seq: 2,
                at,
                kind: "backend_thread".into(),
                data: json!({"id":spec.backend_thread_id,"imported":true}),
            },
        ];
        let mut append = |kind: &str, data: Value| -> Result<()> {
            if serde_json::to_vec(&data)?.len() > 4 * 1024 * 1024 - 1024 {
                return Err("native history item exceeds the retained event bound; no snapshot was accepted".into());
            }
            events.push(Event {
                seq: events.len() as u64 + 1,
                at,
                kind: kind.into(),
                data,
            });
            Ok(())
        };
        for mut turn in turns {
            if spec.backend == NativeBackend::Claude {
                for message in turn.as_array().ok_or("native text turn is not an array")? {
                    append(
                        if message["role"] == "user" {
                            "user_message"
                        } else {
                            "assistant_message"
                        },
                        message.clone(),
                    )?;
                }
                continue;
            }
            let items = turn
                .as_object_mut()
                .ok_or("native turn is not an object")?
                .remove("items")
                .ok_or("native turn has no items")?;
            let turn_id = turn["id"]
                .as_str()
                .ok_or("native turn has no ID")?
                .to_string();
            append("codex_import_turn", json!({"turn":turn,"historical":true}))?;
            for item in items
                .as_array()
                .ok_or("native turn items are not an array")?
            {
                if item["type"] == "userMessage" {
                    let text = item["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|c| c["type"] == "text")
                        .filter_map(|c| c["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    append(
                        "user_message",
                        json!({"text":text,"historical":true,"native_turn_id":turn_id,"native_item_id":item["id"]}),
                    )?;
                }
                append(
                    "backend",
                    json!({"method":"item/completed","params":{"threadId":spec.backend_thread_id,"turnId":turn_id,"item":item},"historical":true}),
                )?;
            }
        }
        append(
            "status",
            json!({"status":"completed","detail":"History snapshot imported; import did not execute a model turn."}),
        )?;
        let snapshot = self.publish_history(record, events, &mut runs)?;
        logging::record(
            Level::Info,
            Target::Workload,
            "thread_import.accepted",
            Context::run(&spec.id, &spec.id, owner),
            || json!({"backend_thread_id":spec.backend_thread_id,"turn_count":snapshot.record.imported.as_ref().map(|p|p.turn_count)}),
            || Value::Null,
        );
        Ok(snapshot)
    }

    fn read_codex_history(
        &self,
        owner: &str,
        spec: &Request,
        execution: &crate::execution::Execution,
    ) -> Result<(Value, Vec<Value>)> {
        let mut reader =
            NativeReader::open(&self.codex_path, owner, execution, "thread_import", None)?;
        let mut metadata = reader.request(
            "thread/read",
            json!({"threadId":spec.backend_thread_id,"includeTurns":false}),
        )?["thread"]
            .clone();
        if metadata["id"] != spec.backend_thread_id {
            return Err("native thread read returned a different identity".into());
        }
        metadata
            .as_object_mut()
            .ok_or("invalid native thread metadata")?
            .remove("turns");
        if serde_json::to_vec(&metadata)?.len() > 256 * 1024 {
            return Err("native thread metadata exceeds 256 KiB; no import was accepted".into());
        }
        let turns = read_history(&mut reader, owner, &spec.backend_thread_id)?;
        let after = reader.request(
            "thread/read",
            json!({"threadId":spec.backend_thread_id,"includeTurns":false}),
        )?["thread"]
            .clone();
        for key in ["id", "updatedAt", "cwd", "model", "modelProvider"] {
            if metadata[key] != after[key] {
                return Err("native thread changed during import; no snapshot was accepted and a retry can read its current history".into());
            }
        }
        Ok((metadata, turns))
    }
}

fn read_history(reader: &mut NativeReader, owner: &str, id: &str) -> Result<Vec<Value>> {
    let mut turns = Vec::new();
    let mut cursor: Option<String> = None;
    let mut cursors = HashSet::new();
    let mut ids = HashSet::new();
    let mut bytes = 0usize;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if Instant::now() >= deadline {
            return Err(
                "native history exceeded the import deadline; no partial snapshot was accepted"
                    .into(),
            );
        }
        let page=reader.request("thread/turns/list",json!({"threadId":id,"cursor":cursor,"limit":10,"sortDirection":"asc","itemsView":"full"}))?;
        let rows = page["data"]
            .as_array()
            .ok_or("native history returned no turn page")?;
        logging::record(
            Level::Debug,
            Target::Runtime,
            "thread_import.history_page",
            Context::peer(owner),
            || json!({"backend_thread_id":id,"turns":rows.len(),"has_more":!page["nextCursor"].is_null()}),
            || Value::Null,
        );
        for turn in rows {
            let tid = turn["id"].as_str().ok_or("native history turn has no ID")?;
            if !ids.insert(tid.to_string()) {
                return Err("native history repeated a turn; no snapshot was accepted".into());
            }
            if !turn["items"].is_array() || turn["itemsView"].as_str().is_some_and(|v| v != "full")
            {
                return Err(
                    "native history did not return full turn items; no snapshot was accepted"
                        .into(),
                );
            }
            if turn["status"] == "inProgress" {
                return Err("native thread has an in-progress turn; import can capture its completed history after execution stops".into());
            }
            bytes += serde_json::to_vec(turn)?.len();
            if bytes > 64 * 1024 * 1024 || turns.len() >= 10000 {
                return Err("native history exceeds the 64 MiB/10000-turn import bound; no partial snapshot was accepted".into());
            }
            turns.push(turn.clone());
        }
        match page["nextCursor"].as_str() {
            Some(next) if next.len() <= 4096 && cursors.insert(next.to_string()) => {
                cursor = Some(next.to_string())
            }
            Some(_) => return Err(
                "native history cursor repeated or exceeded its bound; no snapshot was accepted"
                    .into(),
            ),
            None if page["nextCursor"].is_null() => break,
            None => return Err("native history cursor is invalid".into()),
        }
    }
    Ok(turns)
}

impl Jobs {
    pub(super) fn publish_history(
        &self,
        record: Record,
        events: Vec<Event>,
        runs: &mut HashMap<String, Arc<Run>>,
    ) -> Result<Snapshot> {
        let id = record.spec.id.clone();
        let staging = self
            .directory
            .parent()
            .ok_or("runs parent unavailable")?
            .join("import-staging")
            .join(state::random_hex()?);
        state::private_dir(&staging)?;
        state::write_new(&staging.join("record.json"), &serde_json::to_vec(&record)?)?;
        let published = self.directory.join(&id);
        let mut journal = Journal::new(published.join("events.jsonl"));
        let mut snapshot = Snapshot {
            record,
            status: "starting".into(),
            backend_thread: None,
            native_prompt: None,
            last_seq: 0,
            activation_input_seq: None,
        };
        let mut bytes = Vec::new();
        for event in events {
            let start = bytes.len();
            serde_json::to_writer(&mut bytes, &event)?;
            bytes.push(b'\n');
            project(&mut snapshot, &event);
            journal.index_event(&event, bytes.len() - start);
        }
        state::write_new(&staging.join("events.jsonl"), &bytes)?;
        // Interrupted staging is never a run; complete files are published together.
        fs::rename(&staging, &published)?;
        runs.insert(
            snapshot.record.spec.id.clone(),
            Arc::new(Run {
                inner: Mutex::new(Inner {
                    cancel_requested: false,
                    snapshot: snapshot.clone(),
                    journal,
                    control: None,
                }),
                changed: Condvar::new(),
            }),
        );

        Ok(snapshot)
    }
}
