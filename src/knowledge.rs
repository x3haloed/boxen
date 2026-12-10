use crate::{
    Result,
    jobs::{Jobs, Run, valid_id},
    logging::{self, Context, Level, Target},
    mailbox::{Address, Route, Send},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path, time::Duration};

pub const TOOL: &str = "boxen_knowledge";
pub const CONFIG: &str = "knowledge-addon.json";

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

fn peers(jobs: &Jobs) -> Vec<crate::state::Peer> {
    jobs.network
        .lock()
        .unwrap()
        .clone()
        .and_then(|state| state.peers().ok())
        .unwrap_or_default()
}

pub fn tool(jobs: &Jobs) -> Option<crate::agent_tools::ToolSpec> {
    if !jobs.knowledge_config().is_file() && !peers(jobs).iter().any(|peer| peer.knowledge) {
        return None;
    }
    let claim = json!({
        "type":"object",
        "properties":{
            "claim_id":{"type":"string"},
            "impact":{"type":"string","enum":["update","invalidate","reopen","flag_conflict"]},
            "layer":{"type":"string","enum":["evidence","assertion","interpretation"]},
            "status":{"type":"string","enum":["current","contested","under_review","rejected","invalidated"]},
            "scope":{"type":"string"},"title":{"type":"string"},"body":{"type":"string"},"source":{"type":"string"},
            "guards":{"type":"array","maxItems":8,"items":{"type":"object","properties":{
                "kind":{"type":"string","enum":["assumption","reopen_on_violation"]},
                "state":{"type":"string","enum":["active","violated","retired"]},
                "condition":{"type":"string"}
            },"required":["kind","condition"],"additionalProperties":false}},
            "links":{"type":"array","maxItems":8,"items":{"type":"object","properties":{
                "relation":{"type":"string","enum":["citation","evidence","depends_on","conflicts_with"]},
                "kb":{"type":"string"},"claim_id":{"type":"string"},"revision":{"type":"integer","minimum":1}
            },"required":["relation","kb","claim_id"],"additionalProperties":false}}
        },"required":["claim_id","layer","status","scope","title","body"],"additionalProperties":false
    });
    Some(crate::agent_tools::ToolSpec::new(
        TOOL,
        concat!(
            "This tool accesses knowledge bases on Boxen machines. hosts lists the local and paired KB hosts. ",
            "machine accepts an exact host identity or an advertised name. Omission uses the local addon or the only advertised host. ",
            "list returns granted KBs and charters. scopes returns a paged catalog of scopes in a KB with active/historical counts, subscopes, and sample titles, optionally filtered by scope_prefix. ",
            "search accepts one kb or kbs on that host, an optional exact scope or dotted scope_prefix, optional include_historical, and optional expand_related. ",
            "By default, participant search excludes invalidated and rejected claims and ranks active assertions and interpretations ahead of evidence; include_historical=true surfaces invalidated and rejected records with active-first calibration (the default for assigned curators and frontier). ",
            "Cards carry scope, layer, status, revision, guards, visible links, score, match-anchored body_excerpt, and 1-hop visible depends_on/conflicts_with neighbors in related when expand_related is enabled. ",
            "Evidence records, rejected and invalidated guidance, and current assertions have distinct meanings. ",
            "read addresses a claim or exact revision. propose records a pending sourced delta. An exact proposal_id retry within the same conversation recovers its receipt. ",
            "proposal reads a receipt and disposition. A pending or review-required disposition leaves published claims unchanged. ",
            "For an assigned curator, queue returns pending deltas and current KB revision. dependents pages reverse links, including cross-KB links the curator can see. ",
            "frontier takes confirmed affected seeds and up to four queries in downstream vocabulary. It combines bounded reverse-dependency traversal with separate search for guides that lack a link. It is useful when a change breaks a premise other workflows may rely on. ",
            "Distinct sibling scopes can preserve both valid facts by flagging the affected existing claim contested and stating each scope. A threshold correction that leaves the governing outcome and guidance unchanged can be recorded as no_change. A falsified universal claim is revised or invalidated. ",
            "Each draft can state its impact explicitly. update revises guidance, including when current guidance needs revalidation. reopen applies to a formerly rejected claim with a tripped guard and changes it to under_review. flag_conflict yields contested. invalidate yields invalidated. ",
            "decide assesses one delta by its submitter and proposal_id with the inspected expected_revision, stable decision_id, outcome, reason and revised claims where applicable. ",
            "An accepted outcome includes claim edits. A no_change outcome retains the evidence without rewriting existing claims. A declined outcome retains the decision. ",
            "Review-required assignments stage decisions for an operator. Delegated assignments publish directly. Exact retries recover decision receipts. ",
            "Claim drafts carry claim_id, layer, status, scope, title, body, optional source, guards and links. Guards carry kind, condition and state. Links carry relation, kb, claim_id and optional revision. ",
            "An existing rejected claim reopens under_review. A claim's original scope and competing evidence remain available in prior revisions."
        ),
        json!({
            "type":"object",
            "properties":{
                "action":{"type":"string","enum":["hosts","list","scopes","search","read","propose","proposal","queue","dependents","frontier","decide"]},
                "machine":{"type":"string"},
                "seeds":{"type":"array","items":{"type":"string"},"maxItems":6},
                "queries":{"type":"array","items":{"type":"string"},"maxItems":4},
                "kb":{"type":"string"},"kbs":{"type":"array","items":{"type":"string"},"maxItems":16},
                "query":{"type":"string"},"scope":{"type":"string"},"scope_prefix":{"type":"string"},
                "include_historical":{"type":"boolean"},"expand_related":{"type":"boolean"},
                "offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":100},
                "claim_id":{"type":"string"},"revision":{"type":"integer","minimum":1},
                "proposal_id":{"type":"string"},"title":{"type":"string"},"summary":{"type":"string"},
                "evidence_text":{"type":"string","description":"Optional verbatim excerpt of the observation identified by source."},
                "source":{"type":"string"},
                "change_type":{"type":"string","enum":["new_evidence","correction","scope_decision","retraction","update"]},
                "submitter":{"type":"string"},"decision_id":{"type":"string"},
                "expected_revision":{"type":"integer","minimum":0},
                "outcome":{"type":"string","enum":["accepted","no_change","declined"]},
                "reason":{"type":"string"},
                "claims":{"type":"array","maxItems":16,"items":claim}
            },
            "required":["action"],"additionalProperties":false
        }),
    ))
}

pub fn call(jobs: &Jobs, run: &Run, call_id: &str, args: Value) -> Result<Value> {
    let action = args["action"].as_str().unwrap_or("");
    run.diagnostic(
        Level::Info,
        "knowledge.request_started",
        || json!({"call_id":call_id,"action":action,"machine":args["machine"]}),
        || Value::Null,
    );
    let result = route(jobs, run, &args);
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

fn route(jobs: &Jobs, run: &Run, args: &Value) -> Result<Value> {
    let available = peers(jobs);
    let local = jobs.machine_id();
    let local_enabled = jobs.knowledge_config().is_file();
    if args["action"] == "hosts" {
        let mut hosts = Vec::new();
        if local_enabled {
            hosts.push(json!({"machine":local,"name":"This machine","local":true}));
        }
        hosts.extend(
            available
                .iter()
                .filter(|p| p.knowledge)
                .map(|p| json!({"machine":p.key,"name":p.label,"local":false})),
        );
        return Ok(json!({"hosts":hosts}));
    }
    let selector = args["machine"].as_str();
    let is_local = matches!(selector, Some("local" | "This machine"))
        || selector == Some(local)
        || (selector.is_none() && local_enabled);
    let snapshot = run.snapshot();
    let spec = &snapshot.record.spec;
    let request = json!({"op":"knowledge","owner":snapshot.record.owner,
        "thread_id":spec.thread_id,"resident":spec.resident_id.is_some(),"args":args});
    if is_local {
        return receive(jobs, local, &request);
    }
    let found = if let Some(key) = selector {
        if let Some(peer) = available.iter().find(|p| p.key == key) {
            vec![peer]
        } else {
            available
                .iter()
                .filter(|p| p.knowledge && p.label.eq_ignore_ascii_case(key))
                .collect()
        }
    } else {
        available.iter().filter(|p| p.knowledge).collect()
    };
    let [peer] = found.as_slice() else {
        return Err(
            "A unique knowledge host is required. The hosts action lists advertised hosts.".into(),
        );
    };
    let state = jobs
        .network
        .lock()
        .unwrap()
        .clone()
        .ok_or("Machine network unavailable")?;
    state.require_trust(&peer.key)?;
    if peer.address.is_empty() {
        return Err("The knowledge host has no known network endpoint".into());
    }
    crate::protocol::request(&state, &peer.address, &peer.key, request)
}

pub fn receive(jobs: &Jobs, machine: &str, request: &Value) -> Result<Value> {
    let args = &request["args"];
    let action = args["action"].as_str().unwrap_or("");
    let thread = request["thread_id"]
        .as_str()
        .ok_or("Knowledge request requires a thread identity")?;
    let owner = request["owner"]
        .as_str()
        .ok_or("Knowledge request requires an owner")?;
    valid_id(thread)?;
    valid_id(owner)?;
    if !matches!(
        action,
        "list"
            | "scopes"
            | "search"
            | "read"
            | "propose"
            | "proposal"
            | "queue"
            | "dependents"
            | "frontier"
            | "decide"
    ) {
        return Err("Unknown knowledge action".into());
    }
    let context = Context {
        peer_id: Some(machine),
        thread_id: Some(thread),
        ..Context::default()
    };
    let result = service(
        &jobs.knowledge_config(),
        json!({
            "owner":owner,"machine":machine,"actor":thread,"host":jobs.machine_id(),
            "resident":request["resident"] == true,"args":args,
        }),
    );
    logging::record(
        if result.is_ok() {
            Level::Info
        } else {
            Level::Warn
        },
        Target::Daemon,
        "knowledge.host_request",
        context,
        || json!({"action":action,"kb":args["kb"],"proposal_id":args["proposal_id"],"success":result.is_ok()}),
        || Value::Null,
    );
    result
}

fn service(path: &Path, request: Value) -> Result<Value> {
    let endpoint = endpoint(path)
        .map_err(|_| "Knowledge addon is disabled or its configuration is invalid")?;
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .new_agent();
    let mut response = agent
        .post(format!("http://127.0.0.1:{}/agent", endpoint.port))
        .header("Authorization", format!("Bearer {}", endpoint.token))
        .send_json(request)
        .map_err(|_| "Knowledge service did not confirm the operation. An exact proposal or decision retry can recover its receipt.")?;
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

// Only the loopback operator API calls this entry point. The standard mailbox
// outbox owns delivery after it has accepted the exact wake request.
pub fn wake(jobs: &Jobs, args: &Value) -> Result<Value> {
    let result = accept_wake(jobs, args);
    logging::record(
        if result.is_ok() {
            Level::Info
        } else {
            Level::Warn
        },
        Target::Daemon,
        "knowledge.wake",
        Context {
            peer_id: args["machine"].as_str(),
            thread_id: args["resident"].as_str(),
            ..Context::default()
        },
        || {
            json!({"kb":args["kb"],"wake_id":args["id"],"accepted":result.is_ok(),
            "detail":result.as_ref().err().map(ToString::to_string)})
        },
        || Value::Null,
    );
    result
}

fn accept_wake(jobs: &Jobs, args: &Value) -> Result<Value> {
    endpoint(&jobs.knowledge_config()).map_err(|_| "Knowledge addon is disabled")?;
    let field = |name: &str| args[name].as_str().ok_or("Missing curator wake field");
    let (id, resident, owner, machine, book) = (
        field("id")?,
        field("resident")?,
        field("owner")?,
        field("machine")?,
        field("kb")?,
    );
    for key in [id, resident, owner, machine] {
        valid_id(key)?;
    }
    if book.is_empty()
        || book.len() > 100
        || !book
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        return Err("Invalid knowledge base ID".into());
    }
    let local = jobs.machine_id();
    let sender = Address::Client {
        machine: local.into(),
        id: crate::state::hex(&Sha256::digest(
            format!("boxen:knowledge-wake:{local}").as_bytes(),
        )),
    };
    let spec = Send {
        attachment_request: None,
        id: id.into(),
        to: Address::Resident {
            id: resident.into(),
        },
        subject: "Knowledge changes are pending".into(),
        body: format!(
            "The knowledge service at machine {local} has pending sourced changes for KB {book}. The boxen_knowledge queue action on that machine lists available deltas. Every page can contain multiple independent changes, and the next_offset retrieves more. Each decision concerns one delta and the inspected KB revision. Search and dependents return scoped claims and causal links for impact analysis. An unavailable source can be recorded in the assessment. Published claims carry those distinctions independently of this activation."
        ),
        attachments: Vec::new(),
        service: None,
        reply_to: None,
        in_reply_to: None,
    };
    let source = format!("knowledge:{local}:{id}");
    match jobs.mailboxes.retry(&sender, &spec, &source) {
        Ok(Some(message)) => return crate::messaging::legacy_send_result(jobs, &message),
        Ok(None) => {}
        Err(error) => {
            // A wake queued before the sender changed can still lose its reply
            // and retry. Recover that exact receipt without rewriting history.
            let old_sender = Address::Client {
                machine: local.into(),
                id: local.into(),
            };
            if let Ok(Some(message)) = jobs.mailboxes.retry(&old_sender, &spec, &source)
                && message.source == source
            {
                return crate::messaging::legacy_send_result(jobs, &message);
            }
            return Err(error);
        }
    }
    let route = if machine == local {
        let target = jobs.residents.get(owner, resident)?;
        if !target.auto_activate {
            return Err("The curator resident has mailbox auto-activation disabled".into());
        }
        Route::Local
    } else {
        let (actual_owner, destination) = jobs.route_network_address(&spec.to)?;
        if actual_owner != owner || destination.as_deref() != Some(machine) {
            return Err("Curator location disagrees with the configured machine or owner".into());
        }
        Route::Network(machine)
    };
    let message = jobs.accept_routed_mail(owner, sender, spec, source, route)?;
    crate::messaging::legacy_send_result(jobs, &message)
}
