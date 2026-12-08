//! A transient group mailbox. The elected coordinator orders room activity;
//! the ordinary mailbox journal owns accepted resident deliveries.
use crate::{
    Result,
    jobs::Jobs,
    logging::{self, Context, Level, Target},
    mailbox::{Address, Message, Route, Send},
    state::State,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::SystemTime,
};

pub const WELCOME: &str =
    "The campfire is a temporary space for sharing. There are no expectations here.";
const INVITATION: &str = "A Boxen campfire has started. It is a temporary space for sharing, and there are no expectations here. A resident can join for a finite stay by calling boxen_campfire with action join and duration_seconds greater than zero. Joining is optional.";
const SCENE: &str = "A low fire burns in a ring of dark stones. Amber sparks rise into the indigo clearing, and thin seams of blue light trace the edges of the seats. The seats face inward around the fire.";
const SECTORS: [&str; 8] = [
    "far side",
    "far right",
    "right side",
    "near right",
    "near side",
    "near left",
    "left side",
    "far left",
];
const PAGE_BYTES: usize = 96 * 1024;
const GUEST_STAY_SECONDS: f64 = 3600.;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    machine: String,
    resident: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    guest_thread: Option<String>,
}

#[derive(Serialize)]
struct Seat {
    identity: Identity,
    name: String,
    expires_at_ms: u64,
    position: usize,
    #[serde(skip)]
    owner: Option<String>,
}

impl Seat {
    fn location(&self) -> String {
        let side = SECTORS[self.position % SECTORS.len()];
        if self.position < SECTORS.len() {
            format!("on the {side} of the fire, in the inner ring")
        } else {
            format!(
                "on the {side} of the fire, in ring {}",
                self.position / SECTORS.len() + 1
            )
        }
    }
}

#[derive(Serialize)]
struct Post {
    id: String,
    author: Option<Identity>,
    name: String,
    body: String,
    at_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    arrival: Option<Identity>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Recipient {
    owner: String,
    id: String,
}

struct Delivery {
    room_id: String,
    machine: String,
    recipient: Recipient,
    id: String,
    sender: Address,
    subject: String,
    body: Arc<str>,
    attempts: u32,
    next_attempt_ms: u64,
}

struct Room {
    id: String,
    seats: Vec<Seat>,
    posts: Vec<Post>,
}

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

struct SettingCache {
    stamp: Option<FileStamp>,
    voters: Option<Vec<String>>,
}

#[derive(Default)]
struct Inner {
    room: Option<Room>,
    pending: VecDeque<Delivery>,
    setting: Option<SettingCache>,
}

#[derive(Default)]
pub struct Campfire(Mutex<Inner>);

fn electorate(state: &State) -> Result<Vec<String>> {
    state.require_trust(state.public_key())?;
    Ok(crate::network::members(state)?
        .into_iter()
        .filter(|peer| !peer.removed)
        .map(|peer| peer.key)
        .collect())
}

fn peer(state: &State, machine: &str, request: Value) -> Result<Value> {
    state.require_trust(machine)?;
    let address = state
        .peer_address(machine)?
        .ok_or("Campfire node has no known endpoint")?;
    crate::protocol::request(state, &address, machine, request)
}

fn invitation_recipients(jobs: &Jobs) -> Vec<Recipient> {
    let residents = jobs.residents.all();
    let total = residents.len();
    let recipients: Vec<_> = residents
        .into_iter()
        .filter(|resident| resident.definition.is_none())
        .map(|resident| Recipient {
            id: resident.id,
            owner: resident.owner,
        })
        .collect();
    logging::record(
        Level::Debug,
        Target::State,
        "campfire.invitation_audience",
        Context::default(),
        || json!({"eligible":recipients.len(),"definition_instances":total - recipients.len()}),
        || Value::Null,
    );
    recipients
}

/// This check uses current authenticated membership and the host's live invitation eligibility.
pub fn witness(jobs: &Jobs, coordinator: &str, expected: &Value) -> Result<Value> {
    let state = jobs.network_state()?;
    let voters = electorate(&state)?;
    if voters.first().map(String::as_str) != Some(coordinator) || json!(voters) != *expected {
        return Err("Campfire is unavailable while Boxen nodes disagree about membership".into());
    }
    Ok(json!(invitation_recipients(jobs)))
}

fn audience(jobs: &Jobs, state: &State, voters: &[String]) -> Result<Vec<(String, Recipient)>> {
    let mut recipients: Vec<_> = invitation_recipients(jobs)
        .into_iter()
        .map(|r| (state.public_key().to_owned(), r))
        .collect();
    let request = json!({"op":"campfire_witness","members":voters});
    // Wait for the slowest witness once, using the existing bounded network roster.
    let remotes = std::thread::scope(|scope| {
        let checks: Vec<_> = voters
            .iter()
            .filter(|machine| *machine != state.public_key())
            .map(|machine| {
                let request = &request;
                scope.spawn(move || {
                    peer(state, machine, request.clone())
                        .and_then(|reply| Ok(serde_json::from_value::<Vec<Recipient>>(reply)?))
                        .map(|rows| (machine, rows))
                })
            })
            .collect();
        checks
            .into_iter()
            .map(|check| check.join().expect("campfire witness thread"))
            .collect::<Result<Vec<_>>>()
    })?;
    for (machine, rows) in remotes {
        for recipient in rows {
            crate::state::key(&recipient.owner)?;
            crate::jobs::valid_id(&recipient.id)?;
            recipients.push((machine.clone(), recipient));
        }
    }
    Ok(recipients)
}

pub fn operator(jobs: &Jobs, actor: &str, args: &Value) -> Result<Value> {
    let state = jobs.network_state()?;
    let name = crate::network::member(&state, actor)?.label;
    route(
        jobs,
        &state,
        Identity {
            machine: actor.into(),
            resident: None,
            guest_thread: None,
        },
        name,
        None,
        args,
    )
}

pub fn resident(jobs: &Jobs, resident: &crate::residents::Resident, args: &Value) -> Result<Value> {
    if args["action"] == "set_enabled" {
        return Err("Campfire mode is controlled by a Boxen operator".into());
    }
    let state = jobs.network_state()?;
    route(
        jobs,
        &state,
        Identity {
            machine: state.public_key().into(),
            resident: Some(resident.id.clone()),
            guest_thread: None,
        },
        resident.name.clone(),
        Some(resident.owner.clone()),
        args,
    )
}

pub(crate) fn guest(jobs: &Jobs, run: &crate::jobs::Run, args: &Value) -> Result<Value> {
    let thread = run.snapshot().record.spec.thread_id;
    if jobs.is_resident_thread(&thread) {
        return Err("Resident seats use the resident identity".into());
    }
    let state = jobs.network_state()?;
    let outcome = route(
        jobs,
        &state,
        Identity {
            machine: state.public_key().into(),
            resident: None,
            guest_thread: Some(thread),
        },
        "Guest thread".into(),
        None,
        args,
    );
    run.diagnostic(
        Level::Info,
        "campfire.guest_action",
        || json!({"action":args["action"],"accepted":outcome.is_ok()}),
        || Value::Null,
    );
    outcome
}

fn route(
    jobs: &Jobs,
    state: &State,
    identity: Identity,
    name: String,
    owner: Option<String>,
    args: &Value,
) -> Result<Value> {
    let voters = electorate(state)?;
    let coordinator = voters
        .first()
        .ok_or("Campfire coordinator is unavailable")?;
    if coordinator == state.public_key() {
        return local(jobs, state, &voters, identity, name, owner, args);
    }
    if identity.machine != state.public_key() {
        return Err("Campfire requests enter through the participant's own daemon".into());
    }
    peer(
        state,
        coordinator,
        json!({
            "op":if identity.guest_thread.is_some() { "campfire_guest_forward" } else { "campfire_forward" }, "resident":identity.resident, "guest_thread":identity.guest_thread, "name":name, "owner":owner, "args":args,
        }),
    )
}

pub fn forwarded(jobs: &Jobs, remote: &str, request: &Value) -> Result<Value> {
    let state = jobs.network_state()?;
    let voters = electorate(&state)?;
    let member = crate::network::member(&state, remote)?;
    let resident = request["resident"].as_str().map(str::to_owned);
    let guest_thread = request["guest_thread"].as_str().map(str::to_owned);
    if (request["op"] == "campfire_guest_forward") != guest_thread.is_some() {
        return Err("Campfire guest forwarding requires a guest thread identity".into());
    }
    if let Some(id) = &guest_thread {
        crate::jobs::valid_id(id)?;
        if resident.is_some() {
            return Err("A guest thread seat has no resident identity".into());
        }
    }
    let name = if let Some(id) = &resident {
        crate::jobs::valid_id(id)?;
        request["name"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512)
            .ok_or("Campfire resident name is invalid")?
            .into()
    } else if guest_thread.is_some() {
        "Guest thread".into()
    } else {
        member.label
    };
    let owner = if resident.is_some() {
        let owner = request["owner"]
            .as_str()
            .ok_or("Campfire resident has no owner")?;
        crate::state::key(owner)?;
        Some(owner.to_owned())
    } else {
        None
    };
    let args = &request["args"];
    if resident.is_some() && args["action"] == "set_enabled" {
        return Err("Campfire mode is controlled by a Boxen operator".into());
    }
    local(
        jobs,
        &state,
        &voters,
        Identity {
            machine: remote.into(),
            resident,
            guest_thread,
        },
        name,
        owner,
        args,
    )
}

fn setting(inner: &mut Inner, state: &State, voters: &[String]) -> Result<bool> {
    let path = state.directory().join("campfire.json");
    let stamp = match std::fs::metadata(&path) {
        Ok(meta) => Some(FileStamp {
            modified: meta.modified().ok(),
            len: meta.len(),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(cached) = &inner.setting
        && cached.stamp == stamp
    {
        return Ok(cached.voters.as_deref() == Some(voters));
    }
    let saved = match stamp {
        None => None,
        Some(_) => match std::fs::read(&path) {
            Ok(bytes) => Some(serde_json::from_slice::<Vec<String>>(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        },
    };
    let enabled = saved.as_deref() == Some(voters);
    inner.setting = Some(SettingCache {
        stamp: saved.as_ref().and(stamp),
        voters: saved,
    });
    Ok(enabled)
}

fn drop_stale_pending(inner: &mut Inner, reason: &str) {
    let active = inner.room.as_ref().map(|room| room.id.as_str());
    let before = inner.pending.len();
    inner
        .pending
        .retain(|delivery| active == Some(delivery.room_id.as_str()));
    let dropped = before - inner.pending.len();
    if dropped > 0 {
        logging::record(
            Level::Info,
            Target::State,
            "campfire.deliveries_dropped",
            Context::default(),
            || json!({"dropped":dropped,"reason":reason}),
            || Value::Null,
        );
    }
}

fn prune(inner: &mut Inner, now: u64) {
    if let Some(room) = &mut inner.room {
        room.seats.retain(|seat| seat.expires_at_ms > now);
        if !room
            .seats
            .iter()
            .any(|seat| seat.identity.guest_thread.is_none())
        {
            logging::record(
                Level::Info,
                Target::State,
                "campfire.ended",
                Context::default(),
                || json!({"room":room.id}),
                || Value::Null,
            );
            inner.room = None;
            drop_stale_pending(inner, "room_ended");
        }
    }
}

fn local(
    jobs: &Jobs,
    state: &State,
    voters: &[String],
    identity: Identity,
    name: String,
    owner: Option<String>,
    args: &Value,
) -> Result<Value> {
    if voters.first().map(String::as_str) != Some(state.public_key()) {
        return Err("Campfire authority is unavailable on this node".into());
    }
    let path = state.directory().join("campfire.json");
    let action = args["action"].as_str().unwrap_or("status");
    let mut inner = jobs.campfire.0.lock().unwrap();
    let enabled = setting(&mut inner, state, voters)?;
    if action == "set_enabled" {
        if identity.guest_thread.is_some() {
            return Err("Campfire mode is controlled by a Boxen operator".into());
        }
        let enabled = args["enabled"]
            .as_bool()
            .ok_or("Campfire enabled is a boolean")?;
        let saved = if enabled { voters.to_vec() } else { Vec::new() };
        crate::state::replace_file(&path, &serde_json::to_vec(&saved)?)?;
        let stamp = std::fs::metadata(&path).ok().map(|meta| FileStamp {
            modified: meta.modified().ok(),
            len: meta.len(),
        });
        inner.setting = Some(SettingCache {
            stamp,
            voters: Some(saved),
        });
        if !enabled {
            inner.room = None;
            drop_stale_pending(&mut inner, "disabled");
        }
        logging::record(
            Level::Info,
            Target::State,
            "campfire.setting_changed",
            Context::peer(&identity.machine),
            || json!({"enabled":enabled}),
            || Value::Null,
        );
        return Ok(view(&inner, &identity, enabled, args));
    }
    if !enabled {
        inner.room = None;
        drop_stale_pending(&mut inner, "disabled");
        return if action == "status" || (action == "join" && identity.guest_thread.is_some()) {
            Ok(view(&inner, &identity, false, args))
        } else {
            Err("Campfire mode is disabled for this Boxen network".into())
        };
    }
    let mut now = crate::jobs::now();
    prune(&mut inner, now);
    let mut arrival_description = None;
    match action {
        "status" => {}
        "join" => {
            if identity.guest_thread.is_some() && inner.room.is_none() {
                return Ok(view(&inner, &identity, true, args));
            }
            let seconds = args["duration_seconds"]
                .as_f64()
                .filter(|s| s.is_finite() && *s > 0.)
                .ok_or("A campfire stay has a positive, finite duration_seconds")?;
            if identity.guest_thread.is_some() && seconds > GUEST_STAY_SECONDS {
                return Err("A guest thread can join for up to one hour at a time".into());
            }
            let millis = (seconds * 1000.).ceil();
            if millis >= u64::MAX as f64 {
                return Err("Campfire duration cannot be represented as a finite timestamp".into());
            }
            if inner.room.is_none() {
                drop(inner);
                let audience = audience(jobs, state, voters)?;
                inner = jobs.campfire.0.lock().unwrap();
                if electorate(state)? != voters || !setting(&mut inner, state, voters)? {
                    return Err("Campfire is unavailable after a network or setting change".into());
                }
                now = crate::jobs::now();
                prune(&mut inner, now);
                now.checked_add(millis as u64)
                    .ok_or("Campfire duration cannot be represented as a finite timestamp")?;
                if inner.room.is_none() {
                    let id = crate::state::random_hex()?;
                    let sender = Address::Client {
                        machine: state.public_key().into(),
                        id: state.public_key().into(),
                    };
                    let invitation: Arc<str> = INVITATION.into();
                    for (machine, recipient) in audience {
                        inner.pending.push_back(delivery(
                            machine,
                            recipient,
                            (&id, "invitation"),
                            &sender,
                            "A campfire has started",
                            invitation.clone(),
                        )?);
                    }
                    logging::record(
                        Level::Info,
                        Target::State,
                        "campfire.started",
                        Context::peer(&identity.machine),
                        || json!({"room":id,"pending":inner.pending.len()}),
                        || Value::Null,
                    );
                    inner.room = Some(Room {
                        id,
                        seats: Vec::new(),
                        posts: Vec::new(),
                    });
                    jobs.notify();
                }
            }
            let room = inner.room.as_mut().unwrap();
            let expires_at_ms = now
                .checked_add(millis as u64)
                .ok_or("Campfire duration cannot be represented as a finite timestamp")?;
            let mut arrivals = Vec::new();
            if let Some(seat) = room.seats.iter_mut().find(|seat| seat.identity == identity) {
                seat.expires_at_ms = expires_at_ms;
                let position = seat.position;
                arrival_description = Some(describe_seat(
                    room.seats.iter().find(|s| s.position == position).unwrap(),
                    &room.seats,
                ));
            } else {
                let position = (0..)
                    .find(|position| !room.seats.iter().any(|seat| seat.position == *position))
                    .unwrap();
                let seat = Seat {
                    identity: identity.clone(),
                    name,
                    expires_at_ms,
                    position,
                    owner,
                };
                let kind = if identity.resident.is_some() {
                    "a resident"
                } else if identity.guest_thread.is_some() {
                    "an anonymous guest"
                } else {
                    "a human visitor"
                };
                let announcement = format!(
                    "{} ({kind}) has joined the campfire and settled {}.",
                    seat.name,
                    seat.location()
                );
                arrival_description = Some(describe_seat(&seat, &room.seats));
                let id = crate::state::random_hex()?;
                let sender = Address::Client {
                    machine: state.public_key().into(),
                    id: state.public_key().into(),
                };
                arrivals = fanout(
                    &room.seats,
                    (&room.id, &id),
                    &sender,
                    "Campfire arrival",
                    &announcement,
                )?;
                room.posts.push(Post {
                    id,
                    author: None,
                    name: "Campfire".into(),
                    body: announcement,
                    at_ms: now,
                    arrival: Some(identity.clone()),
                });
                room.seats.push(seat);
            }
            logging::record(
                Level::Info,
                Target::State,
                "campfire.joined",
                Context::peer(&identity.machine),
                || json!({"room":room.id,"resident":identity.resident,"guest_thread":identity.guest_thread,"expires_at_ms":expires_at_ms}),
                || Value::Null,
            );
            if !arrivals.is_empty() {
                inner.pending.extend(arrivals);
                jobs.notify();
            }
        }
        "leave" | "send" => {
            let room = inner.room.as_mut().ok_or("There is no active campfire")?;
            if args["room_id"] != room.id {
                return Err("The campfire has changed since this request was prepared".into());
            }
            if action == "leave" {
                room.seats.retain(|seat| seat.identity != identity);
                logging::record(
                    Level::Info,
                    Target::State,
                    "campfire.left",
                    Context::peer(&identity.machine),
                    || json!({"room":room.id,"resident":identity.resident,"guest_thread":identity.guest_thread}),
                    || Value::Null,
                );
                prune(&mut inner, now);
            } else {
                let id = args["id"]
                    .as_str()
                    .ok_or("Campfire send has a message id")?;
                crate::jobs::valid_id(id)?;
                let body = args["body"]
                    .as_str()
                    .ok_or("Campfire send has a text body")?;
                if let Some(prior) = room.posts.iter().find(|post| post.id == id) {
                    if prior.author.as_ref() != Some(&identity) || prior.body != body {
                        return Err("Campfire message id already identifies different input".into());
                    }
                    return Ok(view(&inner, &identity, true, args));
                }
                if !room.seats.iter().any(|seat| seat.identity == identity) {
                    return Err("Campfire messages are accepted from current participants".into());
                }
                // The existing resident mailbox's text transport has a 32 KiB ceiling.
                if body.len() > 32 * 1024 {
                    return Err("The Boxen mailbox supports text bodies up to 32768 bytes".into());
                }
                let sender = match &identity.resident {
                    Some(id) => Address::Resident { id: id.clone() },
                    None => Address::Client {
                        machine: identity.machine.clone(),
                        id: identity
                            .guest_thread
                            .as_ref()
                            .unwrap_or(&identity.machine)
                            .clone(),
                    },
                };
                let subject = format!("Campfire · {}", name.chars().take(55).collect::<String>());
                let deliveries = fanout(
                    room.seats.iter().filter(|seat| seat.identity != identity),
                    (&room.id, id),
                    &sender,
                    &subject,
                    body,
                )?;
                room.posts.push(Post {
                    id: id.into(),
                    author: Some(identity.clone()),
                    name,
                    body: body.into(),
                    at_ms: now,
                    arrival: None,
                });
                logging::record(
                    Level::Info,
                    Target::State,
                    "campfire.message_accepted",
                    Context::peer(&identity.machine),
                    || json!({"room":room.id,"id":id,"body_bytes":body.len(),"recipients":deliveries.len()}),
                    || Value::Null,
                );
                inner.pending.extend(deliveries);
                jobs.notify();
            }
        }
        _ => {
            return Err(
                "Campfire actions are status, join, leave, send, and operator set_enabled".into(),
            );
        }
    }
    let mut result = view(&inner, &identity, true, args);
    if let Some(description) = arrival_description {
        result["arrival_description"] = json!(description);
    }
    Ok(result)
}

fn describe_seat(seat: &Seat, company: &[Seat]) -> String {
    let company: Vec<_> = company
        .iter()
        .filter(|other| other.identity != seat.identity)
        .map(|other| format!("{} is sitting {}.", other.name, other.location()))
        .collect();
    let company = if company.is_empty() {
        "The other seats are empty.".into()
    } else {
        company.join(" ")
    };
    format!(
        "{WELCOME} {SCENE} Your seat is {}. {company}",
        seat.location()
    )
}

fn fanout<'a>(
    seats: impl IntoIterator<Item = &'a Seat>,
    source: (&str, &str),
    sender: &Address,
    subject: &str,
    body: &str,
) -> Result<Vec<Delivery>> {
    let body: Arc<str> = body.into();
    seats
        .into_iter()
        .filter_map(|seat| {
            let id = seat.identity.resident.as_ref()?;
            let owner = seat.owner.as_ref()?;
            Some(delivery(
                seat.identity.machine.clone(),
                Recipient {
                    id: id.clone(),
                    owner: owner.clone(),
                },
                source,
                sender,
                subject,
                body.clone(),
            ))
        })
        .collect()
}

fn delivery(
    machine: String,
    recipient: Recipient,
    source: (&str, &str),
    sender: &Address,
    subject: &str,
    body: Arc<str>,
) -> Result<Delivery> {
    let id = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(
            "boxen-campfire",
            source,
            &machine,
            &recipient.id
        ))?)
    );
    Ok(Delivery {
        room_id: source.0.into(),
        machine,
        recipient,
        id,
        sender: sender.clone(),
        subject: subject.into(),
        body,
        attempts: 0,
        next_attempt_ms: 0,
    })
}

fn view(inner: &Inner, identity: &Identity, enabled: bool, args: &Value) -> Value {
    let Some(room) = inner.room.as_ref().filter(|_| enabled) else {
        let mut status = json!({"enabled":enabled,"room":null});
        if identity.guest_thread.is_some() {
            status["detail"] = json!("There is no active campfire.");
        }
        return status;
    };
    let joined = room.seats.iter().any(|seat| &seat.identity == identity);
    let (posts, next_after) = if joined {
        let after = if args["room_id"] == room.id {
            args["after"].as_u64().unwrap_or(0) as usize
        } else {
            0
        }
        .min(room.posts.len());
        let mut size = 0;
        let index = after
            + room.posts[after..]
                .iter()
                .take(100)
                .take_while(|post| {
                    size += post.body.len() + 1024;
                    size <= PAGE_BYTES
                })
                .count();
        (&room.posts[after..index], index)
    } else {
        (&room.posts[..0], 0)
    };
    json!({"enabled":enabled,"room":{"id":room.id,"joined":joined,"welcome":WELCOME,
        "seats":room.seats,"messages":posts,"next_after":next_after,"more":joined && next_after<room.posts.len()}})
}

pub fn dispatch(jobs: &Jobs) -> Option<u64> {
    {
        let inner = jobs.campfire.0.lock().unwrap();
        if inner.room.is_none() && inner.pending.is_empty() {
            return None;
        }
    }
    let state = jobs.network_state().ok()?;
    let voters = electorate(&state).unwrap_or_default();
    let now = crate::jobs::now();
    let batch = {
        let mut inner = jobs.campfire.0.lock().unwrap();
        if voters.first().map(String::as_str) != Some(state.public_key())
            || !setting(&mut inner, &state, &voters).unwrap_or(false)
        {
            inner.room = None;
            drop_stale_pending(&mut inner, "disabled_or_demoted");
        }
        prune(&mut inner, now);
        drop_stale_pending(&mut inner, "room_ended");
        let mut batch = Vec::new();
        let count = inner.pending.len();
        for _ in 0..count {
            let delivery = inner.pending.pop_front().unwrap();
            if batch.len() < 256 && delivery.next_attempt_ms <= now {
                batch.push(delivery);
            } else {
                inner.pending.push_back(delivery);
            }
        }
        batch
    };
    let mut deferred = Vec::new();
    for mut delivery in batch {
        let route = if delivery.machine == state.public_key() {
            Route::Local
        } else if state.require_trust(&delivery.machine).is_ok() {
            Route::Network(&delivery.machine)
        } else {
            logging::record(
                Level::Warn,
                Target::State,
                "campfire.delivery_removed",
                Context::peer(&delivery.machine),
                || json!({"id":delivery.id}),
                || Value::Null,
            );
            continue;
        };
        let spec = Send {
            id: delivery.id.clone(),
            to: Address::Resident {
                id: delivery.recipient.id.clone(),
            },
            subject: delivery.subject.clone(),
            body: delivery.body.to_string(),
            reply_to: None,
            in_reply_to: None,
            service: None,
            attachments: Vec::new(),
            attachment_request: None,
        };
        let source = format!("campfire:{}:{}", state.public_key(), delivery.id);
        if let Err(error) = jobs.accept_routed_mail(
            &delivery.recipient.owner,
            delivery.sender.clone(),
            spec,
            source,
            route,
        ) {
            delivery.attempts = delivery.attempts.saturating_add(1);
            let delay_ms = (1000u64 << delivery.attempts.min(5).saturating_sub(1)).min(30_000);
            delivery.next_attempt_ms = crate::jobs::now().saturating_add(delay_ms);
            logging::record(
                Level::Warn,
                Target::State,
                "campfire.delivery_deferred",
                Context::peer(&delivery.machine),
                || json!({"id":delivery.id,"attempts":delivery.attempts,"retry_in_ms":delay_ms,"error":error.to_string()}),
                || Value::Null,
            );
            deferred.push(delivery);
        }
    }
    let mut inner = jobs.campfire.0.lock().unwrap();
    if !deferred.is_empty() {
        let Inner { room, pending, .. } = &mut *inner;
        let active = room.as_ref().map(|room| room.id.as_str());
        let mut dropped = 0usize;
        for delivery in deferred {
            if active == Some(delivery.room_id.as_str()) {
                pending.push_back(delivery);
            } else {
                dropped += 1;
            }
        }
        if dropped > 0 {
            logging::record(
                Level::Info,
                Target::State,
                "campfire.deliveries_dropped",
                Context::default(),
                || json!({"dropped":dropped,"reason":"room_ended"}),
                || Value::Null,
            );
        }
    }
    let expiry = inner
        .room
        .as_ref()
        .and_then(|room| room.seats.iter().map(|s| s.expires_at_ms).min());
    let next_delivery = inner.pending.iter().map(|d| d.next_attempt_ms).min();
    expiry.into_iter().chain(next_delivery).min()
}

pub fn waking(message: &Message) -> bool {
    // The retained local sender or authenticated network envelope owns accepted_on.
    source_matches(&message.source, &message.accepted_on, &message.id)
}

pub fn source_matches(source: &str, accepted_on: &str, message_id: &str) -> bool {
    source
        .strip_prefix("campfire:")
        .and_then(|source| source.split_once(':'))
        .is_some_and(|(machine, id)| machine == accepted_on && id == message_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_delivery(room_id: &str, id: &str) -> Delivery {
        Delivery {
            room_id: room_id.into(),
            machine: "m1".into(),
            recipient: Recipient {
                owner: "o1".into(),
                id: "r1".into(),
            },
            id: id.into(),
            sender: Address::Client {
                machine: "m1".into(),
                id: "m1".into(),
            },
            subject: "Campfire".into(),
            body: "hello".into(),
            attempts: 0,
            next_attempt_ms: 0,
        }
    }

    #[test]
    fn prune_drops_pending_deliveries_when_room_ends() {
        let mut inner = Inner {
            room: Some(Room {
                id: "room-a".into(),
                seats: vec![Seat {
                    identity: Identity {
                        machine: "m1".into(),
                        resident: None,
                        guest_thread: None,
                    },
                    name: "Human".into(),
                    expires_at_ms: 100,
                    position: 0,
                    owner: None,
                }],
                posts: Vec::new(),
            }),
            pending: VecDeque::from([
                test_delivery("room-a", "d1"),
                test_delivery("room-old", "d2"),
            ]),
            setting: None,
        };
        drop_stale_pending(&mut inner, "stale");
        assert_eq!(inner.pending.len(), 1);
        assert_eq!(inner.pending[0].room_id, "room-a");

        prune(&mut inner, 100);
        assert!(inner.room.is_none());
        assert!(inner.pending.is_empty());
    }
}
