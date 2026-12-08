//! Read the active branch's displayable text from a local Claude Code session.
use crate::{
    Result,
    execution::Execution,
    logging::{self, Context, Level, Target},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

const MAX_SOURCE: u64 = 64 * 1024 * 1024;
const MAX_RECORDS: usize = 100_000;
const MAX_SOURCES: usize = 16;
const SIDECAR_DIRECTORIES: [&str; 2] = ["subagents", "tool-results"];
const CUSTOM_TITLE: &str = "custom-title.json";
const INVALID_BRANCH: &str =
    "Claude Code session has an incomplete or cyclic active history branch";

#[derive(Default)]
struct ReadBudget {
    bytes: u64,
    records: usize,
}

struct Source {
    path: PathBuf,
    stamp: fs::Metadata,
    title: Option<String>,
    leaf: Option<String>,
    entries: HashMap<String, Entry>,
    predecessors: Vec<String>,
}

struct Segment<'a> {
    records: Vec<(&'a str, &'a Entry)>,
    compacted_parent: Option<&'a str>,
}

struct Entry {
    parent: Option<String>,
    text: Option<Value>,
    different_cwd: bool,
    compacted_parent: Option<String>,
}

pub(in crate::jobs) fn projects(execution: &Execution, create: bool) -> Result<PathBuf> {
    // Never inspect or transfer files with more privileges than the workload.
    #[cfg(unix)]
    if execution.uid != Some(unsafe { libc::geteuid() }) {
        return Err(
            "Claude Code session storage requires the daemon to run as the workload account".into(),
        );
    }
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(&execution.home).join(".claude"));
    if !config.is_absolute() {
        return Err("Claude Code configuration directory must be absolute".into());
    }
    let projects = config.canonicalize()?.join("projects");
    if create && !projects.exists() {
        match fs::create_dir(&projects) {
            Ok(()) => crate::state::private_dir(&projects)?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    if !fs::symlink_metadata(&projects)?.is_dir() {
        return Err("Claude Code projects store is not a directory".into());
    }
    Ok(projects)
}

pub(in crate::jobs) fn project_key(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn valid_component(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub(super) fn read(execution: &Execution, id: &str, cwd: &str) -> Result<(Value, Vec<Value>)> {
    let project = projects(execution, false)?.join(project_key(cwd));
    let (metadata, turns, _) = read_project(&project, id, Some(cwd))?;
    Ok((metadata, turns))
}

pub(in crate::jobs) fn transfer_paths(
    project: &Path,
    id: &str,
    context: Context<'_>,
) -> Result<Vec<String>> {
    super::native_id(id)?;
    let (_, _, sources) = read_project(project, id, None)?;
    let mut paths = Vec::new();
    for source in sources {
        let session = source
            .file_stem()
            .and_then(|id| id.to_str())
            .ok_or("Invalid Claude Code session filename")?;
        paths.push(format!("{session}.jsonl"));
        let sidecars = project.join(session);
        match fs::symlink_metadata(&sidecars) {
            Ok(meta) if meta.is_dir() => {
                collect_sidecars(project, session, &mut paths, 0, context)?
            }
            Ok(_) => {
                return Err("Claude Code sidecars are not stored in a regular directory".into());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

fn collect_sidecars(
    project: &Path,
    relative: &str,
    paths: &mut Vec<String>,
    depth: usize,
    context: Context<'_>,
) -> Result<()> {
    if depth >= 8 {
        return Err("Claude Code sidecar nesting exceeds the transfer bound".into());
    }
    for child in fs::read_dir(project.join(relative))? {
        let child = child?;
        let kind = child.file_type()?;
        if !kind.is_dir() && !kind.is_file() {
            return Err("Claude Code sidecar is not a regular file or directory".into());
        }
        let name = child.file_name();
        if depth == 0 {
            match name.to_str() {
                Some(CUSTOM_TITLE) if kind.is_file() => {}
                Some(CUSTOM_TITLE) => {
                    return Err("Claude Code custom title is not a regular file".into());
                }
                Some(name) if SIDECAR_DIRECTORIES.contains(&name) => {
                    if !kind.is_dir() {
                        return Err("Claude Code sidecar storage is not a directory".into());
                    }
                }
                _ => {
                    logging::record(
                        Level::Info,
                        Target::Workload,
                        "thread_move.claude_sidecar_skipped",
                        context,
                        || json!({"session_id":relative,"name":name.to_string_lossy(),"directory":kind.is_dir()}),
                        || Value::Null,
                    );
                    continue;
                }
            }
        }
        let name = name
            .to_str()
            .filter(|name| valid_component(name))
            .ok_or("Claude Code sidecar has an unsupported path")?;
        let path = format!("{relative}/{name}");
        if kind.is_dir() {
            collect_sidecars(project, &path, paths, depth + 1, context)?;
        } else {
            if paths.len() >= 8192 {
                return Err("Claude Code sidecar count exceeds the transfer bound".into());
            }
            paths.push(path);
        }
    }
    Ok(())
}

pub(in crate::jobs) fn transferred_session(path: &str) -> Result<&str> {
    if let Some((id, tail)) = path.split_once('/') {
        super::native_id(id)?;
        if tail == CUSTOM_TITLE {
            return Ok(id);
        }
        if let Some((root, rest)) = tail.split_once('/')
            && SIDECAR_DIRECTORIES.contains(&root)
            && rest.split('/').count() < 8
            && rest.split('/').all(valid_component)
        {
            return Ok(id);
        }
        return Err("Claude Code sidecar has an unsupported path".into());
    }
    let id = path
        .strip_suffix(".jsonl")
        .ok_or("Invalid Claude Code session file")?;
    super::native_id(id)?;
    Ok(id)
}

#[test]
fn transfer_manifest_admits_titles_and_rejects_unsupported_paths() {
    let session = "00112233-4455-6677-8899-aabbccddeeff";
    assert_eq!(
        transferred_session(&format!("{session}/custom-title.json")).unwrap(),
        session
    );
    for tail in [
        "custom-title.json/child",
        "future-sidecar.json",
        "subagents",
        "subagents/../custom-title.json",
        "tool-results//entry.txt",
        "tool-results/..\\entry.txt",
    ] {
        assert!(
            transferred_session(&format!("{session}/{tail}")).is_err(),
            "{tail}"
        );
    }
}

fn read_project(
    project: &Path,
    id: &str,
    cwd: Option<&str>,
) -> Result<(Value, Vec<Value>, Vec<PathBuf>)> {
    if !fs::symlink_metadata(project)?.is_dir() {
        return Err("Claude Code project store is not a directory".into());
    }
    let mut budget = ReadBudget::default();
    let current = Source::load(project, id, cwd, &mut budget)?
        .ok_or("Claude Code session store is missing")?;
    let mut sources = vec![current];
    let mut source_index = 0;
    let mut leaf = sources[0].leaf.clone().ok_or(INVALID_BRANCH)?;
    let mut segments = Vec::new();
    let mut used_boundaries = HashSet::new();
    let mut loaded = HashMap::from([(id.to_owned(), Some(0))]);
    loop {
        let source = &sources[source_index];
        let segment = source.segment(&leaf)?;
        let boundary = segment.records.last().unwrap().0.to_owned();
        let parent = segment.compacted_parent.map(str::to_owned);
        if segment.records.iter().any(|(_, entry)| entry.different_cwd) {
            return Err("Claude Code history contains a different working directory".into());
        }
        segments.push(
            segment
                .records
                .into_iter()
                .filter_map(|(id, entry)| {
                    entry
                        .text
                        .as_ref()
                        .map(|text| (id.to_owned(), text.clone()))
                })
                .collect::<Vec<_>>(),
        );
        let Some(parent) = parent else { break };
        if !used_boundaries.insert(boundary.clone()) {
            return Err(INVALID_BRANCH.into());
        }

        // A retained suffix can point back to its own compaction boundary.
        // The native launch lineage can supply the original version of that prefix.
        let predecessors = source.predecessors.clone();
        let mut continuation = None;
        for candidate in std::iter::once(None).chain(predecessors.into_iter().rev().map(Some)) {
            let index = match candidate {
                None => Some(source_index),
                Some(candidate) => {
                    if let Some(index) = loaded.get(&candidate) {
                        *index
                    } else {
                        if loaded.len() >= MAX_SOURCES {
                            return Err(
                                "Claude Code history exceeds the session lineage bound".into()
                            );
                        }
                        let index =
                            Source::load(project, &candidate, cwd, &mut budget)?.map(|source| {
                                sources.push(source);
                                sources.len() - 1
                            });
                        loaded.insert(candidate, index);
                        index
                    }
                }
            };
            let Some(index) = index else { continue };
            if !sources[index].entries.contains_key(&parent) {
                continue;
            }
            let prefix = sources[index].segment(&parent)?;
            if prefix.records.iter().all(|(id, _)| *id != boundary) {
                continuation = Some(index);
                break;
            }
        }
        source_index = continuation.ok_or("Claude Code history before a compaction boundary is unavailable; no snapshot was accepted")?;
        leaf = parent;
    }

    if cwd.is_none() {
        // The portability snapshot includes named launch ancestors even when
        // the current active branch still contains a complete copy of a prefix.
        let mut index = 0;
        while index < sources.len() {
            for id in sources[index].predecessors.clone() {
                if loaded.get(&id).is_some_and(Option::is_some) {
                    continue;
                }
                if sources.len() >= MAX_SOURCES {
                    return Err("Claude Code history exceeds the session lineage bound".into());
                }
                let source = Source::load(project, &id, cwd, &mut budget)?
                    .ok_or("Claude Code launch lineage contains a missing session file")?;
                loaded.insert(id, Some(sources.len()));
                sources.push(source);
            }
            index += 1;
        }
    }
    for source in &sources {
        source.check_unchanged()?;
    }
    let mut seen = HashSet::new();
    let segment_count = segments.len();
    let messages: Vec<_> = segments
        .into_iter()
        .rev()
        .flat_map(|segment| segment.into_iter().rev())
        .filter_map(|(id, text)| seen.insert(id).then_some(text))
        .collect();
    let model = messages.iter().rev().find_map(|message| {
        message["source_model"]
            .as_str()
            .filter(|model| model.len() <= 256 && *model != "<synthetic>")
    });
    if !messages.iter().any(|message| message["role"] == "user") {
        return Err("Claude Code session has no visible user text in its active history".into());
    }
    let metadata = json!({
        "id": id, "cwd": cwd, "model": model, "title": sources[0].title,
        "projection": "active_branch_text", "compaction_boundaries": segment_count - 1,
        "source_sessions": sources.len(),
    });
    let mut turns = Vec::new();
    let mut turn = Vec::new();
    for message in messages {
        if message["role"] == "user" && !turn.is_empty() {
            turns.push(Value::Array(std::mem::take(&mut turn)));
        }
        turn.push(message);
    }
    turns.push(Value::Array(turn));
    Ok((
        metadata,
        turns,
        sources.into_iter().map(|source| source.path).collect(),
    ))
}

impl Source {
    fn load(
        project: &Path,
        id: &str,
        cwd: Option<&str>,
        budget: &mut ReadBudget,
    ) -> Result<Option<Self>> {
        let path = project.join(format!("{id}.jsonl"));
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err("Claude Code session store is not a regular file".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        let file = File::open(&path)?;
        let stamp = file.metadata()?;
        if stamp.len() > MAX_SOURCE - budget.bytes {
            return Err("Claude Code history exceeds the 64 MiB import bound".into());
        }
        let mut reader = BufReader::new(file.take(MAX_SOURCE - budget.bytes + 1));
        let mut source = Self {
            path,
            stamp,
            title: None,
            leaf: None,
            entries: HashMap::new(),
            predecessors: Vec::new(),
        };
        let mut line = Vec::new();
        let start_bytes = budget.bytes;
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            budget.bytes += line.len() as u64;
            budget.records += 1;
            if budget.bytes > MAX_SOURCE || budget.records > MAX_RECORDS {
                return Err("Claude Code history exceeds the byte or record import bound".into());
            }
            if !line.ends_with(b"\n") {
                return Err("Claude Code session ends in an incomplete record".into());
            }
            let row: Value = serde_json::from_slice(&line)
                .map_err(|_| "Claude Code session contains an invalid JSON record")?;
            if row["sessionId"] != id || row["isSidechain"] == true {
                continue;
            }
            match row["type"].as_str() {
                Some("custom-title") => {
                    source.title = row["customTitle"]
                        .as_str()
                        .map(|s| s.chars().take(256).collect());
                }
                Some("derived-from") => {
                    if let Some(links) = row["sessions"].as_array() {
                        for link in links {
                            if link["type"] == "claude_code_session"
                                && link["via"] == "launch"
                                && link["started"] == id
                                && let Some(previous) = link["id"].as_str()
                                && super::native_id(previous).is_ok()
                                && !previous.eq_ignore_ascii_case(id)
                            {
                                let previous = previous.to_ascii_lowercase();
                                if !source.predecessors.contains(&previous) {
                                    if source.predecessors.len() >= MAX_SOURCES - 1 {
                                        return Err(
                                            "Claude Code history exceeds the session lineage bound"
                                                .into(),
                                        );
                                    }
                                    source.predecessors.push(previous);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            let Some(uuid) = row["uuid"].as_str() else {
                continue;
            };
            let role = row["type"].as_str().unwrap_or("");
            let visible = matches!(role, "user" | "assistant")
                && row["message"]["role"] == role
                && row["isMeta"] != true
                && row["isCompactSummary"] != true
                && row["isVisibleInTranscriptOnly"] != true;
            let text = visible
                .then(|| visible_text(&row, role))
                .filter(|text| !text.is_empty());
            let different_cwd = text.is_some() && cwd.is_some_and(|cwd| row["cwd"] != cwd);
            let text = text.map(|text| {
                json!({"id":uuid,"role":role,"text":text,"backend":"claude","historical":true,
                    "source_timestamp":row["timestamp"],"source_model":row["message"]["model"]})
            });
            let physical_parent = row["parentUuid"].as_str();
            let logical_parent = row["logicalParentUuid"].as_str();
            let boundary = role == "system"
                && row["subtype"] == "compact_boundary"
                && row["parentUuid"].is_null();
            let entry = Entry {
                parent: if boundary {
                    None
                } else {
                    logical_parent.or(physical_parent)
                }
                .map(str::to_owned),
                text,
                different_cwd,
                compacted_parent: if boundary {
                    logical_parent.map(str::to_owned)
                } else {
                    None
                },
            };
            if source.entries.insert(uuid.to_owned(), entry).is_some() {
                return Err("Claude Code session contains a repeated history record ID".into());
            }
            source.leaf = Some(uuid.to_owned());
        }
        if budget.bytes - start_bytes != source.stamp.len() {
            return Err(
                "Claude Code session changed during import; no snapshot was accepted".into(),
            );
        }
        source.check_unchanged()?;
        Ok(Some(source))
    }

    fn check_unchanged(&self) -> Result<()> {
        let after = fs::metadata(&self.path)?;
        if self.stamp.len() != after.len() || self.stamp.modified()? != after.modified()? {
            return Err(
                "Claude Code session changed during import; no snapshot was accepted".into(),
            );
        }
        Ok(())
    }

    fn segment(&self, leaf: &str) -> Result<Segment<'_>> {
        let mut seen = HashSet::new();
        let mut records = Vec::new();
        let mut next = leaf;
        loop {
            let (id, entry) = self.entries.get_key_value(next).ok_or(INVALID_BRANCH)?;
            if !seen.insert(id) {
                return Err(INVALID_BRANCH.into());
            }
            records.push((id.as_str(), entry));
            let Some(parent) = entry.parent.as_deref() else {
                return Ok(Segment {
                    records,
                    compacted_parent: entry.compacted_parent.as_deref(),
                });
            };
            next = parent;
        }
    }
}

fn visible_text(row: &Value, role: &str) -> String {
    let content = &row["message"]["content"];
    let parts: Vec<_> = match content {
        Value::String(text) => vec![text.as_str()],
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect(),
        _ => Vec::new(),
    };
    if role == "user" {
        crate::jobs::native_user_text(parts)
    } else {
        parts.join("\n")
    }
}
