//! Capabilities that Boxen can resolve at admission without starting inference.
use crate::{
    Result,
    jobs::Run,
    logging::{self, Context, Level, Target},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Command, ExitStatus},
    sync::{Arc, mpsc},
};

pub(crate) const MAX_STREAM_FRAME: u64 = 4 * 1024 * 1024;

#[derive(Clone)]
pub(crate) enum DiagnosticScope {
    Run(Arc<Run>),
    Catalog(String),
}

impl DiagnosticScope {
    pub(crate) fn diagnostic(&self, level: Level, event: &str, fields: impl FnOnce() -> Value) {
        match self {
            Self::Run(run) => run.diagnostic(level, event, fields, || Value::Null),
            Self::Catalog(owner) => logging::record(
                level,
                Target::Runtime,
                event,
                Context::peer(owner),
                fields,
                || Value::Null,
            ),
        }
    }

    pub(crate) fn cancelled(&self) -> bool {
        matches!(self, Self::Run(run) if run.cancellation_requested())
    }
}

pub(crate) fn isolate_process_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = command;
}

pub(crate) fn kill_process_group(child: &mut Child) -> std::io::Result<ExitStatus> {
    #[cfg(unix)]
    {
        // SAFETY: the child leads a dedicated process group created by isolate_process_group.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    }
    let _ = child.kill();
    child.wait()
}

pub(crate) fn write_jsonl(writer: &mut impl Write, frame: &Value) -> Result<()> {
    serde_json::to_writer(&mut *writer, frame)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

pub(crate) fn spawn_jsonl_reader<R, F>(
    reader: R,
    capacity: usize,
    max_line: u64,
    mut parse: F,
) -> mpsc::Receiver<Result<Value>>
where
    R: Read + Send + 'static,
    F: FnMut(&[u8]) -> Result<Value> + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel(capacity);
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut line = Vec::new();
        loop {
            line.clear();
            let frame = match reader
                .by_ref()
                .take(max_line + 1)
                .read_until(b'\n', &mut line)
            {
                Ok(0) => break,
                Ok(_) => parse(&line),
                Err(error) => Err(error.into()),
            };
            let failed = frame.is_err();
            if tx.send(frame).is_err() || failed {
                break;
            }
        }
    });
    rx
}

/// Native work that has started and whose settlement remains outstanding.
#[derive(Default)]
pub(crate) struct OutstandingWork {
    items: HashSet<String>,
}

impl OutstandingWork {
    pub(crate) fn start(&mut self, id: &str) -> Result<()> {
        if id.is_empty() || id.len() > 1024 {
            return Err("The runtime reported an invalid work item ID".into());
        }
        if self.items.len() >= 4096 && !self.items.contains(id) {
            return Err("The runtime exceeded the outstanding work limit".into());
        }
        self.items.insert(id.to_owned());
        Ok(())
    }

    pub(crate) fn finish(&mut self, id: &str) {
        self.items.remove(id);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(crate) fn ids(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(String::as_str)
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    Codex,
    OpenRouter,
    ChatCompletions,
    Antigravity,
    Claude,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    LiveSteering,
    QueuedSteering,
    InputResponses,
    NativeSessionResume,
    LateActivity,
    ScheduledHandoff,
}

impl Capability {
    pub const ALL: [Self; 6] = [
        Self::LiveSteering,
        Self::QueuedSteering,
        Self::InputResponses,
        Self::NativeSessionResume,
        Self::LateActivity,
        Self::ScheduledHandoff,
    ];
}

pub type Requirements = BTreeSet<Capability>;

impl Backend {
    pub const ALL: [Self; 4] = [
        Self::Codex,
        Self::OpenRouter,
        Self::Antigravity,
        Self::Claude,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::OpenRouter => "openrouter",
            Self::ChatCompletions => "chat-completions",
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
        }
    }

    pub fn parse(id: &str) -> Result<Self> {
        if let Some(name) = id.strip_prefix("chat-completions:")
            && valid_endpoint_name(name)
        {
            return Ok(Self::ChatCompletions);
        }
        Self::ALL
            .into_iter()
            .find(|backend| backend.id() == id)
            .ok_or_else(|| "unsupported backend".into())
    }

    pub fn is_inference(self) -> bool {
        matches!(self, Self::OpenRouter | Self::ChatCompletions)
    }

    fn capabilities(self, resident: bool) -> impl Iterator<Item = Capability> {
        use Capability::*;
        let capabilities: &[Capability] = match self {
            Self::Codex => &[
                LiveSteering,
                InputResponses,
                NativeSessionResume,
                LateActivity,
            ],
            Self::OpenRouter | Self::ChatCompletions => &[QueuedSteering],
            Self::Claude => &[NativeSessionResume, LateActivity, QueuedSteering],
            Self::Antigravity => &[
                LiveSteering,
                InputResponses,
                NativeSessionResume,
                LateActivity,
            ],
        };
        capabilities
            .iter()
            .copied()
            .filter(move |capability| {
                !resident || !matches!(capability, LiveSteering | QueuedSteering)
            })
            .chain(resident.then_some(ScheduledHandoff))
    }

    pub fn require(self, requested: &Requirements, resident: bool) -> Result<()> {
        for capability in requested {
            if !self
                .capabilities(resident)
                .any(|supported| supported == *capability)
            {
                let name = serde_json::to_value(capability)?;
                let scope = if resident {
                    "resident activation"
                } else {
                    "anonymous request"
                };
                return Err(
                    format!("{} cannot accept a {scope} requiring {name}", self.id()).into(),
                );
            }
        }
        Ok(())
    }

    pub fn describe(self, configured: bool) -> Value {
        let mut info = match self {
            Self::Codex => json!({"kind":"managed","protocol":"app_server","input":["text"],
                "attachment_transport":"retained_file_path", "tools":true, "full_access":true,"resident":true}),
            Self::OpenRouter | Self::ChatCompletions => {
                json!({"kind":"built_in","default_model":crate::inference::DEFAULT_MODEL,
                "input":["text","image","audio","video","file"],"native_read":true,
                "context_policies":["summary","verbatim"],"default_ephemeral_context":"summary",
                "default_resident_context":"verbatim","history_tool":true,"model_provider_support_required":true,
                "tools":true,"full_access":true,"resident":true})
            }
            Self::Antigravity => json!({"kind":"managed","protocol":"acp","input":["text"],
                "attachment_transport":"retained_file_path","tools":true,"full_access":true,"resident":true,
                "model_selection":"native_session","controls":["cancel","steer_during_prompt","respond"]}),
            Self::Claude => json!({"kind":"managed","protocol":"stream_json","input":["text"],
                "attachment_transport":"retained_file_path","tools":true,"full_access":true,"resident":true,
                "model_selection":"native_session","controls":["cancel","steer_queued"]}),
        };
        info["id"] = json!(self.id());
        info["configured"] = json!(configured);
        info["resident_access_modes"] = crate::access::choices(self.id());
        info["request_capabilities"] = json!(self.capabilities(false).collect::<Vec<_>>());
        info["activation_capabilities"] = json!(self.capabilities(true).collect::<Vec<_>>());
        info
    }
}

pub fn valid_endpoint_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn is_inference(id: &str) -> bool {
    Backend::parse(id).is_ok_and(Backend::is_inference)
}

pub fn requirements(value: Option<&Value>) -> Result<Requirements> {
    value
        .map(|value| serde_json::from_value(value.clone()).map_err(Into::into))
        .unwrap_or_else(|| Ok(Requirements::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn jsonl_reader_streams_valid_and_stops_on_oversize() {
        let data = b"{\"ok\":1}\n{\"ok\":2}\n{\"too\":\"long_payload\"}\n{\"ok\":3}\n";
        let rx = spawn_jsonl_reader(Cursor::new(data.to_vec()), 4, 16, |line| {
            if line.len() > 16 {
                return Err("frame exceeds bound".into());
            }
            serde_json::from_slice(line).map_err(|_| "invalid json".into())
        });
        assert_eq!(rx.recv().unwrap().unwrap(), json!({"ok": 1}));
        assert_eq!(rx.recv().unwrap().unwrap(), json!({"ok": 2}));
        assert!(
            rx.recv()
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("frame exceeds bound")
        );
        assert!(rx.recv().is_err());
    }
}
