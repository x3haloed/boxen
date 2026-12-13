//! Client projections only: the daemon's correspondence journal owns delivery.
use crate::{
    Action, Data, Desktop,
    client::{Client, Publisher, Update},
    model::{Destination, Pane, ThreadKey},
};
use eframe::egui::{self, RichText};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedMail {
    pub drafts: Vec<Draft>,
    pub read: HashSet<ThreadKey>,
}
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    pub id: String,
    pub parent: Option<ThreadKey>,
    pub recipient: Option<ThreadKey>,
    pub subject: String,
    pub body: String,
    pub files: Vec<crate::attachments::FileRef>,
    pub pending: Option<PendingMail>,
    pub accepted: Option<String>,
    pub last_receipt: Option<Value>,
    pub error: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct PendingMail {
    pub destination: Destination,
    pub request: Value,
}
#[derive(Default)]
pub struct Mailbox {
    pub messages: HashMap<ThreadKey, Value>,
    pub residents: HashMap<String, Vec<Value>>,
    pub errors: HashMap<String, String>,
    pub sending: HashSet<String>,
    pub filter: String,
    pub selected: Option<ThreadKey>,
    pub outgoing: HashMap<ThreadKey, Value>,
    pub watching: Arc<Mutex<HashSet<ThreadKey>>>,
    pub history_errors: HashMap<ThreadKey, String>,
    pub human_inbox_errors: HashMap<String, String>,
    operator_inboxes: HashMap<ThreadKey, OperatorInbox>,
}
#[derive(Default)]
struct OperatorInbox {
    page: Value,
    past: Vec<u64>,
    after: u64,
    pending: Option<(String, u64)>,
    error: Option<String>,
}
pub enum MailUpdate {
    ResidentSetting(ThreadKey, &'static str, Result<Value, String>),
    OperatorInbox {
        key: ThreadKey,
        request_id: String,
        result: Result<Value, String>,
    },
    HumanInbox {
        destination: Destination,
        inbox: Result<Value, String>,
    },
    Outgoing {
        peer: String,
        messages: Vec<Value>,
        agent: String,
        error: Option<String>,
    },
    Receipt {
        draft: String,
        id: String,
        result: Result<Value, String>,
    },
    Page {
        destination: Destination,
        client_id: String,
        residents: Result<Vec<Value>, String>,
        inbox: Result<Value, String>,
        definitions: Result<Value, String>,
        health: Result<Value, String>,
    },
    Sent {
        draft: String,
        id: String,
        result: Result<Value, String>,
    },
}
pub enum MailAction {
    Access(ThreadKey, u64, String),
    Reasoning(ThreadKey, u64, String),
    Open(ThreadKey, bool),
    Pin(Pane),
    New,
    Resume(String),
    Send(String),
    Retry(String),
    OperatorInbox(ThreadKey, u64),
}
impl Client {
    pub fn mail_poll(
        &self,
        destination: Destination,
        client_id: String,
        publisher: Publisher,
        stop: Arc<AtomicBool>,
        watching: Arc<Mutex<HashSet<ThreadKey>>>,
    ) {
        let client = self.clone();
        std::thread::spawn(move || {
            let mut after = 0;
            let mut host_after = 0;
            let mut sent_cursors = HashMap::new();
            let mut resident_refresh = std::time::Instant::now() - Duration::from_secs(10);
            let mut resident_cache: Result<Vec<Value>, String> = Ok(vec![]);
            let mut definitions = Ok(json!({"definitions":[]}));
            let mut health = Ok(json!({"incidents":[]}));
            while !stop.load(Ordering::Relaxed) {
                if resident_refresh.elapsed() >= Duration::from_secs(10) {
                    resident_cache = client
                        .operation(&destination, json!({"op":"resident_list"}))
                        .and_then(|v| {
                            v.as_array()
                                .map(|rows| {
                                    rows.iter()
                                        .map(|r| {
                                            json!({
                                                "id": r["id"],
                                                "name": r["name"],
                                                "backend": r["backend"],
                                                "revision": r["revision"],
                                                "access": r["access"],
                                                "access_modes": r["access_modes"],
                                                "model": r["model"],
                                                "definition": r["definition"],
                                                "thread_id": r["thread_id"],
                                                "auto_activate": r["auto_activate"],
                                                "promoted": r["promotion"].is_object(),
                                            })
                                        })
                                        .collect()
                                })
                                .ok_or("Invalid resident list".into())
                        });
                    if resident_cache.is_ok() {
                        definitions = client.operation(
                            &destination,
                            json!({"op":"resident_definition","args":{"action":"list"}}),
                        );
                        health = client.operation(&destination, json!({"op":"inference_health"}));
                    } else {
                        definitions = Err("Machine unavailable".into());
                        health = Err("Machine unavailable".into());
                    }
                    resident_refresh = std::time::Instant::now();
                }
                if let Ok(rows) = &resident_cache {
                    for resident in rows {
                        let Some(id) = resident["id"].as_str() else {
                            continue;
                        };
                        if !watching.lock().unwrap().contains(&ThreadKey {
                            peer: destination.key.clone(),
                            id: id.into(),
                        }) {
                            continue;
                        }
                        let cursor = sent_cursors.entry(id.to_owned()).or_insert(0);
                        match client.operation(
                            &destination,
                            json!({"op":"resident_inbox","id":id,"after":*cursor}),
                        ) {
                            Ok(page) => {
                                *cursor =
                                    page["next_after"].as_u64().unwrap_or(*cursor).max(*cursor);
                                let messages = page["messages"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter(|m| human_sender(m))
                                    .cloned()
                                    .collect();
                                if !publisher.send(Update::Mail(MailUpdate::Outgoing {
                                    peer: destination.key.clone(),
                                    messages,
                                    agent: id.into(),
                                    error: None,
                                })) {
                                    return;
                                }
                            }
                            Err(error) => {
                                if !publisher.send(Update::Mail(MailUpdate::Outgoing {
                                    peer: destination.key.clone(),
                                    agent: id.into(),
                                    messages: vec![],
                                    error: Some(error),
                                })) {
                                    return;
                                }
                            }
                        }
                    }
                }
                let mut host_more = false;
                if destination.key != client_id {
                    let inbox = client.operation(&destination, json!({"op":"client_inbox", "machine":destination.key, "client_id":destination.key, "after":host_after}));
                    if let Ok(page) = &inbox {
                        let next = page["next_after"]
                            .as_u64()
                            .unwrap_or(host_after)
                            .max(host_after);
                        host_more = next > host_after;
                        host_after = next;
                    }
                    if !publisher.send(Update::Mail(MailUpdate::HumanInbox {
                        destination: destination.clone(),
                        inbox,
                    })) {
                        return;
                    }
                }
                let residents = resident_cache.clone();
                let previous = after;
                let inbox = client.operation(
                    &destination,
                    json!({"op":"client_inbox","machine":client_id,"client_id":client_id,"after":after}),
                );
                if let Ok(v) = &inbox {
                    after = v["next_after"].as_u64().unwrap_or(after).max(after);
                }
                let more = inbox
                    .as_ref()
                    .is_ok_and(|v| v["messages"].as_array().is_some_and(|m| !m.is_empty()));
                if !publisher.send(Update::Mail(MailUpdate::Page {
                    destination: destination.clone(),
                    client_id: client_id.clone(),
                    residents,
                    inbox,
                    definitions: definitions.clone(),
                    health: health.clone(),
                })) {
                    return;
                }
                // Drain paginated input without losing older pages. Empty pages wait for new arrivals.
                if (more && after > previous) || host_more {
                    std::thread::sleep(Duration::from_millis(25));
                    continue;
                }
                for _ in 0..20 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
    }
    pub(crate) fn mail_receipts(
        &self,
        destination: Destination,
        checks: Vec<(String, String)>,
        publisher: Publisher,
    ) {
        let client = self.clone();
        std::thread::spawn(move || {
            for (draft, id) in checks {
                let result = client.operation(
                    &destination,
                    json!({"op":"messaging","args":{"action":"status","id":id}}),
                );
                if !publisher.send(Update::Mail(MailUpdate::Receipt { draft, id, result })) {
                    break;
                }
            }
        });
    }
    fn mail_submit(&self, pending: PendingMail, draft: String, publisher: Publisher, lookup: bool) {
        let client = self.clone();
        std::thread::spawn(move || {
            let id = pending.request["message"]["id"]
                .as_str()
                .unwrap_or("")
                .to_owned();
            let request = if lookup {
                json!({"op":"messaging","args":{"action":"status","id":id}})
            } else {
                pending.request.clone()
            };
            let result = client
                .operation(&pending.destination, request)
                .map(|receipt| {
                    if lookup && receipt["id"] == id {
                        // Status has connector-shaped addresses. The exact saved
                        // envelope still owns reply provenance and file references.
                        let mut envelope = pending.request["message"].clone();
                        envelope["accepted_at"] = receipt["accepted_at"].clone();
                        envelope["accepted_on"] = json!(pending.destination.key);
                        envelope["delivery"] = receipt["delivery"].clone();
                        envelope
                    } else {
                        receipt
                    }
                });
            publisher.send(Update::Mail(MailUpdate::Sent { draft, id, result }));
        });
    }
}
impl Mailbox {
    fn remember_outgoing(&mut self, key: ThreadKey, mut message: Value) {
        if let Some(older) = self.outgoing.get(&key)
            && older["activation_input"].is_object()
            && !message["activation_input"]["seq"].is_number()
        {
            message["activation_input"] = older["activation_input"].clone();
        }
        self.outgoing.insert(key, message);
    }

    pub fn note_presentation(&mut self, peer: &str, snapshot: &Value) {
        let record = &snapshot["record"];
        let Some(run) = record["spec"]["id"].as_str() else {
            return;
        };
        let Some(ids) = record["mailbox"]["message_ids"].as_array() else {
            return;
        };
        for id in ids.iter().filter_map(Value::as_str) {
            let key = ThreadKey {
                peer: peer.into(),
                id: id.into(),
            };
            if let Some(message) = self.outgoing.get_mut(&key) {
                let seq = snapshot["activation_input_seq"].as_u64();
                if seq.is_some() || !message["activation_input"]["seq"].is_number() {
                    message["activation_input"] = json!({"run_id":run,"seq":seq});
                }
            }
        }
    }
}

impl Desktop {
    pub(crate) fn mail_update(&mut self, update: MailUpdate) {
        match update {
            MailUpdate::ResidentSetting(key, setting, result) => {
                self.data.notice = match result {
                    Ok(r) => {
                        self.data.agents.setting_saved(&key, &r);
                        format!(
                            "{setting} saved for future activations · revision {}",
                            r["revision"]
                        )
                    }
                    Err(e) => format!(
                        "{setting} change unconfirmed. Check the latest revision before retrying. {e}"
                    ),
                };
            }
            MailUpdate::OperatorInbox {
                key,
                request_id,
                result,
            } => {
                let Some(inbox) = self.data.mail.operator_inboxes.get_mut(&key) else {
                    return;
                };
                let Some((pending, after)) = &inbox.pending else {
                    return;
                };
                if *pending != request_id {
                    return;
                }
                let after = *after;
                inbox.pending = None;
                match result {
                    Ok(page) => {
                        if inbox.after < after {
                            inbox.past.push(inbox.after);
                        } else if inbox.after > after {
                            inbox.past.pop();
                        }
                        inbox.after = after;
                        inbox.page = page;
                        inbox.error = None;
                    }
                    Err(error) => inbox.error = Some(error),
                }
            }
            MailUpdate::HumanInbox { destination, inbox } => match inbox {
                Ok(page) => {
                    self.data.mail.human_inbox_errors.remove(&destination.key);
                    for message in page["messages"].as_array().into_iter().flatten() {
                        if let Some(id) = message["id"].as_str() {
                            self.data.mail.messages.insert(
                                ThreadKey {
                                    peer: destination.key.clone(),
                                    id: id.into(),
                                },
                                message.clone(),
                            );
                        }
                    }
                }
                Err(error) => {
                    self.data
                        .mail
                        .human_inbox_errors
                        .insert(destination.key, error);
                }
            },
            MailUpdate::Outgoing {
                peer,
                messages,
                agent,
                error,
            } => {
                let key = ThreadKey {
                    peer: peer.clone(),
                    id: agent,
                };
                if let Some(error) = error {
                    self.data.mail.history_errors.insert(key, error);
                } else {
                    self.data.mail.history_errors.remove(&key);
                }
                for message in messages {
                    if let Some(id) = message["id"].as_str() {
                        self.data.mail.remember_outgoing(
                            ThreadKey {
                                peer: peer.clone(),
                                id: id.into(),
                            },
                            message,
                        );
                    }
                }
            }
            MailUpdate::Page {
                destination,
                client_id,
                residents,
                inbox,
                definitions,
                health,
            } => {
                if client_id != self.data.local_key {
                    return;
                }
                let peer = destination.key;
                self.data
                    .agents
                    .metadata(&peer, &residents, definitions, health);
                self.data.mail.errors.remove(&peer);
                match residents {
                    Ok(v) => {
                        self.data.mail.residents.insert(peer.clone(), v);
                    }
                    Err(e) => {
                        self.data.mail.errors.insert(peer.clone(), e);
                    }
                }
                match inbox {
                    Ok(v) => {
                        for message in v["messages"].as_array().into_iter().flatten() {
                            if let Some(id) = message["id"].as_str() {
                                self.data.mail.messages.insert(
                                    ThreadKey {
                                        peer: peer.clone(),
                                        id: id.into(),
                                    },
                                    message.clone(),
                                );
                            }
                        }
                    }
                    Err(e) => {
                        self.data.mail.errors.insert(peer.clone(), e);
                    }
                }
                // Reconcile exact pending IDs, never resubmit on polling or restart.
                if let Some(client) = &self.client {
                    for draft in &self.data.saved.mail.drafts {
                        if let Some(p) = &draft.pending
                            && p.destination.key == peer
                            && self.data.mail.sending.insert(draft.id.clone())
                        {
                            client.mail_submit(
                                p.clone(),
                                draft.id.clone(),
                                self.bus.publisher(),
                                true,
                            );
                        }
                    }
                }
            }
            MailUpdate::Receipt { draft, id, result } => {
                if let Ok(value) = result
                    && value["id"] == id
                    && let Some(d) = self.data.saved.mail.drafts.iter_mut().find(|d| {
                        d.id == draft && d.last_receipt.as_ref().is_some_and(|v| v["id"] == id)
                    })
                {
                    // Advance delivery state without replacing the accepted
                    // envelope or clearing the next draft.
                    if let Some(message) = &mut d.last_receipt {
                        message["delivery"] = value["delivery"].clone();
                        if let Some(target) = &d.recipient {
                            self.data.mail.remember_outgoing(
                                ThreadKey {
                                    peer: target.peer.clone(),
                                    id,
                                },
                                message.clone(),
                            );
                        }
                    }
                }
            }
            MailUpdate::Sent { draft, id, result } => {
                self.data.mail.sending.remove(&draft);
                if let Some(d) = self
                    .data
                    .saved
                    .mail
                    .drafts
                    .iter_mut()
                    .find(|d| d.id == draft)
                    && d.pending
                        .as_ref()
                        .is_some_and(|p| p.request["message"]["id"] == id)
                {
                    match result {
                        Ok(v) if v["id"] == id => {
                            if let Some(target) = &d.recipient {
                                self.data.mail.remember_outgoing(ThreadKey { peer: target.peer.clone(), id: id.clone() }, v.clone());
                            }
                            d.pending = None;
                            d.last_receipt = Some(v);
                            d.accepted = Some(id);
                            d.error = None;
                            d.body.clear();
                            d.files.clear();
                        }
                        Ok(_) => d.error = Some("The daemon returned an unexpected receipt. Delivery remains unconfirmed.".into()),
                        Err(e) => d.error = Some(format!("Delivery unconfirmed: {e}")),
                    }
                }
                self.persist();
            }
        }
    }
    fn save_resident_setting(&mut self, key: ThreadKey, label: &'static str, patch: Value) {
        let Some(client) = self.client.clone() else {
            self.data.notice = "Daemon unavailable".into();
            return;
        };
        let destination = crate::conversation::destination(&self.data, &key.peer);
        let publisher = self.bus.publisher();
        self.data.notice = format!("Saving resident {}…", label.to_lowercase());
        std::thread::spawn(move || {
            let result = client.operation(
                &destination,
                json!({"op":"resident_update","id":key.id,"patch":patch}),
            );
            publisher.send(Update::Mail(MailUpdate::ResidentSetting(
                key, label, result,
            )));
        });
    }

    pub(crate) fn mail_action(&mut self, action: MailAction) {
        match action {
            MailAction::Access(key, revision, access) => self.save_resident_setting(
                key,
                "Access",
                json!({"expected_revision":revision,"access":access}),
            ),
            MailAction::Reasoning(key, revision, effort) => self.save_resident_setting(
                key,
                "Reasoning",
                json!({"expected_revision":revision,"reasoning_effort":effort}),
            ),
            MailAction::OperatorInbox(key, after) => {
                let Some(client) = self.client.clone() else {
                    return;
                };
                let inbox = self
                    .data
                    .mail
                    .operator_inboxes
                    .entry(key.clone())
                    .or_default();
                if inbox.pending.is_some() {
                    return;
                }
                let request_id = crate::new_id();
                inbox.pending = Some((request_id.clone(), after));
                let destination = crate::conversation::destination(&self.data, &key.peer);
                let publisher = self.bus.publisher();
                std::thread::spawn(move || {
                    let result = client.operation(
                        &destination,
                        json!({"op":"resident_inbox","id":key.id,"after":after}),
                    );
                    publisher.send(Update::Mail(MailUpdate::OperatorInbox {
                        key,
                        request_id,
                        result,
                    }));
                });
            }

            MailAction::Open(key, pin) => {
                self.data.saved.mail.read.insert(key.clone());
                self.data.mail.selected = Some(key.clone());
                self.data.saved.workspace.open_message(key, pin);
            }
            MailAction::Pin(pane) => self.data.saved.workspace.pin_pane(&pane),
            MailAction::Resume(id) => {
                if self
                    .data
                    .saved
                    .mail
                    .drafts
                    .iter()
                    .any(|d| d.id == id && d.parent.is_none())
                {
                    self.data.saved.workspace.open_compose(id);
                }
            }
            MailAction::New => {
                let id = crate::new_id();
                self.data.saved.mail.drafts.push(Draft {
                    id: id.clone(),
                    ..Default::default()
                });
                self.data.saved.workspace.open_compose(id);
            }
            MailAction::Send(id) => {
                let Some(draft) = self
                    .data
                    .saved
                    .mail
                    .drafts
                    .iter()
                    .find(|d| d.id == id)
                    .cloned()
                else {
                    return;
                };
                if draft.pending.is_some() {
                    return;
                }
                let Some(target) = draft.recipient else {
                    return;
                };
                if !self
                    .data
                    .saved
                    .destinations
                    .iter()
                    .any(|d| d.key == target.peer)
                {
                    return;
                }
                if draft.subject.trim().is_empty()
                    || (draft.body.trim().is_empty() && draft.files.is_empty())
                    || draft.subject.len() > 256
                    || draft.body.len() > 32768
                {
                    return;
                }
                let pending = PendingMail {
                    destination: Destination {
                        key: self.data.local_key.clone(),
                        label: "This machine".into(),
                        address: String::new(),
                    },
                    request: json!({"op":"mailbox_send","client_id":self.data.local_key,"message":{"id":crate::new_id(),"to":{"type":"resident","id":target.id},"subject":draft.subject,"body":draft.body,"attachments":draft.files,"in_reply_to":draft.parent.map(|p|p.id)}}),
                };
                let d = self
                    .data
                    .saved
                    .mail
                    .drafts
                    .iter_mut()
                    .find(|d| d.id == id)
                    .unwrap();
                if id.starts_with("chat:") {
                    let outbox = format!(
                        "outbox:{}",
                        pending.request["message"]["id"].as_str().unwrap_or("")
                    );
                    let mut retained = d.clone();
                    retained.id = outbox.clone();
                    retained.pending = Some(pending);
                    retained.error = None;
                    retained.accepted = None;
                    retained.last_receipt = None;
                    d.parent = None;
                    d.body.clear();
                    d.files.clear();
                    d.pending = None;
                    self.data.saved.mail.drafts.push(retained);
                    if self.persist() {
                        self.mail_action(MailAction::Retry(outbox));
                    }
                    return;
                }
                d.pending = Some(pending);
                d.error = None;
                d.accepted = None;
                if self.persist() {
                    self.mail_action(MailAction::Retry(id));
                }
            }
            MailAction::Retry(id) => {
                if self.data.mail.sending.contains(&id) {
                    return;
                }
                let Some(p) = self
                    .data
                    .saved
                    .mail
                    .drafts
                    .iter()
                    .find(|d| d.id == id)
                    .and_then(|d| d.pending.clone())
                else {
                    return;
                };
                // A saved exact request is the only request that an explicit retry can transmit.
                if !self.persist() {
                    return;
                }
                if let Some(client) = &self.client {
                    self.data.mail.sending.insert(id.clone());
                    client.mail_submit(p, id, self.bus.publisher(), false);
                }
            }
        }
    }
}
fn agent_name(data: &Data, key: &ThreadKey) -> String {
    let name = data
        .mail
        .residents
        .get(&key.peer)
        .into_iter()
        .flatten()
        .find(|r| r["id"] == key.id)
        .and_then(|r| r["name"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| key.id.chars().take(12).collect());
    let machine = data
        .saved
        .destinations
        .iter()
        .find(|d| d.key == key.peer)
        .map(|d| d.label.as_str())
        .unwrap_or("Machine");
    format!("{name} · {machine}")
}
pub fn message_title(data: &Data, key: &ThreadKey) -> String {
    data.mail
        .messages
        .get(key)
        .and_then(|m| m["subject"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Message")
        .chars()
        .take(48)
        .collect()
}
pub fn inbox(ui: &mut egui::Ui, data: &mut Data, actions: &mut Vec<Action>) {
    ui.horizontal(|ui| {
        ui.heading("Mail");
        if ui.button("New message").clicked() {
            actions.push(Action::Mail(MailAction::New));
        }
    });
    ui.add(
        egui::TextEdit::singleline(&mut data.mail.filter).margin(crate::console_style::FIELD_MARGIN)
            .hint_text("Filter messages…")
            .desired_width(f32::INFINITY),
    );
    ui.weak("Your network inbox · replies are optional");
    if !data.local_key.is_empty() {
        ui.button("Copy mailbox address")
            .on_hover_text("Other Boxen clients can use this same address.")
            .clicked()
            .then(|| {
                ui.ctx()
                    .copy_text(format!("client:{}:{}", data.local_key, data.local_key))
            });
    }
    for dest in &data.saved.destinations {
        if let Some(error) = data.mail.human_inbox_errors.get(&dest.key) {
            ui.colored_label(
                egui::Color32::YELLOW,
                format!("{} history · {error}", dest.label),
            );
        }
        if let Some(error) = data.mail.errors.get(&dest.key) {
            ui.colored_label(egui::Color32::YELLOW, format!("{} · {error}", dest.label));
        }
    }
    let drafts: Vec<_> = data
        .saved
        .mail
        .drafts
        .iter()
        .filter(|d| {
            !d.id.starts_with("chat:")
                && !d.id.starts_with("outbox:")
                && d.parent.is_none()
                && (d.pending.is_some()
                    || (d.accepted.is_none() && (!d.subject.is_empty() || !d.body.is_empty())))
        })
        .collect();
    if !drafts.is_empty() {
        egui::CollapsingHeader::new(format!("Drafts ({})", drafts.len())).show(ui, |ui| {
            for draft in drafts {
                if ui
                    .button(if draft.subject.is_empty() {
                        "Untitled message"
                    } else {
                        &draft.subject
                    })
                    .clicked()
                {
                    actions.push(Action::Mail(MailAction::Resume(draft.id.clone())));
                }
            }
        });
    }
    ui.separator();
    let filter = data.mail.filter.to_lowercase();
    let mut messages: Vec<_> = data.mail.messages.iter().collect();
    messages.sort_by(|(ka, a), (kb, b)| {
        b["accepted_at"]
            .as_u64()
            .cmp(&a["accepted_at"].as_u64())
            .then_with(|| ka.peer.cmp(&kb.peer))
            .then_with(|| kb.id.cmp(&ka.id))
    });
    egui::ScrollArea::vertical()
        .id_salt("correspondence-inbox")
        .show(ui, |ui| {
            if messages.is_empty() {
                ui.weak("No messages yet.");
            }
            for (key, m) in messages {
                let sender = agent_name(
                    data,
                    &ThreadKey {
                        peer: m["network"]["source_machine"]
                            .as_str()
                            .unwrap_or(&key.peer)
                            .into(),
                        id: m["sender"]["id"].as_str().unwrap_or("").into(),
                    },
                );
                let subject = m["subject"].as_str().unwrap_or("(No subject)");
                let body = m["body"].as_str().unwrap_or("");
                if !filter.is_empty()
                    && !format!("{sender} {subject} {body}")
                        .to_lowercase()
                        .contains(&filter)
                {
                    continue;
                }
                let text = RichText::new(format!("{subject}\n{sender}"));
                let text = if data.saved.mail.read.contains(key) {
                    text
                } else {
                    text.strong()
                };
                let response = ui.add(
                    egui::Button::selectable(data.mail.selected.as_ref() == Some(key), text).wrap(),
                );
                if response.clicked() || response.double_clicked() {
                    actions.push(Action::Mail(MailAction::Open(
                        key.clone(),
                        response.double_clicked(),
                    )));
                }
            }
        });
}
pub fn details(ui: &mut egui::Ui, pane: &Pane, data: &mut Data, actions: &mut Vec<Action>) {
    let (draft_id, parent) = match pane {
        Pane::Message(key) => {
            let Some(message) = data.mail.messages.get(key).cloned() else {
                ui.weak("Loading this message from its mailbox…");
                return;
            };
            ui.heading(message["subject"].as_str().unwrap_or("(No subject)"));
            let target = message["reply_to"]
                .as_object()
                .filter(|a| a.get("type").and_then(Value::as_str) == Some("resident"))
                .map(|a| a["id"].as_str().unwrap_or(""))
                .or_else(|| {
                    (message["sender"]["type"] == "resident")
                        .then(|| message["sender"]["id"].as_str().unwrap_or(""))
                });
            let recipient = target.map(|id| ThreadKey {
                peer: message["network"]["source_machine"]
                    .as_str()
                    .unwrap_or(&key.peer)
                    .into(),
                id: id.into(),
            });
            ui.label(format!(
                "From: {}",
                agent_name(
                    data,
                    &ThreadKey {
                        peer: message["network"]["source_machine"]
                            .as_str()
                            .unwrap_or(&key.peer)
                            .into(),
                        id: message["sender"]["id"].as_str().unwrap_or("").into()
                    }
                )
            ));
            ui.weak("To: you · accepted into your mailbox");
            if !message["in_reply_to"].is_null() {
                ui.small(format!(
                    "In reply to {}",
                    message["in_reply_to"].as_str().unwrap_or("")
                ));
            }
            let height = (ui.available_height() - 220.)
                .min(ui.clip_rect().height() * 0.4)
                .max(40.);
            egui::ScrollArea::vertical()
                .id_salt(("message", &key.peer, &key.id))
                .max_height(height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(message["body"].as_str().unwrap_or(""))
                            .wrap()
                            .selectable(true),
                    );
                });
            let id = format!("reply:{}:{}", key.peer, key.id);
            if !data.saved.mail.drafts.iter().any(|d| d.id == id) {
                data.saved.mail.drafts.push(Draft {
                    id: id.clone(),
                    parent: Some(key.clone()),
                    recipient,
                    subject: format!("Re: {}", message["subject"].as_str().unwrap_or("Message")),
                    ..Default::default()
                });
            }
            (id, Some(key.clone()))
        }
        Pane::Compose(id) => {
            ui.heading("New message");
            (id.clone(), None)
        }
        _ => return,
    };
    ui.separator();
    let targets: Vec<_> = data
        .saved
        .destinations
        .iter()
        .flat_map(|dest| {
            data.mail
                .residents
                .get(&dest.key)
                .into_iter()
                .flatten()
                .filter_map(|r| {
                    r["id"].as_str().map(|id| ThreadKey {
                        peer: dest.key.clone(),
                        id: id.into(),
                    })
                })
        })
        .map(|key| {
            let label = format!(
                "{} · {}",
                agent_name(data, &key),
                key.id.chars().take(8).collect::<String>()
            );
            (key, label)
        })
        .collect();
    let Some(draft) = data.saved.mail.drafts.iter_mut().find(|d| d.id == draft_id) else {
        return;
    };
    let pending = draft.pending.is_some();
    let sending = data.mail.sending.contains(&draft_id);
    let mut changed = false;
    ui.add_enabled_ui(!pending, |ui| {
        if parent.is_none() {
            let selected = targets
                .iter()
                .find(|(k, _)| Some(k) == draft.recipient.as_ref())
                .map(|(_, label)| label.as_str())
                .unwrap_or("Choose an agent instance…");
            egui::ComboBox::from_id_salt(("recipient", &draft_id))
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for (key, label) in &targets {
                        changed |= ui
                            .selectable_value(&mut draft.recipient, Some(key.clone()), label)
                            .changed();
                    }
                });
            if targets.is_empty() {
                ui.weak("No reachable agent instances have been discovered.");
            }
        } else {
            ui.label(format!(
                "Reply to {}",
                targets
                    .iter()
                    .find(|(k, _)| Some(k) == draft.recipient.as_ref())
                    .map(|(_, s)| s.as_str())
                    .unwrap_or("unavailable agent")
            ));
        }
        changed |= ui
            .add(
                egui::TextEdit::singleline(&mut draft.subject).margin(crate::console_style::FIELD_MARGIN)
                    .hint_text("Subject")
                    .desired_width(f32::INFINITY),
            )
            .changed();
        changed |= ui
            .add(
                egui::TextEdit::multiline(&mut draft.body)
                    .hint_text("Message…")
                    .desired_rows(4)
                    .desired_width(f32::INFINITY),
            )
            .changed();
    });
    if changed {
        draft.accepted = None;
        draft.error = None;
        actions.push(Action::Mail(MailAction::Pin(pane.clone())));
    }
    if let Some(receipt) = &draft.last_receipt {
        egui::CollapsingHeader::new("Your last accepted message")
            .default_open(false)
            .show(ui, |ui| {
                let target = targets
                    .iter()
                    .find(|(k, _)| receipt["to"]["id"] == k.id)
                    .map(|(_, s)| s.as_str())
                    .unwrap_or("original recipient");
                ui.weak(format!("To: {target}"));
                ui.label(receipt["subject"].as_str().unwrap_or(""));
                ui.add(
                    egui::Label::new(receipt["body"].as_str().unwrap_or(""))
                        .wrap()
                        .selectable(true),
                );
            });
    }
    if draft.subject.len() > 256 || draft.body.len() > 32768 {
        ui.colored_label(
            egui::Color32::YELLOW,
            "Messages allow 256 subject bytes and 32 KiB of body text.",
        );
    }
    if let Some(id) = &draft.accepted {
        ui.weak(format!(
            "{} · {} · replies are optional",
            if draft
                .last_receipt
                .as_ref()
                .is_some_and(|v| v["delivery"]["status"] == "queued")
            {
                "Saved on this machine; awaiting destination"
            } else {
                "Accepted into mailbox"
            },
            &id[..id.len().min(12)]
        ));
    }
    if let Some(error) = &draft.error {
        ui.colored_label(egui::Color32::YELLOW, error);
    }
    if pending {
        ui.weak(if sending {
            "Checking delivery…"
        } else {
            "Delivery remains unconfirmed. The saved message is unchanged."
        });
        if ui
            .add_enabled(!sending, egui::Button::new("Retry same message"))
            .clicked()
        {
            actions.push(Action::Mail(MailAction::Retry(draft_id)));
        }
    } else {
        let valid = targets
            .iter()
            .any(|(k, _)| Some(k) == draft.recipient.as_ref())
            && !draft.subject.trim().is_empty()
            && !draft.body.trim().is_empty()
            && draft.subject.len() <= 256
            && draft.body.len() <= 32768;
        let shortcut = ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
        if ui
            .add_enabled(valid, egui::Button::new("Send message"))
            .clicked()
            || (valid && shortcut)
        {
            actions.push(Action::Mail(MailAction::Send(draft_id)));
        }
    }
}

fn mail_receipt(data: &Data, key: &ThreadKey, message: &Value) -> Option<String> {
    let run = message["activation_input"]["run_id"]
        .as_str()
        .or_else(|| message["presented_in"].as_str());
    if run.is_some() {
        // A recorded presentation is the settled case and needs no line;
        // only the unconfirmed input remains worth saying.
        return (!message["activation_input"]["seq"].is_u64())
            .then(|| "Input unconfirmed".to_owned());
    }
    if message["delivery"]["status"] == "queued" {
        return Some("Saved in outbox".into());
    }
    if message["delivery"] != "queued" && message["delivery"]["status"] != "accepted" {
        return None;
    }
    let destination = crate::conversation::destination(data, &key.peer);
    let active = (!data.errors.contains_key(&key.peer) && data.agents.error(key).is_none())
        .then(|| {
            data.agents
                .history(key)?
                .iter()
                .rev()
                .find(|run| !crate::model::terminal(run))
        })
        .flatten();
    let waiting = if active.is_some() {
        " · after the current activation"
    } else {
        ""
    };
    Some(format!(
        "Accepted by {} mailbox · queued{waiting}",
        destination.label
    ))
}

fn operator_inbox(ui: &mut egui::Ui, data: &mut Data, key: &ThreadKey, actions: &mut Vec<Action>) {
    ui.weak("Operator view · All incoming mail to this resident");
    let Some(inbox) = data.mail.operator_inboxes.get(key) else {
        ui.weak("Loading resident inbox…");
        return;
    };
    if let Some(error) = &inbox.error {
        ui.label(error);
    }
    ui.horizontal(|ui| {
        if ui
            .add_enabled(inbox.pending.is_none(), egui::Button::new("Refresh"))
            .clicked()
        {
            actions.push(Action::Mail(MailAction::OperatorInbox(
                key.clone(),
                inbox.after,
            )));
        }
        if let Some(&previous) = inbox.past.last()
            && ui
                .add_enabled(inbox.pending.is_none(), egui::Button::new("Previous page"))
                .clicked()
        {
            actions.push(Action::Mail(MailAction::OperatorInbox(
                key.clone(),
                previous,
            )));
        }
        if let Some(next) = inbox.page["next_after"]
            .as_u64()
            .filter(|next| *next > inbox.after)
            && ui
                .add_enabled(inbox.pending.is_none(), egui::Button::new("Next page"))
                .clicked()
        {
            actions.push(Action::Mail(MailAction::OperatorInbox(key.clone(), next)));
        }
    });
    let owner = crate::conversation::destination(data, &key.peer);
    let messages = inbox.page["messages"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let names = messages
        .iter()
        .map(|message| {
            let from = &message["sender"];
            if knowledge_wake(message) {
                "Boxen knowledge service · system notice".into()
            } else if from["type"] == "client" {
                let machine = from["machine"]
                    .as_str()
                    .and_then(|id| data.saved.destinations.iter().find(|dest| dest.key == id))
                    .map(|dest| dest.label.as_str());
                match (human_sender(message), machine) {
                    (true, Some(machine)) => format!("Operator · {machine}"),
                    (true, None) => "Operator".into(),
                    (false, Some(machine)) => format!("Client · {machine}"),
                    (false, None) => "Client".into(),
                }
            } else if let Some(id) = from["id"].as_str() {
                agent_name(
                    data,
                    &ThreadKey {
                        peer: key.peer.clone(),
                        id: id.into(),
                    },
                )
            } else {
                from["type"].as_str().unwrap_or("Sender").into()
            }
        })
        .collect::<Vec<_>>();
    let receipts: Vec<_> = messages
        .iter()
        .map(|message| mail_receipt(data, key, message))
        .collect();
    egui::ScrollArea::vertical()
        .id_salt(("operator-inbox", key, inbox.after))
        .show(ui, |ui| {
            if messages.is_empty() {
                ui.weak(if inbox.pending.is_some() {
                    "Loading resident inbox…"
                } else {
                    "No messages on this page"
                });
            }
            for ((message, name), receipt) in messages.iter().zip(names).zip(receipts) {
                ui.weak(name);
                if let Some(subject) = message["subject"].as_str() {
                    ui.strong(subject);
                }
                if let Some(body) = message["body"].as_str() {
                    ui.add(egui::Label::new(body).wrap().selectable(true));
                }
                if let Some(receipt) = receipt {
                    ui.weak(receipt);
                }
                let mut files = crate::attachments::FileRef::parse(&message["attachments"]);
                crate::conversation::chips(
                    ui,
                    &mut files,
                    &owner,
                    false,
                    &mut data.file_previews,
                    actions,
                );
                ui.separator();
            }
        });
}

/// A resident's state dot and runtime, drawn right to left at the end of
/// its pane's title bar. The state word is the dot's hover text; the Mail
/// and Activity tabs already say this is a resident.
pub fn title_status(ui: &mut egui::Ui, data: &Data, key: &ThreadKey) {
    let run = data.agents.history(key).and_then(|runs| runs.last());
    let (state, color) = match run {
        _ if data.mail.errors.contains_key(&key.peer) => {
            ("unreachable", crate::console_style::ERROR)
        }
        Some(run) if run["status"] == "waiting" => {
            ("waiting for input", crate::console_style::WARN)
        }
        Some(run) if !crate::model::terminal(run) => ("working", crate::console_style::ACCENT),
        Some(run) if matches!(run["status"].as_str(), Some("failed" | "interrupted")) => (
            run["status"].as_str().unwrap_or(""),
            crate::console_style::ERROR,
        ),
        _ => ("idle", egui::Color32::GRAY),
    };
    let runtime = run
        .and_then(|run| run["record"]["spec"]["backend"].as_str())
        .or_else(|| {
            data.agents
                .resident(key)
                .and_then(|resident| resident["backend"].as_str())
        });
    if let Some(runtime) = runtime {
        ui.label(egui::RichText::new(runtime).monospace().size(10.5).weak());
    }
    crate::console_style::dot(ui, color).on_hover_text(state);
}

/// A read-only timeline over accepted correspondence, with an ordinary mailbox composer.
pub fn chat(ui: &mut egui::Ui, data: &mut Data, key: &ThreadKey, actions: &mut Vec<Action>) {
    use crate::{
        attachments::{FileRef, Target},
        conversation as view,
    };
    let local = view::local(data);
    let scope = ui.make_persistent_id(("resident-mail-scope", key));
    let mut all = ui
        .data_mut(|memory| memory.get_temp::<bool>(scope))
        .unwrap_or(false);
    let activity = view::header(ui, data, key, |ui, data, activity| {
        if activity {
            return;
        }
        ui.add_space(10.);
        if ui
            .selectable_label(!all, if all { "○ With you" } else { "● With you" })
            .clicked()
        {
            all = false;
            data.mail.operator_inboxes.remove(key);
        }
        if ui
            .selectable_label(all, if all { "● All mail" } else { "○ All mail" })
            .on_hover_text("Operator view of the resident's whole mailbox")
            .clicked()
            && !all
        {
            all = true;
            actions.push(Action::Mail(MailAction::OperatorInbox(key.clone(), 0)));
        }
        if all {
            ui.label(
                egui::RichText::new("operator view")
                    .monospace()
                    .size(10.)
                    .weak(),
            );
        }
    });
    ui.data_mut(|memory| memory.insert_temp(scope, all));
    if !activity && all {
        operator_inbox(ui, data, key, actions);
        return;
    }
    if let Some(error) = data.mail.errors.get(&key.peer) {
        ui.label(format!("Agent machine unavailable · {error}"));
    }
    if let Some(error) = data.mail.history_errors.get(key) {
        ui.label(format!("Sent history unavailable · {error}"));
    }
    if let Some(error) = data.mail.human_inbox_errors.get(&key.peer) {
        ui.label(format!("Mailbox history unavailable · {error}"));
    }
    let draft_id = format!("chat:{}:{}", key.peer, key.id);
    if !data.saved.mail.drafts.iter().any(|d| d.id == draft_id) {
        data.saved.mail.drafts.push(Draft {
            id: draft_id.clone(),
            recipient: Some(key.clone()),
            subject: "Conversation".into(),
            ..Default::default()
        });
    }
    let mut messages: HashMap<String, (bool, Value)> = HashMap::new();
    for (k, m) in &data.mail.messages {
        if incoming_for(m, k, key) {
            messages.insert(m["id"].as_str().unwrap_or("").into(), (false, m.clone()));
        }
    }
    for (k, m) in &data.mail.outgoing {
        if k.peer == key.peer && m["to"]["type"] == "resident" && m["to"]["id"] == key.id {
            messages.insert(m["id"].as_str().unwrap_or("").into(), (true, m.clone()));
        }
    }
    for draft in &data.saved.mail.drafts {
        if draft.recipient.as_ref() == Some(key)
            && let Some(m) = &draft.last_receipt
            && m["to"]["type"] == "resident"
            && m["to"]["id"] == key.id
        {
            messages
                .entry(m["id"].as_str().unwrap_or("").into())
                .or_insert((true, m.clone()));
        }
    }
    let mut messages: Vec<_> = messages.into_iter().collect();
    messages.sort_by(|(ia, (_, a)), (ib, (_, b))| {
        a["accepted_at"]
            .as_u64()
            .cmp(&b["accepted_at"].as_u64())
            .then_with(|| ia.cmp(ib))
    });
    let latest_incoming = messages
        .iter()
        .rev()
        .find(|(_, (outgoing, _))| !outgoing)
        .map(|(id, _)| id.as_str());
    let target = Target::Mail(draft_id.clone());
    let index = data
        .saved
        .mail
        .drafts
        .iter()
        .position(|d| d.id == draft_id)
        .unwrap();
    let mut draft = std::mem::take(&mut data.saved.mail.drafts[index]);
    let pending: Vec<_> = std::iter::once(&draft)
        .chain(data.saved.mail.drafts.iter())
        .filter(|d| d.recipient.as_ref() == Some(key) && d.pending.is_some())
        .map(|d| {
            (
                d.id.clone(),
                d.error.clone(),
                data.mail.sending.contains(&d.id),
            )
        })
        .collect();
    let mut choose_reply = None;
    let mut switch = None;
    let mut message_anchor = None;
    if activity {
        ui.weak("Private execution and delivered messages");
        crate::activity::earlier(ui, data, key);
    }
    let runs = if activity {
        crate::activity::runs(data, key)
    } else {
        vec![]
    };
    let attached: Vec<_> = messages
        .iter()
        .flat_map(|(id, (_, m))| {
            FileRef::parse(&m["attachments"])
                .into_iter()
                .map(move |f| (id, f))
        })
        .collect();
    if !attached.is_empty() {
        ui.menu_button(format!("Files ({})", attached.len()), |ui| {
            egui::ScrollArea::vertical()
                .max_height(260.)
                .show(ui, |ui| {
                    for (id, file) in &attached {
                        if ui.button(&file.name).on_hover_text(file.info()).clicked() {
                            message_anchor = Some((*id).clone());
                            ui.close();
                        }
                    }
                });
        });
    }
    view::history(
        ui,
        data,
        key,
        activity,
        |ui, data| {
            let mut runs = runs.iter().peekable();
            if messages.is_empty() && runs.peek().is_none() {
                ui.weak(if activity {
                    "No retained activity yet."
                } else {
                    "No messages yet."
                });
            }
            for (id, (outgoing, m)) in &messages {
                while let Some(run) = runs.peek() {
                    if run["record"]["created_at"].as_u64() > m["accepted_at"].as_u64() {
                        break;
                    }
                    crate::activity::run(ui, data, key, runs.next().unwrap(), actions);
                }
                let mut files = FileRef::parse(&m["attachments"]);
                let owner = if *outgoing && m["accepted_on"] == data.local_key {
                    &local
                } else {
                    // Both the destination resident and the local human inbox
                    // retain originals; the mailbox projection can come from either.
                    &view::destination(
                        data,
                        if *outgoing {
                            &key.peer
                        } else {
                            m["to"]["machine"].as_str().unwrap_or(&data.local_key)
                        },
                    )
                };
                let response = ui
                    .push_id(id, |ui| {
                        // Resident mail here is one-to-one: depth, not a name,
                        // says who wrote it, and the replied-to message is the
                        // conversation itself.
                        view::message_row(
                            ui,
                            m["accepted_at"].as_u64(),
                            if *outgoing {
                                view::MessageAuthor::You
                            } else {
                                view::MessageAuthor::Agent
                            },
                            m["body"].as_str().unwrap_or(""),
                            false,
                            |ui| {
                                view::chips(
                                    ui,
                                    &mut files,
                                    owner,
                                    false,
                                    &mut data.file_previews,
                                    actions,
                                );
                                if !activity
                                    && latest_incoming == Some(id)
                                    && ui.button("Show in Activity").clicked()
                                {
                                    switch = Some(id.clone());
                                }
                                if *outgoing && let Some(receipt) = mail_receipt(data, key, m) {
                                    ui.small(receipt);
                                }
                            },
                        )
                    })
                    .inner;
                view::record(ui, &mut data.views, key, id, response.rect);
                response.context_menu(|ui| {
                    if !outgoing && ui.button("Reply").clicked() {
                        choose_reply = Some(ThreadKey {
                            peer: key.peer.clone(),
                            id: id.clone(),
                        });
                        ui.close();
                    }
                    if !activity && ui.button("Show in Activity").clicked() {
                        switch = Some(id.clone());
                        ui.close();
                    }
                });
                ui.add_space(4.);
            }
            for run in runs {
                crate::activity::run(ui, data, key, run, actions);
            }
        },
    );
    if let Some(id) = switch {
        view::switch(data, key, true, Some(id));
    }
    if let Some(id) = message_anchor {
        view::switch(data, key, activity, Some(id));
    }
    if let Some(parent) = choose_reply {
        draft.parent = Some(parent);
        actions.push(Action::Mail(MailAction::Pin(Pane::Chat(key.clone()))));
    }
    view::footer(ui, data, key, |ui, data| {
        if let Some(parent) = draft.parent.clone() {
            let title = messages
                .iter()
                .find(|(i, _)| i == &parent.id)
                .map(|(_, (_, m))| snippet(m))
                .unwrap_or_else(|| "Earlier message".into());
            ui.horizontal_wrapped(|ui| {
                if ui.button(format!("Replying to: {title}")).clicked() {
                    view::switch(data, key, activity, Some(parent.id.clone()));
                }
                if ui.button("Remove reply").clicked() {
                    draft.parent = None;
                }
            });
        }
        if !pending.is_empty() {
            ui.menu_button(format!("{} awaiting confirmation", pending.len()), |ui| {
                for (id, error, sending) in &pending {
                    ui.push_id(id, |ui| {
                        let msg = if id == &draft.id {
                            draft.pending.as_ref()
                        } else {
                            data.saved
                                .mail
                                .drafts
                                .iter()
                                .find(|d| d.id == *id)
                                .and_then(|d| d.pending.as_ref())
                        };
                        if let Some(msg) = msg {
                            let body = msg.request["message"]["body"].as_str().unwrap_or("");
                            let brief: String = body.chars().take(80).collect();
                            ui.label(if brief.is_empty() {
                                "Message with files".into()
                            } else {
                                brief
                            });
                        }
                        if *sending {
                            ui.weak("Checking acceptance…");
                        } else {
                            if let Some(error) = error {
                                ui.label(error);
                            }
                            if ui.button("Retry same message").clicked() {
                                actions.push(Action::Mail(MailAction::Retry(id.clone())));
                            }
                        }
                        ui.separator();
                    });
                }
            });
        }
        let blocked = draft.pending.is_some() || data.local_key.is_empty();
        let result = view::composer(
            ui,
            data,
            view::Composer {
                text: &mut draft.body,
                files: &mut draft.files,
                target,
                send_detail: None,
                limit: 32 * 1024,
                blocked,
            },
            actions,
        );
        if result.changed {
            actions.push(Action::Mail(MailAction::Pin(Pane::Chat(key.clone()))));
        }
        data.saved.mail.drafts[index] = draft;
        if result.send {
            actions.push(Action::Mail(MailAction::Send(draft_id)));
        }
    });
}
fn snippet(m: &Value) -> String {
    let text = m["body"]
        .as_str()
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("");
    if text.is_empty() {
        return m["attachments"][0]["name"]
            .as_str()
            .unwrap_or("Earlier message")
            .chars()
            .take(65)
            .collect();
    }
    let mut out: String = text.chars().take(65).collect();
    if out.len() < text.len() {
        out.push('…');
    }
    out
}
// Stable machine clients represent the human desktop on each network member.
// Arbitrary client IDs (including automation senders) remain separate identities.
fn knowledge_wake(message: &Value) -> bool {
    let sender = &message["sender"];
    let fields = (sender["machine"].as_str(), message["id"].as_str());
    sender["type"] == "client"
        && matches!(fields, (Some(machine), Some(id))
            if message["source"] == format!("knowledge:{machine}:{id}"))
}

fn human_sender(message: &Value) -> bool {
    if knowledge_wake(message) {
        return false;
    }
    let sender = &message["sender"];
    sender["type"] == "client"
        && sender["machine"]
            .as_str()
            .is_some_and(|machine| sender["id"] == machine)
}
fn incoming_for(message: &Value, stored: &ThreadKey, agent: &ThreadKey) -> bool {
    message["sender"]["type"] == "resident"
        && message["sender"]["id"] == agent.id
        && message["network"]["source_machine"]
            .as_str()
            .unwrap_or(&stored.peer)
            == agent.peer
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn knowledge_wakes_are_separate_from_operator_correspondence() {
        let operator = json!({
            "id":"message","sender":{"type":"client","machine":"machine","id":"machine"},
            "source":"client:machine:machine:message","body":"knowledge:machine:message"
        });
        assert!(human_sender(&operator));
        let mut wake = operator.clone();
        wake["source"] = json!("knowledge:machine:message");
        assert!(knowledge_wake(&wake));
        assert!(!human_sender(&wake));
        wake["sender"]["id"] = json!("system-client");
        assert!(knowledge_wake(&wake));
        assert!(!human_sender(&wake));
    }
    #[test]
    #[ignore = "scripts/desktop-smoke.py supplies private paired daemons"]
    fn real_daemon_boundary_human_history() {
        let home = std::path::PathBuf::from(std::env::var_os("BOXEN_GUI_TEST_HOME").unwrap());
        let client = Client::new(std::env::var("BOXEN_GUI_TEST_URL").unwrap(), &home).unwrap();
        let dest: Destination =
            serde_json::from_str(&std::env::var("BOXEN_GUI_TEST_DEST").unwrap()).unwrap();
        let id = std::env::var("BOXEN_GUI_TEST_HISTORY_AGENT").unwrap();
        let mail_id = std::env::var("BOXEN_GUI_TEST_HISTORY_MAIL").unwrap();
        let client_id = client.status().unwrap()["identity"]
            .as_str()
            .unwrap()
            .to_owned();
        let operator = client
            .operation(&dest, json!({"op":"resident_inbox","id":id,"after":0}))
            .unwrap();
        let all_mail = operator["messages"].as_array().unwrap();
        assert!(
            all_mail
                .iter()
                .any(|message| message["body"] == "AUTOMATION_NOT_HUMAN")
        );
        let all_mail_record = all_mail
            .iter()
            .find(|message| message["id"] == mail_id)
            .unwrap();
        assert!(all_mail_record["activation_input"]["seq"].is_u64());
        for _ in 0..2 {
            // A fresh viewer starts at original journals again after restart.
            let bus = crate::client::Bus::new(egui::Context::default());
            let stop = Arc::new(AtomicBool::new(false));
            client.mail_poll(
                dest.clone(),
                client_id.clone(),
                bus.publisher(),
                stop.clone(),
                Arc::new(Mutex::new(HashSet::from([ThreadKey {
                    peer: dest.key.clone(),
                    id: id.clone(),
                }]))),
            );
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            let (mut sent, mut received) = (false, false);
            while !(sent && received) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "Historical human correspondence deadline"
                );
                match bus.rx.recv_timeout(Duration::from_secs(12)).unwrap() {
                    Update::Mail(MailUpdate::Outgoing {
                        messages, error, ..
                    }) => {
                        assert!(error.is_none());
                        assert!(!messages.iter().any(|m| m["body"] == "AUTOMATION_NOT_HUMAN"));
                        sent |= messages.iter().any(|m| {
                            m["id"] == mail_id
                                && m["sender"]["machine"] == dest.key
                                && m["sender"]["id"] == dest.key
                                && m["activation_input"] == all_mail_record["activation_input"]
                        });
                    }
                    Update::Mail(MailUpdate::HumanInbox { inbox, .. }) => {
                        let page = inbox.unwrap();
                        received |= page["messages"].as_array().unwrap().iter().any(|m| {
                            m["sender"]["id"] == id
                                && m["in_reply_to"] == mail_id
                                && m["body"] == "DELIVERED_EXPLICIT_REPLY"
                        });
                    }
                    _ => {}
                }
            }
            stop.store(true, Ordering::Relaxed);
        }
    }
    #[test]
    #[ignore = "scripts/desktop-smoke.py supplies private paired daemons"]
    fn real_daemon_boundary_correspondence() {
        let home = std::path::PathBuf::from(std::env::var_os("BOXEN_GUI_TEST_HOME").unwrap());
        let client = Client::new(std::env::var("BOXEN_GUI_TEST_URL").unwrap(), &home).unwrap();
        let dest: Destination =
            serde_json::from_str(&std::env::var("BOXEN_GUI_TEST_DEST").unwrap()).unwrap();
        let client_id = client.status().unwrap()["identity"]
            .as_str()
            .unwrap()
            .to_owned();
        let local = Destination {
            key: client_id.clone(),
            label: "This machine".into(),
            address: String::new(),
        };
        let resident = crate::new_id();
        client.operation(&dest,json!({"op":"resident_create","spec":{"id":resident,"name":"Correspondence test instance","cwd":home,"auto_activate":false}})).unwrap();
        let pending = PendingMail {
            destination: local.clone(),
            request: json!({"op":"mailbox_send","client_id":client_id,"message":{"id":crate::new_id(),"to":{"type":"resident","id":resident},"subject":"Desktop message","body":"REPLY client message"}}),
        };
        let discovery_deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            match client.operation(&local, pending.request.clone()) {
                Ok(_) => break,
                Err(error) => {
                    assert!(error.contains("422"), "{error}");
                    assert!(
                        std::time::Instant::now() < discovery_deadline,
                        "Network directory discovery deadline"
                    );
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        let bus = crate::client::Bus::new(egui::Context::default());
        let roundtrip: PendingMail =
            serde_json::from_slice(&serde_json::to_vec(&pending).unwrap()).unwrap();
        client.mail_submit(roundtrip.clone(), "draft".into(), bus.publisher(), false);
        let first = match bus.rx.recv_timeout(Duration::from_secs(12)).unwrap() {
            Update::Mail(MailUpdate::Sent { result: Ok(v), .. }) => v,
            _ => panic!("send missing"),
        };
        client.mail_submit(roundtrip.clone(), "draft".into(), bus.publisher(), false);
        let retry = match bus.rx.recv_timeout(Duration::from_secs(12)).unwrap() {
            Update::Mail(MailUpdate::Sent { result: Ok(v), .. }) => v,
            _ => panic!("retry missing"),
        };
        assert_eq!(first["id"], retry["id"]);
        assert_eq!(first["sender"], retry["sender"]);
        client.mail_submit(roundtrip.clone(), "draft".into(), bus.publisher(), true);
        match bus.rx.recv_timeout(Duration::from_secs(12)).unwrap() {
            Update::Mail(MailUpdate::Sent { result: Ok(v), .. }) => {
                assert_eq!(v["id"], first["id"])
            }
            _ => panic!("reconciliation missing"),
        };
        let delivery_deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let page = client
                .operation(&dest, json!({"op":"resident_inbox","id":resident}))
                .unwrap();
            if page["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["id"] == first["id"])
            {
                assert_eq!(
                    page["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|m| m["id"] == first["id"])
                        .count(),
                    1,
                    "Network retry duplicated mail"
                );
                break;
            }
            assert!(std::time::Instant::now() < delivery_deadline);
            std::thread::sleep(Duration::from_millis(100));
        }

        let activation = client
            .operation(
                &dest,
                json!({"op":"resident_activate","id":resident,"activation_id":crate::new_id()}),
            )
            .unwrap();
        let run = activation["record"]["spec"]["id"].as_str().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let v = client
                .operation(&dest, json!({"op":"get","id":run}))
                .unwrap();
            if crate::model::terminal(&v) {
                assert_eq!(v["status"], "completed");
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(50));
        }

        assert!(
            client
                .operation(&dest, json!({"op":"resident_list"}))
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == resident)
        );
        let stop = Arc::new(AtomicBool::new(false));
        client.mail_poll(
            local.clone(),
            client_id.clone(),
            bus.publisher(),
            stop.clone(),
            Default::default(),
        );
        let inbox_deadline = std::time::Instant::now() + Duration::from_secs(15);
        let incoming = loop {
            assert!(
                std::time::Instant::now() < inbox_deadline,
                "incoming reply deadline"
            );
            if let Update::Mail(MailUpdate::Page {
                residents: Ok(residents),
                inbox: Ok(v),
                ..
            }) = bus.rx.recv_timeout(Duration::from_secs(12)).unwrap()
            {
                let _ = residents;
                if let Some(m) = v["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|m| m["in_reply_to"] == first["id"])
                {
                    break m.clone();
                }
            }
        };
        stop.store(true, Ordering::Relaxed);
        let watching = Arc::new(Mutex::new(HashSet::from([ThreadKey {
            peer: dest.key.clone(),
            id: resident.clone(),
        }])));
        let sent_stop = Arc::new(AtomicBool::new(false));
        client.mail_poll(
            dest.clone(),
            client_id.clone(),
            bus.publisher(),
            sent_stop.clone(),
            watching,
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "Sent history deadline"
            );
            if let Update::Mail(MailUpdate::Outgoing {
                messages, error, ..
            }) = bus.rx.recv_timeout(Duration::from_secs(12)).unwrap()
            {
                assert!(error.is_none(), "{error:?}");
                if messages
                    .iter()
                    .any(|m| m["id"] == first["id"] && m["body"] == "REPLY client message")
                {
                    break;
                }
            }
        }
        sent_stop.store(true, Ordering::Relaxed);
        assert_eq!(incoming["body"], "DELIVERED_EXPLICIT_REPLY");
        assert_eq!(incoming["sender"]["id"], resident);
        let silent = PendingMail {
            destination: dest.clone(),
            request: json!({"op":"mailbox_send","client_id":client_id,"message":{"id":crate::new_id(),"to":incoming["reply_to"],"in_reply_to":incoming["id"],"subject":"Re: Desktop message","body":"SILENT no reply required"}}),
        };
        let accepted = client.operation(&dest, silent.request).unwrap();
        assert_eq!(accepted["in_reply_to"], incoming["id"]);
        let activation = client
            .operation(
                &dest,
                json!({"op":"resident_activate","id":resident,"activation_id":crate::new_id()}),
            )
            .unwrap();
        let run = activation["record"]["spec"]["id"].as_str().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let v = client
                .operation(&dest, json!({"op":"get","id":run}))
                .unwrap();
            if crate::model::terminal(&v) {
                assert_eq!(v["status"], "completed");
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(50));
        }
        let page = client
            .operation(&local, json!({"op":"client_inbox","client_id":client_id}))
            .unwrap();
        assert_eq!(
            page["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["sender"]["id"] == resident)
                .count(),
            1,
            "private narration was delivered as mail"
        );
        println!(
            "Desktop correspondence: remote resident discovery, exact-ID send/retry, explicit reply, reply provenance, paginated inbox and no-reply completion passed"
        );
    }
}
