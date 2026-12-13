//! Claude Code stream-json integration. Claude owns native sessions; Boxen owns accepted runs.
use crate::{
    Result,
    jobs::{Control, History, Jobs, Run, RunOutcome},
    logging::Level,
    resident_bridge::Bridge,
    runtime::{self, DiagnosticScope, MAX_STREAM_FRAME, OutstandingWork},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_millis(25);
const SETUP: Duration = Duration::from_secs(15);
const STOP: Duration = Duration::from_secs(10);

pub fn discover(home: &Path) -> Option<String> {
    let relative = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    let home = crate::execution::Execution::capture(home)
        .ok()
        .map(|account| account.home);
    let from_path = std::env::var_os("PATH")
        .as_deref()
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(relative))
        .find(|path| path.is_file());
    from_path
        .or_else(|| {
            let path = PathBuf::from(home?).join(".local/bin").join(relative);
            path.is_file().then_some(path)
        })
        .map(|path| path.to_string_lossy().into_owned())
}

enum Frame {
    Data(Value),
    Idle,
    Closed,
}

struct Stream {
    child: Child,
    input: Option<ChildStdin>,
    output: mpsc::Receiver<Result<Value>>,
    scope: DiagnosticScope,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.input.take();
        let status = runtime::kill_process_group(&mut self.child);
        self.scope.diagnostic(
            Level::Debug,
            "claude.process_stopped",
            || json!({"pid":self.child.id(),"exit":status.ok().and_then(|status|status.code())}),
        );
    }
}

impl Stream {
    fn launch(mut command: Command, cwd: &Path, scope: DiagnosticScope) -> Result<Self> {
        runtime::isolate_process_group(&mut command);
        scope.diagnostic(Level::Info, "claude.process_starting", || json!({}));
        let mut child = command
            .args([
                "--print",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--include-partial-messages",
                "--replay-user-messages",
                "--verbose",
                "--strict-mcp-config",
            ])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .inspect_err(|error| {
                scope.diagnostic(
                    Level::Warn,
                    "claude.process_start_failed",
                    || json!({"error_kind":format!("{:?}",error.kind())}),
                );
            })?;
        let input = child.stdin.take();
        let stdout = child.stdout.take().expect("piped Claude stdout");
        let output = runtime::spawn_jsonl_reader(stdout, 64, MAX_STREAM_FRAME, |line| {
            if line.len() as u64 > MAX_STREAM_FRAME {
                return Err("Claude Code stream frame exceeds 4 MiB".into());
            }
            serde_json::from_slice(line)
                .map_err(|_| "Claude Code returned an invalid stream frame".into())
        });
        scope.diagnostic(
            Level::Info,
            "claude.process_started",
            || json!({"pid":child.id()}),
        );
        Ok(Self {
            child,
            input,
            output,
            scope,
        })
    }

    fn send(&mut self, frame: Value) -> Result<()> {
        let input = self.input.as_mut().ok_or("Claude Code input is closed")?;
        runtime::write_jsonl(input, &frame)?;
        self.scope.diagnostic(Level::Trace, "claude.frame_sent", || {
            json!({"type":frame["type"],"subtype":frame["request"]["subtype"],"request_id":frame["request_id"]})
        });
        Ok(())
    }

    fn request(&mut self, id: &str, request: Value) -> Result<()> {
        self.send(json!({"type":"control_request","request_id":id,"request":request}))
    }

    fn receive(&self) -> Result<Frame> {
        match self.output.recv_timeout(WAIT) {
            Ok(frame) => {
                let frame = frame?;
                self.scope
                    .diagnostic(Level::Trace, "claude.frame_received", || {
                        json!({"type":frame["type"],"subtype":frame["subtype"],
                        "request_id":frame["response"]["request_id"]})
                    });
                Ok(Frame::Data(frame))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(Frame::Idle),
            Err(mpsc::RecvTimeoutError::Disconnected) => Ok(Frame::Closed),
        }
    }

    fn setup(&mut self, id: &str, request: Value, resume: Option<&str>) -> Result<Setup> {
        // A missing native session can terminate the process before it reads stdin.
        let sent = self.request(id, request);
        let deadline = Instant::now() + SETUP;
        while !self.scope.cancelled() && Instant::now() < deadline {
            let frame = match self.receive() {
                Ok(Frame::Data(frame)) => frame,
                Ok(Frame::Idle) => continue,
                Ok(Frame::Closed) => {
                    return sent.and(Err("Claude Code stream closed during setup".into()));
                }
                Err(error) => return sent.and(Err(error)),
            };
            if frame["type"] == "result" {
                if let Some(session) = resume
                    && frame["subtype"] == "error_during_execution"
                    && frame["errors"].as_array().is_some_and(|errors| {
                        errors.iter().any(|error| {
                            error.as_str().and_then(|text| {
                                text.strip_prefix("No conversation found with session ID: ")
                            }) == Some(session)
                        })
                    })
                {
                    return Ok(Setup::MissingSession);
                }
                return Err(
                    "Claude Code ended during setup; the executing account's CLI must be usable"
                        .into(),
                );
            }
            let reply = &frame["response"];
            if frame["type"] == "control_response" && reply["request_id"] == id {
                if reply["subtype"] != "success" {
                    return Err(format!("Claude Code rejected setup operation {id}").into());
                }
                let response = &reply["response"];
                if id == "initialize" && signed_out(&response["account"]) {
                    return Err("Claude Code sign-in is required on the executing machine".into());
                }
                return Ok(Setup::Ready(response.clone()));
            }
        }
        Err(format!("Claude Code setup operation {id} did not complete").into())
    }
}

enum Setup {
    Ready(Value),
    MissingSession,
}

fn signed_out(account: &Value) -> bool {
    account["apiProvider"] == "firstParty"
        && account["tokenSource"] == "none"
        && !account["subscriptionType"].is_string()
        && (account["apiKeySource"].is_null() || account["apiKeySource"] == "none")
}

pub fn models(mut command: Command, cwd: &Path, owner: &str) -> Result<Value> {
    command.args([
        "--no-session-persistence",
        "--tools",
        "",
        "--setting-sources",
        "user",
        "--settings",
        r#"{"disableAllHooks":true}"#,
    ]);
    let mut stream = Stream::launch(command, cwd, DiagnosticScope::Catalog(owner.into()))?;
    let Setup::Ready(init) = stream.setup("initialize", json!({"subtype":"initialize"}), None)?
    else {
        return Err("Claude Code returned no catalog session".into());
    };
    let entries = init["models"]
        .as_array()
        .ok_or("Claude Code did not return a model catalog")?;
    if entries.len() > 1024 {
        return Err("Claude Code model catalog exceeds 1024 entries".into());
    }
    let mut seen = HashSet::new();
    let mut choices = Vec::new();
    for entry in entries {
        let id = entry["value"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .ok_or("Claude Code returned an invalid model ID")?;
        if id == "default" || !seen.insert(id) {
            continue;
        }
        let label = entry["displayName"]
            .as_str()
            .filter(|label| !label.is_empty() && label.len() <= 256)
            .unwrap_or(id);
        choices.push(json!({"model":id,"label":label}));
    }
    Ok(json!({"models":choices}))
}

struct Turn<'a> {
    run: &'a Run,
    private: bool,
    secret: &'a str,
    session: Option<String>,
    expected_session: Option<&'a str>,
    answer: String,
    answer_id: String,
    join_text: bool,
    tools: OutstandingWork,
    tasks: OutstandingWork,
    stopped_task: bool,
}

impl Turn<'_> {
    fn redact(&self, text: &str) -> String {
        text.replace(self.secret, "[redacted]")
    }

    fn text(&mut self, text: &str, reasoning: bool) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let text = self.redact(text);
        let text = if !reasoning && self.join_text {
            self.join_text = false;
            format!("\n\n{text}")
        } else {
            text
        };
        if !reasoning {
            if self.answer.len() + text.len() > 3 * 1024 * 1024 {
                return Err("Claude Code response exceeds Boxen's retained message limit".into());
            }
            self.answer.push_str(&text);
        }
        let id = if reasoning {
            "claude-thinking"
        } else {
            &self.answer_id
        };
        self.run
            .append_stream_delta(id, &text, reasoning, "claude", self.private)?;
        Ok(())
    }

    fn project(&mut self, frame: &Value) -> Result<()> {
        match (frame["type"].as_str(), frame["subtype"].as_str()) {
            (Some("system"), Some("init")) => {
                if self.session.is_none() {
                    let session = bounded_id(&frame["session_id"])?;
                    if self
                        .expected_session
                        .is_some_and(|expected| expected != session)
                    {
                        return Err("Claude Code reported a different native session after pinned continuation began; its effects may be uncertain".into());
                    }
                    let model = frame["model"]
                        .as_str()
                        .filter(|model| model.len() <= 256)
                        .map(|model| self.redact(model));
                    self.run.append(
                        "backend_thread",
                        json!({"id":session,"backend":"claude","model":model}),
                    )?;
                    self.run.diagnostic(
                        Level::Info,
                        "claude.session_ready",
                        || json!({"session_id":session,"model":model}),
                        || Value::Null,
                    );
                    self.session = Some(session.into());
                }
            }
            (Some("system"), Some("compact_boundary")) => {
                let metadata = &frame["compact_metadata"];
                let trigger = metadata["trigger"]
                    .as_str()
                    .filter(|trigger| matches!(*trigger, "manual" | "auto"));
                let pre_tokens = metadata["pre_tokens"].as_u64();
                self.run.append(
                    "backend_compaction",
                    json!({"backend":"claude","trigger":trigger,"pre_tokens":pre_tokens}),
                )?;
                self.run.diagnostic(
                    Level::Info,
                    "claude.compaction",
                    || json!({"trigger":trigger,"pre_tokens":pre_tokens}),
                    || Value::Null,
                );
            }
            (Some("stream_event"), _) if frame["parent_tool_use_id"].is_null() => {
                self.stream_event(&frame["event"])?;
            }
            (Some("assistant"), _) => {
                if let Some(blocks) = frame["message"]["content"].as_array() {
                    for block in blocks.iter().filter(|block| block["type"] == "tool_use") {
                        let id = bounded_id(&block["id"])?;
                        self.tools.start(id)?;
                        let input = self.redact(&serde_json::to_string(&block["input"])?);
                        let name = block["name"].as_str().map(|name| self.redact(name));
                        self.run.append(
                            "tool_started",
                            json!({"call_id":id,"tool":name,"backend":"claude",
                            "arguments":serde_json::from_str::<Value>(&input)?,"status":"running",
                            "parent_call_id":frame["parent_tool_use_id"]}),
                        )?;
                    }
                }
            }
            (Some("tool_progress"), _) => {
                let id = bounded_id(&frame["tool_use_id"])?;
                self.run.append(
                    "tool_status",
                    json!({"call_id":id,"backend":"claude",
                    "status":"running","elapsed_seconds":frame["elapsed_time_seconds"]}),
                )?;
            }
            (Some("user"), _) => {
                if let Some(blocks) = frame["message"]["content"].as_array() {
                    for block in blocks.iter().filter(|block| block["type"] == "tool_result") {
                        let id = bounded_id(&block["tool_use_id"])?;
                        self.tools.finish(id);
                        let output = match &block["content"] {
                            Value::String(text) => self.redact(text),
                            value => self.redact(&serde_json::to_string(value)?),
                        };
                        self.run.append(
                            "tool_result",
                            json!({"call_id":id,"backend":"claude",
                            "status":if block["is_error"] == true {"failed"} else {"completed"},
                            "result":output,"output_kind":"aggregate","success":block["is_error"] != true}),
                        )?;
                    }
                }
            }
            (Some("system"), Some("task_started" | "task_updated" | "task_notification")) => {
                let task = bounded_id(&frame["task_id"])?;
                let status = frame["status"].as_str().unwrap_or("running");
                let done = frame["subtype"] == "task_notification"
                    && matches!(status, "completed" | "failed" | "stopped" | "cancelled");
                if done {
                    self.tasks.finish(task);
                    self.stopped_task |= matches!(status, "stopped" | "cancelled");
                } else {
                    self.tasks.start(task)?;
                }
                let description = frame["description"]
                    .as_str()
                    .or_else(|| frame["summary"].as_str())
                    .map(|text| self.redact(text));
                self.run.append(
                    if done {"tool_result"} else if frame["subtype"] == "task_started" {"tool_started"} else {"tool_status"},
                    json!({"call_id":format!("task:{task}"),"native_task_id":task,"parent_call_id":frame["tool_use_id"],
                        "tool":"Background task","backend":"claude","status":status,"result":description,
                        "success":done.then_some(status == "completed")}),
                )?;
                self.run.diagnostic(
                    Level::Debug,
                    "claude.task_activity",
                    || json!({"task_id":task,"settled":done}),
                    || Value::Null,
                );
            }
            _ => {}
        }
        Ok(())
    }

    fn stream_event(&mut self, event: &Value) -> Result<()> {
        let block = match event["type"].as_str() {
            Some("message_start") => {
                self.run.record_managed_model_activity()?;
                let usage = &event["message"]["usage"];
                let input = usage["input_tokens"].as_u64().and_then(|input| {
                    ["cache_creation_input_tokens", "cache_read_input_tokens"]
                        .into_iter()
                        .try_fold(input, |total, field| match usage.get(field) {
                            None | Some(Value::Null) => Some(total),
                            Some(value) => total.checked_add(value.as_u64()?),
                        })
                });
                if let Some(input) = input {
                    self.run.append(
                        "backend_usage",
                        json!({"backend":"claude","input_tokens":input}),
                    )?;
                    self.run.diagnostic(
                        Level::Debug,
                        "claude.input_usage",
                        || json!({"input_tokens":input}),
                        || Value::Null,
                    );
                }
                return Ok(());
            }
            Some("content_block_start") => &event["content_block"],
            Some("content_block_delta") => &event["delta"],
            _ => return Ok(()),
        };
        if let Some(text) = block["text"].as_str() {
            self.text(text, false)?;
        }
        if let Some(text) = block["thinking"].as_str() {
            self.text(text, true)?;
        }
        Ok(())
    }

    fn finish(&self, result: &Value) -> Result<RunOutcome> {
        if interrupted(result) {
            return Ok(RunOutcome::Interrupted(
                "Claude Code reported an interrupted prompt".into(),
            ));
        }
        if result["subtype"] != "success" || result["is_error"] == true {
            let detail = match result["api_error_status"].as_u64() {
                Some(401 | 403) => {
                    "Claude Code could not authorize this request. The executing account's sign-in and selected model determine access."
                }
                Some(429) => "Claude Code reported a usage or rate limit.",
                _ => {
                    "Claude Code reported an unsuccessful prompt. Its completed tool activity remains in the run journal."
                }
            };
            return Ok(RunOutcome::Failed(detail.into()));
        }
        if self.session.is_none() {
            return Err("Claude Code finished without identifying its native session".into());
        }
        self.record_answer(result)?;
        Ok(RunOutcome::Completed(
            "Claude Code completed the prompt and its reported work".into(),
        ))
    }

    fn record_answer(&self, result: &Value) -> Result<()> {
        let answer = if self.answer.is_empty() {
            self.redact(result["result"].as_str().unwrap_or(""))
        } else {
            self.answer.clone()
        };
        self.run
            .append_assistant_message(&self.answer_id, &answer, Some("claude"), self.private)
    }
}

fn interrupted(result: &Value) -> bool {
    matches!(
        result["terminal_reason"].as_str(),
        Some("interrupted" | "aborted_streaming" | "aborted")
    )
}

fn bounded_id(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))
        .ok_or_else(|| "Claude Code returned an invalid native ID".into())
}

pub(crate) fn steering_error(update_id: &Option<String>, uncertain: bool) -> Value {
    let (message, dispatch) = if uncertain {
        (
            "Claude Code did not acknowledge the queued message; its outcome is uncertain",
            "uncertain",
        )
    } else {
        (
            "Claude Code steering requires an active prompt and an empty steering queue",
            "not_sent",
        )
    };
    json!({"message":message,"dispatch":dispatch,"update":{"update_id":update_id}})
}

fn steer_rejected(run: &Run, update_id: &Option<String>, uncertain: bool) -> Result<()> {
    run.diagnostic(
        Level::Info,
        "claude.steering_rejected",
        || json!({"update_id":update_id,"uncertain":uncertain}),
        || Value::Null,
    );
    run.append("control_error", steering_error(update_id, uncertain))?;
    Ok(())
}

struct Steer {
    native_id: String,
    update_id: Option<String>,
    message: Value,
}

fn steering_id() -> Result<String> {
    let hex = crate::state::random_hex()?;
    Ok(format!(
        "{}-{}-4{}-8{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    ))
}

pub(crate) fn preflight_resume(
    binary: &str,
    execution: &crate::execution::Execution,
    cwd: &Path,
    session: &str,
    owner: &str,
) -> Result<()> {
    let mut command = execution.command(binary);
    command.args([
        "--resume",
        session,
        "--no-session-persistence",
        "--tools",
        "",
        "--setting-sources",
        "",
    ]);
    let mut stream = Stream::launch(command, cwd, DiagnosticScope::Catalog(owner.to_owned()))?;
    match stream.setup("initialize", json!({"subtype":"initialize"}), Some(session))? {
        Setup::Ready(_) => Ok(()),
        Setup::MissingSession => {
            Err("Claude Code could not open the transferred native session".into())
        }
    }
}

pub fn execute(
    binary: &str,
    resume: Option<String>,
    run: Arc<Run>,
    controls: mpsc::Receiver<Control>,
    jobs: Arc<Jobs>,
    history: History,
) -> Result<RunOutcome> {
    let record = run.snapshot().record;
    let spec = &record.spec;
    let pinned_session = record
        .resident
        .as_ref()
        .and_then(|resident| resident.promotion.as_ref())
        .map(|promotion| promotion.backend_thread_id.as_str())
        .or(history.claude_transfer.as_deref())
        .or_else(|| {
            history
                .native_import
                .as_ref()
                .map(|import| import.backend_thread_id.as_str())
        });
    if pinned_session.is_some()
        && (resume.as_deref() != pinned_session || history.rebuild_reason.is_some())
    {
        return Ok(RunOutcome::Failed("An imported or promoted Claude Code conversation requires its original native session. The retained conversation remains available.".into()));
    }
    let bridge = match &record.resident {
        Some(resident) => Bridge::start(jobs.clone(), run.clone(), resident.clone())?,
        None => Bridge::start_work(jobs.clone(), run.clone())?,
    };
    let launch = |session: Option<&str>| {
        let mut command = record.execution.as_ref().map_or_else(
            || Command::new(binary),
            |execution| execution.command(binary),
        );
        if crate::access::Access::for_run(record.resident.as_ref()).full() {
            command.args([
                "--permission-mode",
                "bypassPermissions",
                "--allow-dangerously-skip-permissions",
            ]);
        } else {
            command.args(["--permission-mode", "dontAsk"]);
        }
        let model = if spec.model.is_empty() {
            "default"
        } else {
            &spec.model
        };
        command.arg("--model").arg(model);
        if let Some(session) = session {
            command.arg("--resume").arg(session);
        }
        Stream::launch(
            command,
            Path::new(&spec.cwd),
            DiagnosticScope::Run(Arc::clone(&run)),
        )
    };
    let mut rebuild = history.rebuild_reason.clone();
    let native = resume.as_deref().filter(|_| rebuild.is_none());
    let mut stream = launch(native)?;
    let init = stream.setup("initialize", json!({"subtype":"initialize"}), native);
    if run.cancellation_requested() {
        return Ok(RunOutcome::Cancelled(
            "Cancelled before the Claude Code prompt".into(),
        ));
    }
    if matches!(init?, Setup::MissingSession) {
        if pinned_session.is_some() {
            return Ok(RunOutcome::Failed("Claude Code could not find the original native session. Its retained history remains available.".into()));
        }
        rebuild = Some("Claude Code reported that its native session is unavailable.".into());
        drop(stream);
        stream = launch(None)?;
        stream.setup("initialize", json!({"subtype":"initialize"}), None)?;
    }
    let configured = stream.setup(
        "bridge",
        json!({"subtype":"mcp_set_servers",
        "servers":{"boxen":bridge.claude_config()}}),
        None,
    );
    if run.cancellation_requested() {
        return Ok(RunOutcome::Cancelled(
            "Cancelled before the Claude Code prompt".into(),
        ));
    }
    let Setup::Ready(bridge_state) = configured? else {
        return Err("Claude Code did not acknowledge the Boxen connection".into());
    };
    if !bridge_state["errors"]["boxen"].is_null()
        || !bridge_state["added"]
            .as_array()
            .is_some_and(|added| added.iter().any(|name| name == "boxen"))
    {
        return Err("Claude Code could not connect to the Boxen tools".into());
    }
    run.diagnostic(
        Level::Info,
        "claude.bridge_ready",
        || json!({"connected":true}),
        || Value::Null,
    );

    let reconstruction = if let Some(reason) = rebuild {
        run.record_session_rebuilt("claude", resume.as_deref(), &reason, None, None)?;
        history.managed_reconstruction(&reason)?
    } else {
        String::new()
    };
    let private = record.resident.is_some();
    let session = native.filter(|_| reconstruction.is_empty());
    let context = jobs.arrival_context(
        &run,
        &history,
        "the boxen MCP connection",
        crate::agent_tools::daemon_tools(&jobs, private)
            .into_iter()
            .filter(|tool| {
                crate::access::Access::for_run(record.resident.as_ref()).offers(tool.name)
            })
            .map(|tool| tool.name),
    )? + &jobs.managed_context(&run, &record, &reconstruction, session)?;
    run.record_start_events(&record)?;
    if run.cancellation_requested() {
        return Ok(RunOutcome::Cancelled(
            "Cancelled before the Claude Code prompt".into(),
        ));
    }
    run.status("running", "Claude Code is executing on this machine")?;
    run.append(
        "backend_prompt_started",
        json!({"backend":"claude","source":"request"}),
    )?;
    stream.send(json!({"type":"user","message":{"role":"user","content":
        crate::jobs::managed_prompt(&context, &spec.prompt, record.mailbox.is_some())
    },"parent_tool_use_id":null,"session_id":""}))?;

    let mut turn = Turn {
        run: &run,
        private,
        secret: &bridge.token,
        session: None,
        expected_session: pinned_session,
        answer: String::new(),
        answer_id: "claude-answer".into(),
        join_text: false,
        tools: OutstandingWork::default(),
        tasks: OutstandingWork::default(),
        stopped_task: false,
    };
    let mut result = None;
    let mut stop = None;
    let mut stop_acknowledged = false;
    let mut task_stop_requests = HashSet::new();
    let mut pending: Option<Steer> = None;
    let mut waiting_after_result = None;
    let mut prior_answer = None;
    let outcome = (|| -> Result<RunOutcome> {
        loop {
            while let Ok(control) = controls.try_recv() {
                if let Control::Steer {
                    text,
                    attachments,
                    file_context,
                    update_id,
                } = control
                {
                    if result.is_some()
                        || stream.input.is_none()
                        || pending.is_some()
                        || run.cancellation_requested()
                    {
                        steer_rejected(&run, &update_id, false)?;
                        continue;
                    }
                    let native_id = steering_id()?;
                    let content = if file_context.is_empty() {
                        vec![json!({"type":"text","text":text})]
                    } else {
                        crate::jobs::managed_prompt(&file_context, &text, false)
                    };
                    let message = json!({"text":text,"attachments":attachments,"steering":true,"update_id":update_id});
                    pending = Some(Steer {
                        native_id: native_id.clone(),
                        update_id,
                        message: message.clone(),
                    });
                    stream.send(json!({"type":"user","uuid":native_id,"message":{"role":"user","content":content},
                    "parent_tool_use_id":null,"session_id":""}))?;
                    run.append("control", json!({"type":"steer_queued","message":message}))?;
                    run.diagnostic(
                        Level::Info,
                        "claude.steering_queued",
                        || json!({"native_id":native_id}),
                        || Value::Null,
                    );
                }
            }
            if waiting_after_result.is_some_and(|deadline| Instant::now() >= deadline) {
                return Ok(RunOutcome::Interrupted(
                    "Claude Code did not start its queued prompt after the active prompt ended."
                        .into(),
                ));
            }
            if stop.is_none() && run.cancellation_requested() {
                run.append("control", json!({"type":"cancel_requested"}))?;
                if stream.input.is_some() {
                    stream.request("interrupt", json!({"subtype":"interrupt"}))?;
                }
                stop = Some(Instant::now() + STOP);
            }
            if stop.is_some() && stream.input.is_some() {
                for task in turn.tasks.ids() {
                    if task_stop_requests.insert(task.to_owned()) {
                        stream.request(
                            &format!("stop-task:{task}"),
                            json!({"subtype":"stop_task","task_id":task}),
                        )?;
                    }
                }
            }
            if stop.is_some_and(|deadline| Instant::now() >= deadline) {
                return Ok(RunOutcome::Interrupted("Claude Code did not confirm that all work stopped. External effects may have occurred.".into()));
            }

            let frame = match stream.receive()? {
                Frame::Data(frame) => frame,
                Frame::Idle => continue,
                Frame::Closed => {
                    if let Some(result) = &result
                        && stop.is_none()
                        && stream.input.is_none()
                        && turn.tasks.is_empty()
                        && turn.tools.is_empty()
                    {
                        return turn.finish(result);
                    }
                    return Ok(RunOutcome::Interrupted(
                    "Claude Code closed its stream before confirming that all work ended. External effects may have occurred.".into(),
                ));
                }
            };
            if frame["type"] == "user"
                && frame["parent_tool_use_id"].is_null()
                && pending
                    .as_ref()
                    .is_some_and(|steer| frame["uuid"] == steer.native_id)
            {
                let steer = pending.take().unwrap();
                waiting_after_result = None;
                if let Some(previous) = prior_answer.take() {
                    turn.record_answer(&previous)?;
                    turn.answer.clear();
                    turn.join_text = false;
                    turn.answer_id = format!("claude-answer:{}", steer.native_id);
                }
                run.append("user_message", steer.message)?;
                run.diagnostic(
                    Level::Info,
                    "claude.steering_acknowledged",
                    || json!({"update_id":steer.update_id,"native_id":steer.native_id}),
                    || Value::Null,
                );
            }
            if frame["type"] == "control_request" && stream.input.is_some() {
                stream.send(json!({"type":"control_response","response":{"subtype":"error",
                "request_id":frame["request_id"],"error":"This Boxen connection does not provide this Claude Code control."}}))?;
            }
            if frame["type"] == "control_response" {
                let reply = &frame["response"];
                let accepted = reply["subtype"] == "success";
                if reply["request_id"] == "interrupt" {
                    stop_acknowledged = accepted;
                    run.diagnostic(
                        Level::Info,
                        "claude.interrupt_reply",
                        || json!({"accepted":accepted}),
                        || Value::Null,
                    );
                } else if let Some(task) = reply["request_id"]
                    .as_str()
                    .and_then(|id| id.strip_prefix("stop-task:"))
                    && task_stop_requests.contains(task)
                {
                    run.diagnostic(
                        Level::Info,
                        "claude.stop_task_reply",
                        || json!({"task_id":task,"accepted":accepted}),
                        || Value::Null,
                    );
                }
            }
            // A native task notification can cause another prompt even after stdin
            // closes. Claude drains those prompts before closing its output.
            if frame["type"] == "system" && frame["subtype"] == "init" && result.take().is_some() {
                turn.join_text = !turn.answer.is_empty();
                run.append(
                "backend_prompt_started",
                json!({"backend":"claude","source":if pending.is_some() { "queued_or_native_activity" } else { "native_activity" }}),
            )?;
            }
            if frame["type"] == "result" {
                run.append(
                    "backend_prompt_ended",
                    json!({"backend":"claude",
                "stop_reason":frame["stop_reason"],"outstanding_tasks":turn.tasks.len()}),
                )?;
                run.diagnostic(
                    Level::Info,
                    "claude.prompt_ended",
                    || {
                        json!({"subtype":frame["subtype"],
                    "outstanding_tasks":turn.tasks.len(),"outstanding_tools":turn.tools.len()})
                    },
                    || Value::Null,
                );
                if pending.is_some() {
                    prior_answer = Some(frame.clone());
                }
                result = Some(frame.clone());
            }
            turn.project(&frame)?;
            if let Some(result) = &result
                && turn.tasks.is_empty()
                && turn.tools.is_empty()
            {
                if stop.is_none() {
                    if pending.is_some() {
                        waiting_after_result.get_or_insert_with(|| Instant::now() + STOP);
                    } else {
                        stream.input.take();
                    }
                } else if stop_acknowledged {
                    return if turn.stopped_task || interrupted(result) {
                        Ok(RunOutcome::Cancelled(
                            "Claude Code confirmed interruption and its reported work ended".into(),
                        ))
                    } else {
                        turn.finish(result)
                    };
                }
            }
        }
    })();
    // Close admission before draining any requests accepted in the last receive window.
    run.append("claude_steering_closed", json!({}))?;
    if let Some(steer) = pending {
        steer_rejected(&run, &steer.update_id, true)?;
    }
    for control in controls.try_iter() {
        if let Control::Steer { update_id, .. } = control {
            steer_rejected(&run, &update_id, false)?;
        }
    }
    outcome
}
