//! Anonymous conversation handoff over the authenticated machine transport.
use super::thread_import::claude_history;
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const CHUNK: usize = 256 * 1024;
const MAX_FILES: usize = 16_384;
const MAX_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Move {
    id: String,
    pub thread: String,
    pub source: String,
    pub target: String,
    address: String,
    head: String,
    generation: u64,
    requested_cwd: Option<String>,
    requested_model: Option<String>,
    pub cwd: String,
    pub model: String,
    backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude_session: Option<String>,
    files: Vec<RetainedFile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RetainedFile {
    run: String,
    name: String,
    size: u64,
    digest: String,
}

impl RetainedFile {
    fn path(&self, runs: &Path) -> PathBuf {
        runs.join(&self.run).join(&self.name)
    }
    fn measure(root: &Path, run: &str, name: String) -> Result<Self> {
        Self::measure_path(&root.join(run).join(&name), run, name)
    }

    fn measure_path(path: &Path, run: &str, name: String) -> Result<Self> {
        let mut file = Self {
            run: run.into(),
            name,
            size: 0,
            digest: String::new(),
        };
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() || meta.len() > MAX_BYTES {
            return Err("retained run file is not transferable".into());
        }
        file.size = meta.len();
        file.digest = digest(path, file.size)?;
        Ok(file)
    }
    fn native_name(&self) -> Option<&str> {
        self.name.strip_prefix("claude/")
    }

    fn validate(&self) -> Result<()> {
        valid_id(&self.run)?;
        valid_id(&self.digest)?;
        if let Some(name) = self.native_name() {
            claude_history::transferred_session(name)?;
        } else if let Some(name) = self.name.strip_prefix("artifacts/") {
            valid_id(name)?;
        } else if !matches!(
            self.name.as_str(),
            "record.json" | "events.jsonl" | "origin"
        ) {
            return Err("invalid retained run filename".into());
        }
        Ok(())
    }
}

fn digest(path: &Path, size: u64) -> Result<String> {
    let mut hash = Sha256::new();
    let count = std::io::copy(&mut File::open(path)?.take(size + 1), &mut hash)?;
    if count != size {
        return Err("retained run file size differs from its manifest".into());
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn copy_native_file(input: &Path, target: &Path, file: &RetainedFile) -> Result<()> {
    let temporary = target.with_extension(format!("pending-{}", state::random_hex()?));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options.open(&temporary)?;
    let copied = (|| -> Result<()> {
        let count = std::io::copy(&mut File::open(input)?.take(file.size + 1), &mut output)?;
        output.sync_all()?;
        if count != file.size || digest(&temporary, file.size)? != file.digest {
            return Err("Claude Code file changed while installing the verified snapshot".into());
        }
        fs::hard_link(&temporary, target)?;
        #[cfg(unix)]
        File::open(target.parent().unwrap())?.sync_all()?;
        Ok(())
    })();
    drop(output);
    let removed = fs::remove_file(&temporary);
    copied?;
    removed?;
    Ok(())
}

impl Move {
    pub(super) fn head(&self) -> &str {
        &self.head
    }
    pub(super) fn is_head(&self, run: &str) -> bool {
        self.head == run
    }
    pub(super) fn summary(&self) -> Value {
        json!({"machine":self.target,"generation":self.generation})
    }

    pub(super) fn claude_transfer(&self) -> Option<&str> {
        self.claude_session.as_deref()
    }

    fn validate(&self) -> Result<()> {
        for key in [
            &self.id,
            &self.thread,
            &self.source,
            &self.target,
            &self.head,
        ] {
            valid_id(key)?;
        }
        if self.source == self.target
            || self.generation == 0
            || self.address.len() > 1024
            || self.cwd.len() > 4096
            || self.model.len() > 1024
            || self.files.is_empty()
            || self.files.len() > MAX_FILES
        {
            return Err("invalid conversation move".into());
        }
        let mut paths = std::collections::HashSet::new();
        let mut bytes = 0u64;
        for file in &self.files {
            file.validate()?;
            bytes = bytes.saturating_add(file.size);
            if bytes > MAX_BYTES || !paths.insert((&file.run, &file.name)) {
                return Err("conversation move exceeds the retained file bounds".into());
            }
        }
        let transcripts: std::collections::HashSet<_> = self
            .files
            .iter()
            .filter_map(|file| file.native_name())
            .filter(|name| !name.contains('/'))
            .filter_map(|name| name.strip_suffix(".jsonl"))
            .collect();
        if let Some(session) = self.claude_session.as_deref() {
            if self.backend != "claude" || !transcripts.contains(session) {
                return Err("Claude Code move has no matching native transcript".into());
            }
        } else if self.backend == "claude" || !transcripts.is_empty() {
            return Err("Claude Code moves require a native session manifest".into());
        }
        for file in &self.files {
            if let Some(name) = file.native_name()
                && (file.run != self.head
                    || !transcripts.contains(claude_history::transferred_session(name)?))
            {
                return Err("Claude Code sidecar has no matching transcript".into());
            }
        }
        Ok(())
    }
}

impl Jobs {
    fn move_root(&self) -> PathBuf {
        self.directory
            .parent()
            .expect("runs have a parent")
            .join("thread-moves")
    }
    fn move_receipt(&self, m: &Move) -> PathBuf {
        self.move_root()
            .join("receipts")
            .join(&m.thread)
            .join(format!("{:020}.json", m.generation))
    }
    pub(crate) fn placement_summary(&self, thread: &str) -> Option<Value> {
        self.placement(thread).ok().flatten().map(|p| p.summary())
    }
    pub(super) fn placement(&self, thread: &str) -> Result<Option<Move>> {
        valid_id(thread)?;
        let dir = self.move_root().join("receipts").join(thread);
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut latest = None;
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json")
                && latest.as_ref().is_none_or(|old| &path > old)
            {
                latest = Some(path);
            }
        }
        latest
            .map(|path| Ok(serde_json::from_slice(&fs::read(path)?)?))
            .transpose()
    }
    fn previous_move(&self, thread: &str, id: &str) -> Result<Option<Move>> {
        let dir = self.move_root().join("receipts").join(thread);
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                let receipt: Move = serde_json::from_slice(&fs::read(path)?)?;
                if receipt.id == id {
                    return Ok(Some(receipt));
                }
            }
        }
        Ok(None)
    }
    fn publish_move(&self, m: &Move) -> Result<()> {
        let path = self.move_receipt(m);
        state::private_dir(path.parent().expect("receipt has a parent"))?;
        state::publish_new(&path, &serde_json::to_vec(m)?)?;
        #[cfg(unix)]
        File::open(path.parent().unwrap())?.sync_all()?;
        Ok(())
    }
    pub(super) fn incoming_published(&self, path: &Path) -> Result<bool> {
        let marker = path.join("incoming.json");
        if !marker.exists() {
            return Ok(true);
        }
        let (thread, generation): (String, u64) = serde_json::from_slice(&fs::read(marker)?)?;
        valid_id(&thread)?;
        Ok(self
            .move_root()
            .join("receipts")
            .join(thread)
            .join(format!("{generation:020}.json"))
            .is_file())
    }
    pub(super) fn run_machine(&self, run: &str) -> Result<String> {
        let path = self.directory.join(run).join("origin");
        match fs::read_to_string(path) {
            Ok(machine) => {
                valid_id(&machine)?;
                Ok(machine)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(self.machine_id().into()),
            Err(e) => Err(e.into()),
        }
    }
    pub(crate) fn thread_move(self: &Arc<Self>, request: &Value) -> Result<Value> {
        let thread = request["thread_id"].as_str().ok_or("thread ID required")?;
        let id = request["id"].as_str().ok_or("move ID required")?;
        let target = request["target"]
            .as_str()
            .ok_or("target machine required")?;
        let address = request["address"]
            .as_str()
            .ok_or("target address required")?;
        let head = request["after"].as_str().ok_or("latest run ID required")?;
        let cwd = request["cwd"].as_str();
        let model = request["model"].as_str();
        for key in [id, thread, target, head] {
            valid_id(key)?;
        }
        let network = self.network_state()?;
        let peer_address;
        let address = if address.is_empty() {
            peer_address = network
                .peer_address(target)?
                .ok_or("Move could not be prepared: destination machine address is unavailable")?;
            &peer_address
        } else {
            address
        };
        let send = |request| crate::protocol::request(&network, address, target, request);
        let mut native_project = None;
        let candidate = {
            let _transition = self.transitions.lock().unwrap();
            if self.residents.contains(thread) {
                return Err(
                    "identity-bearing conversations use resident execution authority".into(),
                );
            }
            let placement = self.placement(thread)?;
            let existing = self.previous_move(thread, id)?;
            if let Some(m) = existing
                .as_ref()
                .or_else(|| placement.as_ref().filter(|m| m.source == self.machine_id()))
            {
                if (
                    m.source.as_str(),
                    m.id.as_str(),
                    m.target.as_str(),
                    m.head.as_str(),
                    m.requested_cwd.as_deref(),
                    m.requested_model.as_deref(),
                ) != (self.machine_id(), id, target, head, cwd, model)
                {
                    return Err("conversation already has an outgoing move".into());
                }
                m.clone()
            } else {
                let runs: Vec<_> = self
                    .thread_runs(thread)
                    .into_iter()
                    .map(|run| run.snapshot())
                    .collect();
                let last = runs.last().ok_or("conversation not found")?;
                if last.record.spec.id != head
                    || runs.iter().any(|s| {
                        !terminal(&s.status)
                            || s.record.resident.is_some()
                            || s.record.spec.resident_id.is_some()
                    })
                {
                    return Err(
                        "a move requires the latest run of an idle anonymous conversation".into(),
                    );
                }
                let mut files = Vec::new();
                for run in &runs {
                    let run = &run.record.spec.id;
                    let handle = self.operator_run(run)?;
                    let _journal = handle.inner.lock().unwrap();
                    for name in ["record.json", "events.jsonl"] {
                        files.push(RetainedFile::measure(&self.directory, run, name.into())?);
                    }
                    let origin = self.directory.join(run).join("origin");
                    if origin.exists() {
                        files.push(RetainedFile::measure(
                            &self.directory,
                            run,
                            "origin".into(),
                        )?);
                    }
                    let artifacts = self.directory.join(run).join("artifacts");
                    if artifacts.exists() {
                        for item in fs::read_dir(artifacts)? {
                            let name = item?
                                .file_name()
                                .into_string()
                                .map_err(|_| "invalid artifact name")?;
                            files.push(RetainedFile::measure(
                                &self.directory,
                                run,
                                format!("artifacts/{name}"),
                            )?);
                        }
                    }
                }
                let claude_session = if last.record.spec.backend == "claude" {
                    let session = runs
                        .iter()
                        .rev()
                        .find_map(|run| run.backend_thread.as_deref().map(|id| (run, id)))
                        .ok_or("Claude Code conversation has no accepted native session to move")?;
                    super::thread_import::native_id(session.1)?;
                    let execution =
                        crate::execution::Execution::capture(self.directory.parent().unwrap())?;
                    let source_cwd =
                        if let Some(moved) = placement.as_ref().filter(|m| m.is_head(head)) {
                            self.resolve_working_directory(thread, &moved.cwd, false)?
                        } else {
                            session.0.record.spec.cwd.clone()
                        };
                    let source_cwd = Path::new(&source_cwd).canonicalize()?;
                    let project = claude_history::projects(&execution, false)?.join(
                        claude_history::project_key(
                            source_cwd
                                .to_str()
                                .ok_or("Claude Code working directory is not UTF-8")?,
                        ),
                    );
                    for name in claude_history::transfer_paths(
                        &project,
                        session.1,
                        Context::run(head, thread, target),
                    )? {
                        files.push(RetainedFile::measure_path(
                            &project.join(&name),
                            head,
                            format!("claude/{name}"),
                        )?);
                    }
                    native_project = Some(project);
                    Some(session.1.to_owned())
                } else {
                    None
                };
                files.sort_by(|a, b| (&a.run, &a.name).cmp(&(&b.run, &b.name)));
                Move {
                    id: id.into(),
                    thread: thread.into(),
                    source: self.machine_id().into(),
                    target: target.into(),
                    address: address.into(),
                    head: head.into(),
                    generation: placement.map_or(1, |p| p.generation.saturating_add(1)),
                    requested_cwd: cwd.map(str::to_owned),
                    requested_model: model.map(str::to_owned),
                    cwd: cwd.map(str::to_owned).unwrap_or_else(|| {
                        if claude_session.is_some() || last.record.automatic_cwd {
                            String::new()
                        } else {
                            last.record.spec.cwd.clone()
                        }
                    }),
                    model: model.unwrap_or(&last.record.spec.model).into(),
                    backend: last.record.spec.backend.clone(),
                    claude_session,
                    files,
                }
            }
        };
        candidate.validate()?;
        let ready = send(json!({"op":"thread_move_receive","action":"prepare","move":candidate}))
            .map_err(|error| {
            if self
                .placement(thread)
                .is_ok_and(|p| p.is_none_or(|p| p.target == self.machine_id()))
            {
                format!("Move could not be prepared: {error}").into()
            } else {
                error
            }
        })?;
        if ready["complete"] == true {
            if self.previous_move(thread, id)?.as_ref() != Some(&candidate) {
                return Err(
                    "destination reported completion without a retained source handoff".into(),
                );
            }
            return Ok(ready);
        }
        for file in candidate
            .files
            .iter()
            .filter(|file| file.name == "record.json")
        {
            let run = self.operator_run(&file.run)?;
            self.attachments
                .require(&run.snapshot().record.spec.attachments)?;
        }
        let fence = || -> Result<()> {
            let _transition = self.transitions.lock().unwrap();
            if self.placement(thread)?.as_ref() != Some(&candidate) {
                let last = self
                    .thread_runs(thread)
                    .pop()
                    .map(|r| r.snapshot())
                    .ok_or("conversation not found")?;
                let generation = self
                    .placement(thread)?
                    .map_or(1, |m| m.generation.saturating_add(1));
                if self.residents.contains(thread) {
                    return Err(
                        "identity-bearing conversations use resident execution authority".into(),
                    );
                }
                if last.record.spec.id != head
                    || !terminal(&last.status)
                    || generation != candidate.generation
                {
                    return Err("conversation changed before the move could begin".into());
                }
                // A terminal head can still accept an operator settings event. The
                // manifest must include it, or the source would fence out its own update.
                let journal = candidate
                    .files
                    .iter()
                    .find(|f| f.run == head && f.name == "events.jsonl")
                    .ok_or("move manifest is missing the head journal")?;
                if fs::metadata(journal.path(&self.directory))?.len() != journal.size {
                    return Err("conversation journal changed before the move could begin".into());
                }
                if let Some(project) = &native_project {
                    let current = claude_history::transfer_paths(
                        project,
                        candidate.claude_session.as_deref().unwrap(),
                        Context::run(head, thread, target),
                    )?;
                    let expected: Vec<_> = candidate
                        .files
                        .iter()
                        .filter_map(RetainedFile::native_name)
                        .collect();
                    if current != expected {
                        return Err(
                            "Claude Code session files changed before the move could begin".into(),
                        );
                    }
                    for file in &candidate.files {
                        if let Some(name) = file.native_name()
                            && digest(&project.join(name), file.size)? != file.digest
                        {
                            return Err(
                                "Claude Code session content changed before the move could begin"
                                    .into(),
                            );
                        }
                    }
                }
                self.publish_move(&candidate)?;
                self.move_diagnostic("thread_move.source_fenced", &candidate);
            }
            Ok(())
        };
        if candidate.claude_session.is_none() {
            fence()?;
        }
        if ready["verified"] != true {
            for (index, file) in candidate.files.iter().enumerate() {
                let path = if let Some(name) = file.native_name() {
                    native_project
                        .as_ref()
                        .ok_or("Transferred Claude Code session must remain staged after fencing")?
                        .join(name)
                } else {
                    file.path(&self.directory)
                };
                let mut input = File::open(path)?.take(file.size);
                let mut buffer = vec![0; CHUNK];
                let mut offset = 0;
                while offset < file.size {
                    let count = input.read(&mut buffer)?;
                    if count == 0 {
                        return Err("retained file shortened during move".into());
                    }
                    send(
                        json!({"op":"thread_move_receive","action":"part","id":id,"index":index,
                    "offset":offset,"data":STANDARD.encode(&buffer[..count])}),
                    )?;
                    offset += count as u64;
                }
            }
            for file in &candidate.files {
                if file.name == "record.json" {
                    let run = self.operator_run(&file.run)?;
                    self.attachments
                        .transfer(&run.snapshot().record.spec.attachments, &send)?;
                    let inner = run.inner.lock().unwrap();
                    for event in inner.journal.read(0..inner.journal.ends.len()) {
                        let event = event?;
                        if let Some(files) = event.data.get("attachments").and_then(Value::as_array)
                        {
                            let files: Vec<crate::attachments::Attachment> =
                                serde_json::from_value(Value::Array(files.clone()))?;
                            self.attachments.transfer(&files, &send)?;
                        }
                    }
                }
            }
        }
        if candidate.claude_session.is_some() {
            if self.placement(thread)?.as_ref() != Some(&candidate) {
                let verified =
                    send(json!({"op":"thread_move_receive","action":"verify_claude","id":id}))?;
                if verified["verified"] != true {
                    return Err("Destination did not verify the Claude Code session".into());
                }
            }
            fence()?;
        }
        send(json!({"op":"thread_move_receive","action":"finish","id":id}))
    }

    pub(crate) fn receive_thread_move(&self, actor: &str, request: &Value) -> Result<Value> {
        let _transition = self.transitions.lock().unwrap();
        let action = request["action"].as_str().ok_or("move action required")?;
        let m = if action == "prepare" {
            let m: Move = serde_json::from_value(request["move"].clone())?;
            m.validate()?;
            m
        } else {
            let id = request["id"].as_str().ok_or("move ID required")?;
            valid_id(id)?;
            serde_json::from_slice(&fs::read(
                self.move_root().join("incoming").join(id).join("move.json"),
            )?)?
        };
        if m.source != actor || m.target != self.machine_id() {
            return Err(
                "conversation move source or destination differs from the authenticated machines"
                    .into(),
            );
        }
        let receipt = self.move_receipt(&m);
        if receipt.exists() {
            let accepted: Move = serde_json::from_slice(&fs::read(&receipt)?)?;
            if accepted != m {
                return Err("conversation move receipt differs".into());
            }
            if !self.runs.lock().unwrap().contains_key(&m.head) {
                #[cfg(unix)]
                File::open(receipt.parent().unwrap())?.sync_all()?;
                let mut recovered = HashMap::new();
                for file in m.files.iter().filter(|file| file.name == "record.json") {
                    let run = load_run(&self.directory.join(&file.run), &file.run)?;
                    recovered.insert(file.run.clone(), run);
                }
                if !recovered.contains_key(&m.head) {
                    return Err("accepted move history is unavailable".into());
                }
                self.runs.lock().unwrap().extend(recovered);
                self.move_diagnostic("thread_move.destination_recovered", &m);
            }
            return Ok(
                json!({"complete":true,"thread_id":m.thread,"machine":m.target,"generation":m.generation}),
            );
        }
        let stage = self.move_root().join("incoming").join(&m.id);
        let saved = stage.join("move.json");
        let verified = stage.join("claude-verified");
        match action {
            "prepare" => {
                if self.residents.contains(&m.thread) {
                    return Err(
                        "destination already has a resident with this conversation ID".into(),
                    );
                }
                if m.claude_session.is_some() && self.claude_path.is_none() {
                    return Err("Claude Code is not configured on the destination".into());
                }
                if m.backend == "openrouter" {
                    self.inference.ready()?;
                } else if crate::runtime::Backend::parse(&m.backend).ok()
                    == Some(crate::runtime::Backend::ChatCompletions)
                {
                    self.chat_endpoints.get(&m.backend)?;
                }
                self.resolve_working_directory(&m.thread, &m.cwd, true)?;
                if let Some(previous) = self.placement(&m.thread)? {
                    if previous.generation >= m.generation || previous.target == self.machine_id() {
                        return Err(
                            "destination already has newer or active execution authority".into(),
                        );
                    }
                } else if self.thread_owner(&m.thread)?.is_some() {
                    return Err(
                        "destination already has an independent conversation with this ID".into(),
                    );
                }
                if saved.exists() {
                    let prior: Move = serde_json::from_slice(&fs::read(saved)?)?;
                    if prior != m {
                        return Err("move ID already staged with different input".into());
                    }
                } else {
                    state::private_dir(&stage)?;
                    state::publish_new(&saved, &serde_json::to_vec(&m)?)?;
                    self.move_diagnostic("thread_move.destination_prepared", &m);
                }
                Ok(json!({"complete":false,"verified":verified.is_file()}))
            }
            "part" => {
                let index = request["index"]
                    .as_u64()
                    .ok_or("move file index required")? as usize;
                let file = m.files.get(index).ok_or("invalid move file index")?;
                let offset = request["offset"]
                    .as_u64()
                    .ok_or("move file offset required")?;
                let encoded = request["data"].as_str().ok_or("move file data required")?;
                if encoded.len() > CHUNK.div_ceil(3) * 4 {
                    return Err("move chunk exceeds bound".into());
                }
                let bytes = STANDARD.decode(encoded)?;
                if bytes.is_empty()
                    || bytes.len() > CHUNK
                    || offset.saturating_add(bytes.len() as u64) > file.size
                {
                    return Err("move chunk is outside its file bounds".into());
                }
                let mut out = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(stage.join(index.to_string()))?;
                let retained = out.metadata()?.len();
                if retained < offset {
                    return Err("move chunk skipped a retained offset".into());
                }
                out.seek(SeekFrom::Start(offset))?;
                let overlap = ((retained - offset) as usize).min(bytes.len());
                let mut existing = vec![0; overlap];
                out.read_exact(&mut existing)?;
                if existing != bytes[..overlap] {
                    return Err("move chunk changed on retry".into());
                }
                out.write_all(&bytes[overlap..])?;
                out.sync_data()?;
                Ok(json!({"next":offset+bytes.len() as u64}))
            }
            "verify_claude" => {
                self.verify_claude_move(&m, &stage, &verified).inspect_err(|error| {
                    logging::record(Level::Warn, Target::Workload, "thread_move.claude_verification_failed",
                        Context::run(&m.head, &m.thread, actor),
                        || json!({"source":m.source,"target":m.target,"move":m.id,"error":error.to_string()}),
                        || Value::Null);
                })?;
                Ok(json!({"verified":true}))
            }
            "finish" => {
                if m.claude_session.is_some() && !verified.is_file() {
                    return Err(
                        "The received Claude Code session must be verified before publication"
                            .into(),
                    );
                }
                if self.residents.contains(&m.thread) {
                    return Err(
                        "destination already has a resident with this conversation ID".into(),
                    );
                }
                self.resolve_working_directory(&m.thread, &m.cwd, true)?;
                if self
                    .placement(&m.thread)?
                    .is_some_and(|p| p.generation >= m.generation || p.target == self.machine_id())
                {
                    return Err("destination has newer or active execution authority".into());
                }
                let mut incoming = HashMap::new();
                for (index, file) in m.files.iter().enumerate() {
                    if file.native_name().is_some() {
                        continue;
                    }
                    let input = stage.join(index.to_string());
                    if file.size == 0 && !input.exists() {
                        state::write_new(&input, b"")?;
                    }
                    if digest(&input, file.size)? != file.digest {
                        return Err("retained file failed move integrity check".into());
                    }
                    let run_dir = self.directory.join(&file.run);
                    let existing = self.runs.lock().unwrap().contains_key(&file.run);
                    let path = file.path(&self.directory);
                    if existing {
                        if file.name != "origin" && digest(&path, file.size)? != file.digest {
                            return Err(
                                "destination has a different retained run with the same ID".into(),
                            );
                        }
                        continue;
                    }
                    state::private_dir(&run_dir)?;
                    let marker = run_dir.join("incoming.json");
                    let marker_bytes = serde_json::to_vec(&(&m.thread, m.generation))?;
                    if !marker.exists() {
                        state::publish_new(&marker, &marker_bytes)?;
                    }
                    if fs::read(&marker)? != marker_bytes {
                        return Err("retained run is staged for a different move".into());
                    }
                    state::private_dir(path.parent().unwrap())?;
                    if !path.exists() {
                        fs::hard_link(&input, &path)?;
                    }
                    if digest(&path, file.size)? != file.digest {
                        return Err("retained run differs from staged bytes".into());
                    }
                }
                for file in m.files.iter().filter(|file| file.name == "record.json") {
                    let existing = self.runs.lock().unwrap().get(&file.run).cloned();
                    let path = self.directory.join(&file.run);
                    let run = match existing {
                        Some(run) => run,
                        None => {
                            let origin = path.join("origin");
                            if !origin.exists() {
                                state::publish_new(&origin, m.source.as_bytes())?;
                            }
                            load_run(&path, &file.run)?
                        }
                    };
                    let snapshot = run.snapshot();
                    if snapshot.record.spec.thread_id != m.thread
                        || !terminal(&snapshot.status)
                        || snapshot.record.resident.is_some()
                        || snapshot.record.spec.resident_id.is_some()
                    {
                        return Err(
                            "staged run is not terminal anonymous history for this conversation"
                                .into(),
                        );
                    }
                    self.attachments
                        .require(&snapshot.record.spec.attachments)?;
                    incoming.insert(file.run.clone(), run);
                }
                if !incoming.contains_key(&m.head) {
                    return Err("staged conversation lacks its latest run".into());
                }
                #[cfg(unix)]
                {
                    for id in incoming.keys() {
                        let run_dir = self.directory.join(id);
                        let artifacts = run_dir.join("artifacts");
                        if artifacts.is_dir() {
                            File::open(artifacts)?.sync_all()?;
                        }
                        File::open(run_dir)?.sync_all()?;
                    }
                    File::open(&self.directory)?.sync_all()?;
                }
                self.publish_move(&m)?;
                self.runs.lock().unwrap().extend(incoming);
                for (index, file) in m.files.iter().enumerate() {
                    if file.native_name().is_some() {
                        // Keep the verified original separately from the writable native copy.
                        continue;
                    }
                    if let Err(error) = fs::remove_file(stage.join(index.to_string())) {
                        logging::record(
                            Level::Warn,
                            Target::State,
                            "thread_move.stage_cleanup_failed",
                            Context {
                                thread_id: Some(&m.thread),
                                ..Context::default()
                            },
                            || json!({"move":m.id,"file_index":index,"error":error.to_string()}),
                            || Value::Null,
                        );
                    }
                }
                self.move_diagnostic("thread_move.destination_accepted", &m);
                Ok(
                    json!({"complete":true,"thread_id":m.thread,"machine":m.target,"generation":m.generation}),
                )
            }
            _ => Err("unknown conversation move action".into()),
        }
    }

    fn verify_claude_move(&self, m: &Move, stage: &Path, verified: &Path) -> Result<()> {
        let session = m
            .claude_session
            .as_deref()
            .ok_or("Move has no Claude Code session")?;
        let binary = self
            .claude_path
            .as_deref()
            .ok_or("Claude Code is not configured on the destination")?;
        let cwd = self.resolve_working_directory(&m.thread, &m.cwd, true)?;
        let execution = crate::execution::Execution::capture(self.directory.parent().unwrap())?;
        execution.require_desktop_session(
            "Claude Code move awaits the configured account's macOS login session",
        )?;
        let cwd = Path::new(&cwd).canonicalize()?;
        let key = claude_history::project_key(
            cwd.to_str()
                .ok_or("Claude Code working directory is not UTF-8")?,
        );
        let project = claude_history::projects(&execution, true)?.join(&key);
        let history = stage.join("verification");
        let owned = stage.join("claude-project-created");
        for (index, file) in m.files.iter().enumerate() {
            let input = stage.join(index.to_string());
            if file.size == 0 && !input.exists() {
                state::write_new(&input, b"")?;
            }
            if digest(&input, file.size)? != file.digest {
                return Err("Retained file failed Claude Code move integrity check".into());
            }
            if file.native_name().is_none() {
                let path = file.path(&history);
                state::private_dir(path.parent().unwrap())?;
                if !path.exists() {
                    fs::hard_link(&input, &path)?;
                }
                if self.runs.lock().unwrap().contains_key(&file.run)
                    && file.name != "origin"
                    && digest(&file.path(&self.directory), file.size)? != file.digest
                {
                    return Err("Destination has a different retained run with the same ID".into());
                }
            }
        }
        let mut native_head = None;
        let mut snapshots = Vec::new();
        for file in m.files.iter().filter(|f| f.name == "record.json") {
            let run = load_run(&history.join(&file.run), &file.run)?;
            let snapshot = run.snapshot();
            if snapshot.record.spec.thread_id != m.thread
                || snapshot.record.spec.backend != "claude"
                || !terminal(&snapshot.status)
                || snapshot.record.spec.resident_id.is_some()
                || snapshot.record.resident.is_some()
            {
                return Err("Claude Code move contains invalid anonymous history".into());
            }
            self.attachments
                .require(&snapshot.record.spec.attachments)?;
            snapshots.push(snapshot);
        }
        snapshots.sort_by(|a, b| {
            (a.record.created_at, &a.record.spec.id).cmp(&(b.record.created_at, &b.record.spec.id))
        });
        if snapshots.last().is_some_and(|s| s.record.spec.id == m.head) {
            native_head = snapshots
                .iter()
                .rev()
                .find_map(|s| s.backend_thread.as_deref());
        }
        if native_head != Some(session) {
            return Err(
                "Transferred Claude Code session differs from the conversation's native head"
                    .into(),
            );
        }
        if !owned.is_file() {
            // This project may already hold unrelated sessions. Its existing
            // transcript or sidecar directory for any incoming UUID is a conflict.
            if project.exists() {
                if !fs::symlink_metadata(&project)?.is_dir() {
                    return Err("Claude Code destination project is not a regular directory".into());
                }
                for file in m
                    .files
                    .iter()
                    .filter_map(RetainedFile::native_name)
                    .filter(|name| !name.contains('/'))
                {
                    let id = claude_history::transferred_session(file)?;
                    for path in [project.join(file), project.join(id)] {
                        match fs::symlink_metadata(path) {
                            Ok(_) => return Err(
                                "Claude Code destination already has data for an incoming session"
                                    .into(),
                            ),
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                }
            } else {
                let mut options = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    options.mode(0o700);
                }
                options.create(&project)?;
            }
            state::publish_new(&owned, key.as_bytes())?;
        } else if fs::read_to_string(&owned)? != key {
            return Err(
                "The destination working directory changed during Claude Code transfer".into(),
            );
        }
        if !fs::symlink_metadata(&project)?.is_dir() {
            return Err("Claude Code destination project is not a regular directory".into());
        }
        for (index, file) in m.files.iter().enumerate() {
            let Some(name) = file.native_name() else {
                continue;
            };
            let path = project.join(name);
            let mut parent = project.clone();
            for part in name.split('/').take(name.matches('/').count()) {
                parent.push(part);
                match fs::symlink_metadata(&parent) {
                    Ok(meta) if meta.is_dir() => {}
                    Ok(_) => {
                        return Err("Claude Code sidecar path is not a regular directory".into());
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        state::private_dir(&parent)?
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() && digest(&path, file.size)? == file.digest => {}
                Ok(_) => {
                    return Err(
                        "Claude Code session would overwrite different destination data".into(),
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    copy_native_file(&stage.join(index.to_string()), &path, file)?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        let expected: Vec<_> = m
            .files
            .iter()
            .filter_map(RetainedFile::native_name)
            .collect();
        if claude_history::transfer_paths(
            &project,
            session,
            Context::run(&m.head, &m.thread, &m.source),
        )? != expected
        {
            return Err("Claude Code destination session has missing or unexpected files".into());
        }
        crate::claude::preflight_resume(binary, &execution, &cwd, session, &m.source)?;
        if !verified.is_file() {
            state::publish_new(verified, b"verified")?;
        }
        #[cfg(unix)]
        {
            File::open(project.parent().unwrap())?.sync_all()?;
            File::open(&project)?.sync_all()?;
            File::open(stage)?.sync_all()?;
        }
        self.move_diagnostic("thread_move.claude_verified", m);
        Ok(())
    }

    pub(crate) fn thread_placement(&self, request: &Value) -> Result<Value> {
        let thread = request["thread_id"].as_str().ok_or("thread ID required")?;
        Ok(self.placement(thread)?.map(|m| json!({
            "machine":m.target,"generation":m.generation,"head":m.head,"cwd":m.cwd,"model":m.model
        })).unwrap_or(Value::Null))
    }
    fn move_diagnostic(&self, event: &'static str, m: &Move) {
        logging::record(
            Level::Info,
            Target::Workload,
            event,
            Context {
                thread_id: Some(&m.thread),
                ..Context::default()
            },
            || json!({"move":m.id,"source":m.source,"target":m.target,"generation":m.generation}),
            || Value::Null,
        );
    }
}
