use crate::{jobs::Run, logging::Level};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs::File, io::Read, path::Path, time::Duration};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub const TOOL: &str = "boxen_knowledge";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    port: u16,
    token: String,
}

fn endpoint(path: &Path) -> Result<Endpoint> {
    let mut bytes = Vec::new();
    File::open(path)?.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err("Knowledge addon configuration exceeds its bound".into());
    }
    let endpoint: Endpoint = serde_json::from_slice(&bytes)?;
    if endpoint.port == 0
        || endpoint.token.len() != 64
        || !endpoint.token.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("Knowledge addon configuration is invalid".into());
    }
    Ok(endpoint)
}

pub fn tool(path: &Path) -> Option<Value> {
    // Enablement is read on discovery. Dispatch validates it again.
    if !path.is_file() {
        return None;
    }
    Some(json!({
        "type":"function",
        "name":TOOL,
        "description":"This tool discovers configured knowledge bases, searches their published claims, reads claim revisions, and records proposed changes with sources. list returns the charters and latest revisions visible to this run's owner. search accepts one kb or a kbs set, and an optional exact scope. Cards identify the original KB, claim revision, scope, layer, status, guards, and visible links. Historical evidence, invalidated guidance, and rejected or contested claims have distinct meanings from current assertions. read accepts a kb and claim_id and can address an exact revision. propose records a delta with a stable proposal_id, change_type, title, scope, summary, and source citation or locator. An exact retry from the same conversation returns its receipt. An optional claim_id identifies the affected claim. Acceptance records a pending change and the observed KB revision for review. proposal reads the current disposition for a proposal_id in a kb.",
        "inputSchema":{
            "type":"object",
            "properties":{
                "action":{"type":"string","enum":["list","search","read","propose","proposal"]},
                "kb":{"type":"string"},"kbs":{"type":"array","items":{"type":"string"},"maxItems":16},
                "query":{"type":"string"},"scope":{"type":"string"},
                "offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":10},
                "claim_id":{"type":"string"},"revision":{"type":"integer","minimum":1},
                "proposal_id":{"type":"string"},"title":{"type":"string"},"summary":{"type":"string"},
                "source":{"type":"string"},
                "change_type":{"type":"string","enum":["new_evidence","correction","scope_decision","retraction","update"]}
            },
            "required":["action"],"additionalProperties":false
        }
    }))
}

pub fn call(path: &Path, run: &Run, call_id: &str, args: Value) -> Result<Value> {
    let action = match args["action"].as_str() {
        Some(action @ ("list" | "search" | "read" | "propose" | "proposal")) => action,
        _ => return Err("Unknown knowledge action".into()),
    };
    run.diagnostic(
        Level::Info,
        "knowledge.request_started",
        || json!({"call_id":call_id,"action":action}),
        || Value::Null,
    );
    let result = request(path, run, &args);
    run.diagnostic(
        if result.is_ok() {
            Level::Info
        } else {
            Level::Warn
        },
        "knowledge.request_finished",
        || json!({"call_id":call_id,"action":action,"success":result.is_ok()}),
        || Value::Null,
    );
    result
}

fn request(path: &Path, run: &Run, args: &Value) -> Result<Value> {
    let endpoint = endpoint(path)
        .map_err(|_| "Knowledge addon is disabled or its configuration is invalid")?;
    let snapshot = run.snapshot();
    let actor = &snapshot.record.spec.thread_id;
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .new_agent();
    let mut response = agent
        .post(format!("http://127.0.0.1:{}/agent", endpoint.port))
        .header("Authorization", format!("Bearer {}", endpoint.token))
        .send_json(json!({"owner":snapshot.record.owner,"actor":actor,"args":args}))
        .map_err(|_| "Knowledge service did not confirm the operation. An exact proposal retry can recover its receipt.")?;
    let mut body: Value = response
        .body_mut()
        .with_config()
        .limit(96 * 1024)
        .read_json()
        .map_err(|_| "Knowledge service returned an unreadable response")?;
    if let Some(error) = body["error"].as_str() {
        return Err(error.to_owned().into());
    }
    body.as_object_mut()
        .and_then(|fields| fields.remove("result"))
        .ok_or_else(|| "Knowledge service returned no operation result".into())
}
