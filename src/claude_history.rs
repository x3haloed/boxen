//! Read the active branch's displayable text from a local Claude Code session.
use crate::{Result, execution::Execution};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

const MAX_SOURCE: u64 = 64 * 1024 * 1024;
const MAX_RECORDS: usize = 100_000;

struct Entry {
    parent: Option<String>,
    text: Option<Value>,
}

pub(super) fn read(execution: &Execution, id: &str, cwd: &str) -> Result<(Value, Vec<Value>)> {
    // Never read with more privileges than the account that resumes the session.
    #[cfg(unix)]
    if execution.uid != Some(unsafe { libc::geteuid() }) {
        return Err(
            "Claude Code history import requires the daemon to run as the workload account".into(),
        );
    }
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(&execution.home).join(".claude"));
    if !config.is_absolute() {
        return Err(
            "Claude Code configuration directory must be absolute for history import".into(),
        );
    }
    let projects = config.canonicalize()?.join("projects");
    if !fs::symlink_metadata(&projects)?.is_dir() {
        return Err("Claude Code projects store is not a directory".into());
    }
    let key: String = cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let project = projects.join(key);
    if !fs::symlink_metadata(&project)?.is_dir() {
        return Err("Claude Code project store is not a directory".into());
    }
    let path = project.join(format!("{id}.jsonl"));
    if !fs::symlink_metadata(&path)?.is_file() {
        return Err("Claude Code session store is not a regular file".into());
    }
    let file = File::open(&path)?;
    let before = file.metadata()?;
    if before.len() > MAX_SOURCE {
        return Err("Claude Code session exceeds the 64 MiB import bound".into());
    }

    let mut reader = BufReader::new(file.take(MAX_SOURCE + 1));
    let mut entries = HashMap::new();
    let mut leaf = None;
    let mut title = None;
    let mut line = Vec::new();
    let mut bytes = 0u64;
    for _ in 0..MAX_RECORDS {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        bytes += line.len() as u64;
        if bytes > MAX_SOURCE {
            return Err("Claude Code session exceeds the 64 MiB import bound".into());
        }
        if !line.ends_with(b"\n") {
            return Err("Claude Code session ends in an incomplete record".into());
        }
        let row: Value = serde_json::from_slice(&line)
            .map_err(|_| "Claude Code session contains an invalid JSON record")?;
        if row["sessionId"] != id || row["isSidechain"] == true {
            continue;
        }
        if row["type"] == "custom-title" {
            title = row["customTitle"]
                .as_str()
                .map(|s| s.chars().take(256).collect::<String>());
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
            .then(|| visible_text(&row))
            .filter(|text| !text.is_empty());
        if text.is_some() && row["cwd"] != cwd {
            return Err("Claude Code history contains a different working directory".into());
        }
        let text = text.map(|text| {
            json!({"id":uuid,"role":role,"text":text,"backend":"claude","historical":true,
                "source_timestamp":row["timestamp"],"source_model":row["message"]["model"]})
        });
        let parent = row["logicalParentUuid"]
            .as_str()
            .or_else(|| row["parentUuid"].as_str());
        if entries
            .insert(
                uuid.to_owned(),
                Entry {
                    parent: parent.map(str::to_owned),
                    text,
                },
            )
            .is_some()
        {
            return Err("Claude Code session contains a repeated history record ID".into());
        }
        leaf = Some(uuid.to_owned());
    }

    let after = fs::metadata(&path)?;
    if bytes != before.len()
        || before.len() != after.len()
        || before.modified()? != after.modified()?
    {
        return Err("Claude Code session changed during import or exceeds the record bound; no snapshot was accepted".into());
    }
    let mut messages = Vec::new();
    while let Some(uuid) = leaf {
        let entry = entries
            .remove(&uuid)
            .ok_or("Claude Code session has an incomplete or cyclic active history branch")?;
        messages.extend(entry.text);
        leaf = entry.parent;
    }
    messages.reverse();
    let model = messages.iter().rev().find_map(|message| {
        message["source_model"]
            .as_str()
            .filter(|model| model.len() <= 256 && *model != "<synthetic>")
    });
    if !messages.iter().any(|message| message["role"] == "user") {
        return Err("Claude Code session has no visible user text in its active history".into());
    }
    let metadata =
        json!({"id":id,"cwd":cwd,"model":model,"title":title,"projection":"active_branch_text"});
    let mut turns = Vec::new();
    let mut turn = Vec::new();
    for message in messages {
        if message["role"] == "user" && !turn.is_empty() {
            turns.push(Value::Array(std::mem::take(&mut turn)));
        }
        turn.push(message);
    }
    turns.push(Value::Array(turn));
    Ok((metadata, turns))
}

fn visible_text(row: &Value) -> String {
    let content = &row["message"]["content"];
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}
