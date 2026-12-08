//! Coalesced projections of existing workload journals; no separate incident store.
use crate::{
    Result,
    jobs::{self, Jobs, Run, Snapshot, Spec},
    logging::{self, Context, Level, Target},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

pub(crate) fn project(runs: &[Arc<Run>]) -> Result<Vec<Value>> {
    let mut ordered = runs.to_vec();
    ordered.sort_by_cached_key(|run| {
        let inner = run.inner.lock().unwrap();
        let record = &inner.snapshot.record;
        (record.created_at, record.spec.id.clone())
    });
    let mut rows: BTreeMap<(String, String, String), Value> = BTreeMap::new();
    for run in ordered {
        let inner = run.inner.lock().unwrap();
        let s = &inner.snapshot;
        if !crate::runtime::is_inference(&s.record.spec.backend)
            || s.record.transcript_import.is_some()
        {
            continue;
        }
        let mut headers: BTreeMap<(u64, String), Option<u64>> = BTreeMap::new();
        let positions = jobs::Journal::ordered(
            inner
                .journal
                .inference_health_frames
                .iter()
                .chain(inner.journal.positions("inference_exchange_completed"))
                .copied(),
        );
        for e in inner.journal.read(positions.into_iter()) {
            let e = e?;
            let purpose = e.data["purpose"].as_str().unwrap_or("workload").to_owned();
            if e.kind == "inference_exchange_completed" {
                for ((thread, p, _), v) in rows.iter_mut() {
                    if thread == &s.record.spec.thread_id && p == &purpose && v["active"] == true {
                        v["active"] = json!(false);
                        v["resolved_at"] = json!(e.at);
                        v["resolved_run_id"] = json!(s.record.spec.id);
                    }
                }
                continue;
            }
            let frame = &e.data["event"];
            let key = (e.data["step"].as_u64().unwrap_or(0), purpose.clone());
            if frame["type"] == "response_headers" {
                headers.insert(key, frame["status"].as_u64());
                continue;
            }
            if frame["type"] != "exchange_failed" {
                continue;
            }
            let status = headers.get(&key).copied().flatten();
            let category = match status {
                Some(402) => "payment",
                Some(401 | 403) => "authorization",
                Some(429) => "rate_limit",
                Some(400..=499) => "request_rejected",
                Some(500..=599) => "provider_unavailable",
                _ if frame["stage"] == "credential" => "credential",
                _ if frame["reason"]
                    .as_str()
                    .unwrap_or("")
                    .contains("credential") =>
                {
                    "credential"
                }
                _ => "transport_or_protocol",
            };
            let description = match category {
                "payment" => {
                    "The provider rejected inference with HTTP 402. Payment, credit or the request's token allowance can prevent acceptance."
                }
                "authorization" => {
                    "The provider rejected authorization. Host credentials or provider permissions may need correction."
                }
                "rate_limit" => "The provider rejected inference because of a rate limit.",
                "request_rejected" => "The provider rejected this inference request.",
                "provider_unavailable" => "The provider reported a server failure.",
                "credential" => {
                    "The host credential was unavailable or malformed; no provider request was made."
                }
                _ => {
                    "Inference transport or protocol failed; retained frames describe the observed exchange."
                }
            };
            let v=rows.entry((s.record.spec.thread_id.clone(),purpose.clone(),category.into())).or_insert_with(||json!({"thread_id":s.record.spec.thread_id,"resident_id":s.record.spec.resident_id,"backend":s.record.spec.backend,"category":category,"purpose":purpose,"first_at":e.at,"count":0}));
            v["count"] = json!(v["count"].as_u64().unwrap_or(0) + 1);
            v["last_at"] = json!(e.at);
            v["last_run_id"] = json!(s.record.spec.id);
            v["http_status"] = json!(status);
            v["failure_stage"] = json!(frame["stage"].as_str());
            v["failure_code"] = json!(frame["code"].as_str());
            v["model"] = json!(s.record.inference_model());
            v["description"] = json!(description);
            v["active"] = json!(true);
            v["resolved_at"] = Value::Null;
            v["resolved_run_id"] = Value::Null;
        }
    }
    Ok(rows.into_values().collect())
}
pub(crate) fn context(runs: &[Arc<Run>]) -> Result<String> {
    let mut rows = project(runs)?;
    if rows.is_empty() {
        return Ok(String::new());
    }
    rows.sort_by_key(|v| std::cmp::Reverse(v["last_at"].as_u64().unwrap_or(0)));
    let total = rows.len();
    rows.truncate(8);
    Ok(format!(
        "\nInference health is a coalesced projection of retained execution records, not correspondence. Counts describe observed failed exchanges. A resolved incident means a later exchange completed, not that earlier work succeeded. Earlier tool effects are not automatically repeated. Recent incident categories: {} of {}. {}",
        rows.len(),
        total,
        json!(rows)
    ))
}
fn payment_cooldown_ms() -> u64 {
    std::env::var("BOXEN_PAYMENT_COOLDOWN_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|ms| (500..=600_000).contains(ms))
        .unwrap_or(60_000)
}

impl Jobs {
    pub(crate) fn payment_cooldown(
        &self,
        owner: &str,
        thread: &str,
        backend: &str,
        model: &str,
        time: u64,
    ) -> Option<u64> {
        const WINDOW_MS: u64 = 10 * 60_000;
        let cooldown_ms = payment_cooldown_ms();
        if !crate::runtime::is_inference(backend) {
            return None;
        }
        let mut latest = 0;
        let mut previous = 0;
        let mut completed = 0;
        let cutoff = time.saturating_sub(WINDOW_MS + cooldown_ms);
        for run in self.thread_runs(thread) {
            let inner = run.inner.lock().unwrap();
            let record = &inner.snapshot.record;
            if record.owner != owner
                || record.spec.backend != backend
                || record.spec.model != model
                || inner.journal.last_at < cutoff
            {
                continue;
            }
            if inner.snapshot.status == "completed" {
                completed = completed.max(inner.journal.last_at);
            } else if let Some(at) = inner.journal.workload_payment_at
                && at >= cutoff
                && self
                    .run_machine(&record.spec.id)
                    .is_ok_and(|machine| machine == self.machine_id())
            {
                if at >= latest {
                    previous = latest;
                    latest = at;
                } else {
                    previous = previous.max(at);
                }
            }
        }
        let deadline = latest.saturating_add(cooldown_ms);
        (previous > completed && latest - previous <= WINDOW_MS && deadline > time)
            .then_some(deadline)
    }

    pub(crate) fn automatic_payment_cooldown(
        &self,
        owner: &str,
        target: &crate::scheduler::WorkloadTarget,
        time: u64,
    ) -> Option<u64> {
        use crate::scheduler::WorkloadTarget;
        match target {
            WorkloadTarget::Resident { id } => {
                let resident = self.residents.get(owner, id).ok()?;
                self.payment_cooldown(owner, id, &resident.backend, &resident.model, time)
            }
            WorkloadTarget::Thread { id } => {
                let spec = self.anonymous_thread_spec(owner, id).ok()?;
                self.payment_cooldown(owner, id, &spec.backend, &spec.model, time)
            }
        }
    }

    pub(crate) fn report_payment_deferral(owner: &str, thread: &str, trigger: &str, until: u64) {
        logging::record(
            Level::Debug,
            Target::Workload,
            "inference.payment_cooldown_deferred",
            Context {
                peer_id: Some(owner),
                thread_id: Some(thread),
                ..Context::default()
            },
            || json!({"trigger":trigger,"retry_at_ms":until,"http_status":402}),
            || Value::Null,
        );
    }

    pub fn inference_health(&self, actor: &str, offset: usize) -> Result<Value> {
        let mut runs = Vec::new();
        let mut thread_owners = BTreeMap::new();
        for run in self.runs.lock().unwrap().values() {
            let record = &run.inner.lock().unwrap().snapshot.record;
            thread_owners
                .entry(record.spec.thread_id.clone())
                .or_insert_with(|| record.owner.clone());
            runs.push(Arc::clone(run));
        }
        let mut rows = project(&runs)?;
        rows.sort_by_key(|v| {
            (
                v["active"] != true,
                std::cmp::Reverse(v["last_at"].as_u64().unwrap_or(0)),
            )
        });
        let total = rows.len();
        let mut page: Vec<_> = rows.into_iter().skip(offset).take(50).collect();
        let time = jobs::now();
        for row in &mut page {
            if row["active"] != true || row["category"] != "payment" || row["purpose"] != "workload"
            {
                continue;
            }
            let id = row["thread_id"].as_str().unwrap_or_default().to_owned();
            let Some(owner) = thread_owners.get(&id).map(String::as_str) else {
                continue;
            };
            use crate::scheduler::WorkloadTarget;
            let target = if row["resident_id"].is_string() {
                WorkloadTarget::Resident { id }
            } else {
                WorkloadTarget::Thread { id }
            };
            if let Some(until) = self.automatic_payment_cooldown(owner, &target, time) {
                row["automatic_cooldown_until_ms"] = json!(until);
            }
        }
        let next = offset.saturating_add(page.len());
        logging::record(
            Level::Debug,
            Target::Workload,
            "inference.health_read",
            Context::peer(actor),
            || json!({"total":total,"offset":offset,"returned":page.len()}),
            || Value::Null,
        );
        Ok(
            json!({"incidents":page,"total":total,"next_offset":if next<total{Some(next)}else{None}}),
        )
    }
    pub fn resume_inference(
        self: &Arc<Self>,
        owner: &str,
        failed: &str,
        id: String,
    ) -> Result<Snapshot> {
        let result = (|| {
            jobs::valid_id(&id)?;
            let _transition = self.transitions.lock().unwrap();
            let prior = self.get(owner, failed)?.snapshot();
            if !crate::runtime::is_inference(&prior.record.spec.backend) {
                return Err("inference continuation applies to the built-in runtime".into());
            }
            let directions = format!(
                "Continuation after interrupted inference in run {failed}. Accepted history retains the original request. Earlier tool effects and outgoing messages are not automatically repeated; unknown effects remain unknown."
            );
            if let Ok(r) = self.get(owner, &id) {
                let s = r.snapshot();
                if s.record.spec.thread_id == prior.record.spec.thread_id
                    && (s.record.spec.prompt == directions
                        || s.record
                            .mailbox
                            .as_ref()
                            .is_some_and(|a| a.directions == directions))
                {
                    return Ok(s);
                }
                return Err("continuation ID belongs to different input".into());
            }
            if prior.status != "interrupted" {
                return Err(
                    "continuation requires an interrupted run; completed work is not retried"
                        .into(),
                );
            }
            let latest = self
                .thread_runs(&prior.record.spec.thread_id)
                .into_iter()
                .map(|r| r.snapshot())
                .filter(|r| r.record.owner == owner)
                .last();
            if latest.is_none_or(|r| r.record.spec.id != failed) {
                return Err("a later run already exists; the current conversation can continue without replaying this incident".into());
            }
            if let Some(resident) = &prior.record.spec.resident_id {
                return self
                    .activate_locked(
                        owner,
                        resident,
                        id,
                        directions,
                        jobs::ActivationCause::Manual,
                        prior.record.spec.required_capabilities.clone(),
                    )?
                    .ok_or_else(|| "continuation did not accept an activation".into());
            }
            let mut spec: Spec = prior.record.spec;
            spec.completion_handoff = None;
            spec.reasoning_effort = None;
            if prior.record.automatic_cwd {
                spec.cwd.clear();
            }
            spec.id = id;
            spec.prompt = directions;
            self.start_locked(owner, spec, None, None, None, None)
        })();
        logging::record(
            if result.is_ok() {
                Level::Info
            } else {
                Level::Warn
            },
            Target::Workload,
            "inference.resume_outcome",
            Context::peer(owner),
            || json!({"source_run_id":failed,"accepted":result.is_ok(),"run_id":result.as_ref().ok().map(|s|&s.record.spec.id),"error":result.as_ref().err().map(|e|e.to_string())}),
            || Value::Null,
        );
        result
    }
}
