//! Authenticated machine operators share network access. Runtime tools and connector
//! runners keep their existing identity-scoped entry points. Stored owners remain
//! continuity provenance rather than being rewritten during network admission.
use crate::{
    Result,
    jobs::{Control, HandoffOrigin, Jobs, Run, Spec},
    logging::{self, Context, Filter, Level, Target},
};
use serde_json::{Value, json};
use std::sync::Arc;

pub fn run(jobs: &Jobs, id: &str) -> Result<Arc<Run>> {
    jobs.operator_run(id)
}

fn resident_owner(jobs: &Jobs, id: &str) -> Result<String> {
    jobs.residents
        .owner_of(id)
        .ok_or_else(|| "resident not found on this machine".into())
}

fn thread_owner_or_actor(jobs: &Jobs, actor: &str, thread: Option<&str>) -> Result<String> {
    if let Some(id) = thread
        && let Some(owner) = jobs.thread_owner(id)?
    {
        return Ok(owner);
    }
    Ok(actor.into())
}

fn target_owner_or_actor(jobs: &Jobs, actor: &str, target: Option<&str>) -> Result<String> {
    if let Some(id) = target {
        if let Some(owner) = jobs.residents.owner_of(id) {
            return Ok(owner);
        }
        if let Some(owner) = jobs.thread_owner(id)? {
            return Ok(owner);
        }
    }
    Ok(actor.into())
}

fn schedule_owner(jobs: &Jobs, actor: &str, args: &Value) -> Result<String> {
    if let Some(id) = args["id"].as_str().or_else(|| args["spec"]["id"].as_str())
        && let Some(owner) = jobs.schedules.owner_of(id)
    {
        return Ok(owner);
    }
    target_owner_or_actor(jobs, actor, args["spec"]["target"]["id"].as_str())
}

fn events_owner(jobs: &Jobs, actor: &str, args: &Value) -> Result<String> {
    if let Some(id) = args["id"].as_str()
        && let Some(owner) = jobs.observations.owner_of(id)
    {
        return Ok(owner);
    }
    target_owner_or_actor(jobs, actor, args["spec"]["target"]["id"].as_str())
}

fn definition_owner(jobs: &Jobs, actor: &str, args: &Value) -> Result<String> {
    let action = args["action"].as_str().unwrap_or("");
    if action == "apply" {
        return match args["resident_id"].as_str() {
            Some(id) => resident_owner(jobs, id),
            None => Ok(actor.into()),
        };
    }
    if action == "instantiate"
        && let Some(id) = args["spec"]["id"].as_str()
        && let Some(owner) = jobs.residents.owner_of(id)
    {
        return Ok(owner);
    }
    let id = match action {
        "instantiate" => args["spec"]["definition_id"].as_str(),
        "create" => args["spec"]["id"].as_str(),
        _ => args["id"].as_str(),
    };
    if let Some(id) = id
        && let Some(owner) = jobs.definitions.owner_of(id)
    {
        return Ok(owner);
    }
    Ok(actor.into())
}

fn messaging_owner(jobs: &Jobs, actor: &str, args: &Value) -> String {
    if let Some(id) = args["resident"].as_str()
        && let Some(owner) = jobs.residents.owner_of(id)
    {
        return owner;
    }
    if let Some(id) = args["to"]["instance"].as_str()
        && let Some(owner) = jobs.connectors.owner_of(id)
    {
        return owner;
    }
    if args["action"] == "status"
        && let Some(id) = args["id"].as_str()
        && let Some(owner) = jobs.mailboxes.owner_of(id)
    {
        return owner;
    }
    if let Some(id) = args["instance"].as_str()
        && let Some(owner) = jobs.connectors.owner_of(id)
    {
        return owner;
    }
    actor.into()
}

/// Claims are attributed to the authenticated originating machine. Remote
/// source journals need not be reachable for the destination to accept work.
pub(crate) fn start_handoff(
    jobs: &Arc<Jobs>,
    actor: &str,
    owner: &str,
    request: &Value,
) -> Result<Value> {
    let source: HandoffOrigin = serde_json::from_value(request["source"].clone())?;
    source.validate()?;
    if source.machine_id != actor {
        return Err("Handoff source differs from the authenticated machine".into());
    }
    if actor == jobs.machine_id() {
        let run = jobs.operator_run(&source.run_id)?;
        if run.snapshot().record.spec.thread_id != source.thread_id {
            return Err("Local handoff source does not identify the origin conversation".into());
        }
    }
    let spec: Spec = serde_json::from_value(request["spec"].clone())?;
    let after = request
        .get("after")
        .map(|value| value.as_str().ok_or("after must be a run ID"))
        .transpose()?;
    Ok(serde_json::to_value(
        jobs.start_handoff(owner, spec, after, source)?,
    )?)
}

pub fn operation(jobs: &Arc<Jobs>, actor: &str, request: &Value) -> Result<Value> {
    let op = request["op"].as_str().unwrap_or("");
    logging::record(
        Level::Debug,
        Target::Daemon,
        "operation.requested",
        Context::peer(actor),
        || json!({"op":op}),
        || Value::Null,
    );
    let result = (|| -> Result<Value> {
        match op {
            "attachment" => {
                let result = jobs.attachments.operation(request);
                logging::record(
                    if result.is_ok() {
                        Level::Debug
                    } else {
                        Level::Warn
                    },
                    Target::State,
                    "attachment.operation",
                    Context::peer(actor),
                    || json!({"action":request["action"],"digest":request["file"]["digest"],"offset":request["offset"],"complete":result.as_ref().ok().and_then(|v| v["complete"].as_bool())}),
                    || Value::Null,
                );
                result
            }
            "log_status" => Ok(logging::global()?.status()),
            "log_off" => {
                logging::global()?.off();
                Ok(logging::global()?.status())
            }
            "log_file" => {
                let logger = logging::global()?;
                logger.file(
                    request["path"].as_str().ok_or("log path required")?,
                    serde_json::from_value::<Filter>(
                        request.get("filter").cloned().unwrap_or(json!({})),
                    )?,
                )?;
                logging::record(
                    Level::Info,
                    Target::Daemon,
                    "logging.file_enabled",
                    Context::peer(actor),
                    || json!({"path":request["path"]}),
                    || Value::Null,
                );
                Ok(logger.status())
            }
            "tool_approvals" => jobs.tool_approvals.operation(&request["args"]),
            "held_followup" => jobs.held_followup(actor, request),
            "respond_attempt" => {
                let id = request["id"].as_str().ok_or("run ID required")?;
                let attempt_id = request["attempt_id"]
                    .as_str()
                    .ok_or("response attempt ID required")?;
                crate::jobs::valid_id(attempt_id)?;
                let request_id = &request["request_id"];
                if !(request_id.is_string() || request_id.is_i64() || request_id.is_u64()) {
                    return Err("Backend request ID must be a string or integer".into());
                }
                let result = request.get("result").ok_or("response result required")?;
                run(jobs, id)?.control(Control::Respond {
                    request_id: request_id.clone(),
                    result: result.clone(),
                    attempt: Some(crate::jobs::ResponseAttempt {
                        id: attempt_id.into(),
                        machine: actor.into(),
                    }),
                })?;
                Ok(json!({"accepted":true,"attempt_id":attempt_id}))
            }
            "infrastructure_history" => crate::infrastructure::page(request),
            "start" | "start_checked" | "start_until_handoff" => {
                let owner =
                    thread_owner_or_actor(jobs, actor, request["spec"]["thread_id"].as_str())?;
                let spec = serde_json::from_value::<Spec>(request["spec"].clone())?;
                let expected = spec.start_operation();
                if op != expected {
                    return Err(format!("The selected requirements use {expected}").into());
                }
                Ok(serde_json::to_value(
                    jobs.start_after(
                        &owner,
                        spec,
                        request
                            .get("after")
                            .map(|v| v.as_str().ok_or("after must be a run ID"))
                            .transpose()?,
                    )?,
                )?)
            }
            "start_handoff" => {
                let owner =
                    thread_owner_or_actor(jobs, actor, request["spec"]["thread_id"].as_str())?;
                start_handoff(jobs, actor, &owner, request)
            }
            "thread_move" => jobs.thread_move(request),
            "thread_move_receive" => jobs.receive_thread_move(actor, request),
            "thread_placement" => jobs.thread_placement(request),
            "repo_probe" => {
                let id = request["id"].as_str().ok_or("Run ID required")?;
                jobs.probe_repo(id)
            }
            "thread_head" => {
                let id = request["thread_id"]
                    .as_str()
                    .ok_or("Conversation ID required")?;
                Ok(serde_json::to_value(jobs.thread_head(id)?)?)
            }
            "thread_workspace" => jobs.workspace_files(
                request["thread_id"].as_str().ok_or("thread ID required")?,
                request,
            ),
            "thread_workspace_offer" => jobs.offer_workspace_file(request),
            "thread_history" => crate::thread_history::operation(jobs, actor, request),
            "thread_reasoning" => {
                let id = request["id"].as_str().ok_or("thread id required")?;
                let owner = thread_owner_or_actor(jobs, actor, Some(id))?;
                jobs.thread_reasoning(
                    &owner,
                    id,
                    request
                        .get("patch")
                        .map(|v| serde_json::from_value(v.clone()))
                        .transpose()?,
                )
            }
            "thread_activity" => {
                let id = request["id"].as_str().ok_or("thread id required")?;
                let owner = thread_owner_or_actor(jobs, actor, Some(id))?;
                jobs.thread_activity(&owner, id)
            }
            "context" => {
                let id = request["thread_id"].as_str().ok_or("thread_id required")?;
                let owner = thread_owner_or_actor(jobs, actor, Some(id))?;
                jobs.context_operation(&owner, id, request["args"].clone())
            }
            "events" => {
                let args = &request["args"];
                if args["action"].as_str().unwrap_or("list") == "list" {
                    return Ok(jobs.observations.list_all());
                }
                let owner = events_owner(jobs, actor, args)?;
                jobs.event_operation(&owner, args.clone())
            }
            "schedule" => {
                let args = &request["args"];
                if args["action"].as_str().unwrap_or("list") == "list" {
                    return Ok(jobs.schedules.operator_page(args));
                }
                let owner = schedule_owner(jobs, actor, args)?;
                jobs.schedule_operation(&owner, args.clone())
            }
            "runtime_info" => match request.get("run_id") {
                Some(id) => {
                    let id = id.as_str().ok_or("run_id must be a run ID")?;
                    let owner = run(jobs, id)?.owner();
                    jobs.run_runtime_info(&owner, id)
                }
                None => Ok(jobs.runtime_info()),
            },
            "codex_models" => jobs.codex_models(actor),
            "antigravity_models" => {
                let model = match request.get("model").filter(|model| !model.is_null()) {
                    Some(model) => model.as_str().filter(|s| s.len() <= 256).ok_or(
                        "Antigravity model selection requires a model ID of at most 256 bytes",
                    )?,
                    None => "",
                };
                jobs.antigravity_models(actor, model)
            }
            "openrouter_reasoning_modes" => Ok(jobs.openrouter_reasoning_modes(actor)),
            "claude_models" => jobs.claude_models(actor),
            "messaging" => {
                let args = &request["args"];
                if args["action"].as_str().unwrap_or("list") == "list" {
                    return Ok(crate::messaging::operator_list(jobs, actor));
                }
                let owner = messaging_owner(jobs, actor, args);
                crate::messaging::operation(
                    jobs,
                    &owner,
                    None,
                    args.clone(),
                    format!(
                        "client-messaging:{owner}:{}",
                        args["id"].as_str().unwrap_or("")
                    ),
                )
            }
            "campfire" => crate::campfire::operator(jobs, actor, &request["args"]),
            "mailbox_status" => Ok(jobs.mailboxes.status()),
            "mailbox_send" => {
                let client = request["client_id"].as_str().ok_or("client_id required")?;
                crate::jobs::valid_id(client)?;
                let spec: crate::mailbox::Send =
                    serde_json::from_value(request["message"].clone())?;
                let source = format!("client:{actor}:{client}:{}", spec.id);
                let message = jobs.send_mail(
                    actor,
                    crate::mailbox::Address::Client {
                        machine: actor.into(),
                        id: client.into(),
                    },
                    spec,
                    source,
                )?;
                crate::messaging::legacy_send_result(jobs, &message)
            }
            "resident_inbox" => {
                let id = request["id"].as_str().ok_or("resident id required")?;
                let owner = resident_owner(jobs, id)?;
                jobs.inbox(
                    &owner,
                    crate::mailbox::Address::Resident { id: id.into() },
                    request["after"].as_u64().unwrap_or(0),
                )
            }
            "client_inbox" => {
                let owner = if let Some(machine) = request["machine"].as_str() {
                    crate::state::key(machine)?;
                    machine
                } else {
                    actor
                };
                jobs.inbox(
                    owner,
                    crate::mailbox::Address::Client {
                        machine: owner.into(),
                        id: request["client_id"]
                            .as_str()
                            .ok_or("client id required")?
                            .into(),
                    },
                    request["after"].as_u64().unwrap_or(0),
                )
            }
            "inference_health" => {
                jobs.inference_health(actor, request["offset"].as_u64().unwrap_or(0) as usize)
            }
            "inference_resume" => {
                let failed = request["failed_run_id"]
                    .as_str()
                    .ok_or("failed_run_id required")?;
                let owner = run(jobs, failed)?.owner();
                Ok(serde_json::to_value(
                    jobs.resume_inference(
                        &owner,
                        failed,
                        request["id"].as_str().ok_or("id required")?.into(),
                    )?,
                )?)
            }
            "resident_activate" | "resident_activate_checked" => {
                let id = request["id"].as_str().ok_or("resident id required")?;
                let owner = resident_owner(jobs, id)?;
                let requirements =
                    crate::runtime::requirements(request.get("required_capabilities"))?;
                let checked = op == "resident_activate_checked";
                let has_requirements = !requirements.is_empty();
                if checked != has_requirements {
                    return Err("Activation with capability requirements uses resident_activate_checked and a nonempty required_capabilities set".into());
                }
                Ok(serde_json::to_value(
                    jobs.activate(
                        &owner,
                        id,
                        request["activation_id"]
                            .as_str()
                            .ok_or("activation_id required")?
                            .into(),
                        request["directions"].as_str().unwrap_or("").into(),
                        requirements,
                    )?,
                )?)
            }
            "thread_result" => {
                let id = request["id"].as_str().ok_or("run id required")?;
                let owner = run(jobs, id)?.owner();
                jobs.thread_result(&owner, id)
            }
            "resident_definition" => {
                let args = &request["args"];
                if args["action"].as_str().unwrap_or("list") == "list" {
                    return Ok(jobs.definitions.list_all());
                }
                let owner = definition_owner(jobs, actor, args)?;
                jobs.definition_operation(&owner, args.clone())
            }
            "resident_issues" => Ok(json!(jobs.residents.issues())),
            "resident_create" => {
                let owner = request["spec"]["id"]
                    .as_str()
                    .and_then(|id| jobs.residents.owner_of(id))
                    .unwrap_or_else(|| actor.into());
                Ok(jobs
                    .create_resident(&owner, serde_json::from_value(request["spec"].clone())?)?
                    .operator_view())
            }
            "resident_promote" => {
                let owner =
                    thread_owner_or_actor(jobs, actor, request["spec"]["thread_id"].as_str())?;
                Ok(jobs
                    .promote(&owner, serde_json::from_value(request["spec"].clone())?)?
                    .operator_view())
            }
            "resident_list" => Ok(json!(
                jobs.residents
                    .all()
                    .iter()
                    .map(|r| r.operator_view())
                    .collect::<Vec<_>>()
            )),
            "resident_get" => {
                let id = request["id"].as_str().ok_or("resident id required")?;
                let owner = resident_owner(jobs, id)?;
                Ok(jobs.residents.get(&owner, id)?.operator_view())
            }
            "resident_update" => {
                let id = request["id"].as_str().ok_or("resident id required")?;
                let owner = resident_owner(jobs, id)?;
                let resident = jobs.update_resident(
                    &owner,
                    id,
                    serde_json::from_value(request["patch"].clone())?,
                )?;
                Ok(resident.operator_view())
            }
            "list" => {
                if let Some(page) = request.get("summary_page") {
                    let page = page.as_object().ok_or("summary_page must be an object")?;
                    let after = page.get("after").cloned().unwrap_or(Value::Null);
                    return jobs.operator_summary_page(serde_json::from_value(after)?);
                }
                Ok(json!(jobs.operator_list()))
            }
            "transcript_import" => {
                let owner = match request["spec"]["resident_id"].as_str() {
                    Some(id) => resident_owner(jobs, id)?,
                    None => actor.into(),
                };
                Ok(serde_json::to_value(
                    jobs.import_transcript(
                        &owner,
                        serde_json::from_value(request["spec"].clone())?,
                    )?,
                )?)
            }
            "thread_import" => {
                let owner = request["spec"]["id"]
                    .as_str()
                    .and_then(|id| jobs.operator_run(id).ok())
                    .map(|r| r.owner())
                    .unwrap_or_else(|| actor.into());
                Ok(serde_json::to_value(
                    jobs.import_native(&owner, serde_json::from_value(request["spec"].clone())?)?,
                )?)
            }
            "get" => {
                let id = request["id"].as_str().ok_or("run id required")?;
                Ok(serde_json::to_value(run(jobs, id)?.snapshot())?)
            }
            "control" => {
                let id = request["id"].as_str().ok_or("run id required")?;
                let run = run(jobs, id)?;
                let mut action: Control = serde_json::from_value(request["action"].clone())?;
                if let Control::Steer {
                    attachments,
                    file_context,
                    ..
                } = &mut action
                {
                    jobs.attachments.require(attachments)?;
                    if let Some(execution) = &run.snapshot().record.execution {
                        jobs.attachments.prepare_execution(attachments, execution)?;
                        run.diagnostic(
                            Level::Debug,
                            "execution.attachments_prepared",
                            || json!({"account":execution.account,"attachments":attachments.len()}),
                            || Value::Null,
                        );
                    }
                    *file_context = jobs.attachments.context(attachments);
                }
                run.control(action)?;
                Ok(json!({"accepted":true}))
            }
            "knowledge" => crate::knowledge::receive(jobs, actor, request),
            _ => Err("unknown peer operation".into()),
        }
    })();
    logging::record(
        if result.is_ok() {
            Level::Debug
        } else {
            Level::Warn
        },
        Target::Daemon,
        "operator.operation",
        Context {
            peer_id: Some(actor),
            run_id: request["id"]
                .as_str()
                .or_else(|| request["spec"]["id"].as_str()),
            ..Context::default()
        },
        || json!({"op":op,"accepted":result.is_ok(),"error":result.as_ref().err().map(|e|e.to_string())}),
        || Value::Null,
    );
    result
}
