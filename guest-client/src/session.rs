use crate::diagnostics::Diagnostics;
use boxen_guest_transport::{
    Attachment, BlobStore, Connection, Control, Message, Packet, PendingMessages, Presence, Result,
    fresh_presence, hash_id, lock_channel, new_id, now_seconds,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const PENDING_LIMIT: usize = 256;
const PRESENCE_LEASE: Duration = Duration::from_secs(30);

pub struct Session {
    state: Arc<Mutex<Store>>,
    files: Arc<Mutex<BlobStore>>,
    presented: Arc<AtomicUsize>,
}

#[derive(Clone)]
pub struct Entry {
    pub sent: bool,
    pub message: Message,
}

pub struct View {
    pub revision: u64,
    pub status: &'static str,
    pub pending: usize,
    pub history: Arc<Vec<Entry>>,
    pub resident: Option<String>,
    pub presence: Presence,
}

impl Session {
    pub fn open(config: &Path, data: &Path) -> Result<Self> {
        let (session, sync) = Self::prepare(Connection::open(config)?, data, false)?;
        // The macOS GUI backend takes over the original main thread. Start the
        // network thread before handing control to AppKit.
        thread::Builder::new()
            .name("guest-pubsub".into())
            .spawn(sync)?;
        Ok(session)
    }

    pub fn prepare(
        connection: Connection,
        data: &Path,
        verified: bool,
    ) -> Result<(Self, impl FnOnce() + Send + use<>)> {
        let channel = data.join(connection.scope_id());
        let mut opened = Store::open(&channel)?;
        if verified {
            opened.set_status("Connected");
        }
        let state = Arc::new(Mutex::new(opened));
        let files = Arc::new(Mutex::new(BlobStore::new(channel.join("files"))?));
        let worker_files = files.clone();
        let weak = Arc::downgrade(&state);
        let presented = Arc::new(AtomicUsize::new(0));
        let worker_presented = presented.clone();
        Ok((
            Self {
                state,
                files,
                presented,
            },
            move || {
                let mut sync = SyncWorker::new(connection, Diagnostics::new(&channel));
                while let Some(state) = weak.upgrade() {
                    let delay = sync.pass(
                        &state,
                        &worker_files,
                        worker_presented.load(Ordering::Relaxed),
                    );
                    drop(state);
                    thread::sleep(delay);
                }
            },
        ))
    }

    pub fn mark_presented(&self, entries: usize) {
        self.presented.store(entries, Ordering::Relaxed);
    }

    pub fn send(
        &self,
        body: &str,
        attachments: impl IntoIterator<Item = (String, impl AsRef<[u8]>)>,
    ) -> Result<()> {
        let mut packet = Message::new(new_id()?, body.to_owned(), Vec::new());
        {
            let files = self.files.lock().unwrap();
            for (name, bytes) in attachments {
                packet.files.push(files.retain(name, bytes.as_ref())?);
            }
        }
        packet.validate_guest_submission()?;
        let mut state = self.state.lock().unwrap();
        if state.pending.len() >= PENDING_LIMIT {
            return Err("The outgoing queue is full".into());
        }
        state.append(Record::Queued(packet))?;
        Ok(())
    }

    pub fn read_file(&self, file: &Attachment) -> Result<Vec<u8>> {
        self.files.lock().unwrap().read(file)
    }

    pub fn file_prefix(&self, file: &Attachment) -> Result<Vec<u8>> {
        self.files.lock().unwrap().prefix(file)
    }

    pub fn view_since(&self, revision: u64) -> Option<View> {
        let mut state = self.state.lock().unwrap();
        state.expire_presence(Instant::now());
        (revision != state.revision).then(|| View {
            revision: state.revision,
            status: state.status,
            pending: state.pending.len(),
            history: state.history.clone(),
            resident: state.resident.clone(),
            presence: state.presence,
        })
    }
}

struct SyncWorker {
    connection: Connection,
    log: Diagnostics,
    next_probe: Option<Instant>,
    next_send: Option<Instant>,
    next_summary: Option<Instant>,
    pending: PendingMessages,
    wait: bool,
    retry: Duration,
    presented: usize,
    presence: Presence,
}

impl SyncWorker {
    fn new(connection: Connection, mut log: Diagnostics) -> Self {
        log.event(
            "sync_started",
            json!({"version": env!("CARGO_PKG_VERSION")}),
        );
        Self {
            connection,
            log,
            next_probe: None,
            next_send: None,
            next_summary: None,
            pending: PendingMessages::default(),
            wait: true,
            retry: Duration::from_secs(1),
            presented: 0,
            presence: Presence::Offline,
        }
    }

    fn pass(
        &mut self,
        state: &Mutex<Store>,
        files: &Mutex<BlobStore>,
        presented: usize,
    ) -> Duration {
        if self.presented != presented {
            self.presented = presented;
            self.log
                .event("view_updated", json!({"history_entries": presented}));
        }
        let presence = {
            let mut store = state.lock().unwrap();
            store.expire_presence(Instant::now());
            store.presence
        };
        if presence != self.presence {
            self.presence = presence;
            self.log
                .event("presence_changed", json!({"state": presence}));
        }
        if self.next_probe.is_none_or(|at| Instant::now() >= at) {
            let result = self.connection.control(&Control::PresenceProbe {
                sent_at: now_seconds(),
            });
            let delay = if presence == Presence::Offline || result.is_err() {
                6
            } else {
                12
            };
            self.next_probe = Some(Instant::now() + Duration::from_secs(delay));
            match result {
                Ok(()) => self.log.event("presence_probe_sent", json!({})),
                Err(error) => self.log.failure("presence_probe", error.as_ref()),
            }
        }

        let send_paused = if self.next_send.is_none_or(|at| Instant::now() >= at) {
            self.next_send = None;
            if let Err(error) = self.publish_outgoing(state, files) {
                self.log.failure("publish_outgoing", error.as_ref());
                self.next_send = Some(Instant::now() + Duration::from_secs(5));
            }
            self.next_send.is_some()
        } else {
            true
        };

        // A failed publish or presence probe cannot skip the receive pass.
        let batch = match self.connection.pull_batch(self.wait) {
            Ok(batch) => batch,
            Err(error) => {
                self.log.failure("pull", error.as_ref());
                state.lock().unwrap().set_status("Sync paused; retrying");
                self.wait = true;
                let delay = self.retry;
                self.retry = (delay * 2).min(Duration::from_secs(8));
                return delay;
            }
        };
        let received = batch.deliveries.len();
        let waited = self.wait;
        // Check an immediate pull after a quiet wait. Its result independently
        // distinguishes a healthy idle subscription from a stalled endpoint.
        self.wait = !batch.wait_elapsed;
        if received != 0
            || batch.reduced_batch
            || self.next_summary.is_none_or(|at| Instant::now() >= at)
        {
            self.log.event(
                "pull_result",
                json!({
                    "deliveries": received,
                    "wait": waited,
                    "wait_elapsed": batch.wait_elapsed,
                    "reduced_batch": batch.reduced_batch,
                }),
            );
            self.next_summary = Some(Instant::now() + Duration::from_secs(30));
        }
        if !batch.wait_elapsed {
            self.retry = Duration::from_secs(1);
            let status = if self.receive(state, files, batch.deliveries) {
                if send_paused {
                    "Receiving; send retrying"
                } else {
                    "Connected"
                }
            } else {
                "Receive retrying"
            };
            state.lock().unwrap().set_status(status);
        }
        if received > 0 || batch.wait_elapsed {
            Duration::ZERO
        } else {
            Duration::from_millis(250)
        }
    }

    fn publish_outgoing(&mut self, state: &Mutex<Store>, files: &Mutex<BlobStore>) -> Result<()> {
        let outgoing = state.lock().unwrap().pending.front().cloned();
        if let Some(packet) = outgoing {
            for file in &packet.files {
                let bytes = files.lock().unwrap().read(file)?;
                self.connection.publish_file(file, &bytes)?;
            }
            self.connection.publish(&packet)?;
            state
                .lock()
                .unwrap()
                .append(Record::Published { id: packet.id })?;
            self.log.event("outgoing_published", json!({}));
        }
        Ok(())
    }

    fn receive(
        &mut self,
        state: &Mutex<Store>,
        files: &Mutex<BlobStore>,
        deliveries: Vec<boxen_guest_transport::Delivery>,
    ) -> bool {
        let mut healthy = true;
        let mut acknowledged = Vec::new();
        for delivery in deliveries {
            match delivery.decode() {
                Ok(Packet::Message(message)) => {
                    let attachments = message.files.len();
                    match self.pending.insert(delivery.ack_id, message) {
                        Ok(true) => self
                            .log
                            .event("reply_received", json!({"attachments": attachments})),
                        Ok(false) => self.log.event("reply_buffer_full", json!({})),
                        Err(error) => {
                            healthy = false;
                            self.log.failure("reply_buffer", error.as_ref());
                        }
                    }
                    continue;
                }
                Ok(Packet::Control(Control::File(chunk))) => match chunk.bytes() {
                    Ok(bytes) => {
                        let result = files.lock().unwrap().insert(&chunk, &bytes);
                        if let Err(error) = result {
                            healthy = false;
                            self.log.failure("attachment_store", error.as_ref());
                            continue;
                        }
                        self.log.event("attachment_part_saved", json!({}));
                    }
                    Err(_) => self
                        .log
                        .event("invalid_delivery", json!({"kind": "attachment_part"})),
                },
                Ok(Packet::Control(Control::Presence {
                    sent_at,
                    name,
                    state: presence,
                })) => {
                    let accepted = state
                        .lock()
                        .unwrap()
                        .observe_presence(sent_at, name, presence);
                    self.log.event(
                        "presence_received",
                        json!({"accepted": accepted, "state": presence}),
                    );
                }
                Ok(Packet::Control(Control::PresenceProbe { .. })) => {
                    self.log
                        .event("unexpected_delivery", json!({"kind": "presence_probe"}));
                }
                Err(error) => {
                    self.log.event(
                        "invalid_delivery",
                        json!({
                            "kind": boxen_guest_transport::diagnostic_error(error.as_ref())
                                .as_deref().unwrap_or("envelope")
                        }),
                    );
                }
            }
            acknowledged.push(delivery.ack_id);
        }
        let mut waiting = 0;
        let mut ready = 0;
        let result = self.pending.deliver(&mut self.connection, |message| {
            let completed = {
                let store = files.lock().unwrap();
                message
                    .files
                    .iter()
                    .try_fold(true, |ready, file| -> Result<bool> {
                        Ok(store.complete(file)?.is_some() && ready)
                    })
            };
            match completed {
                Ok(false) => {
                    waiting += 1;
                    return Ok(false);
                }
                Err(error) => {
                    self.log.failure("attachment_assemble", error.as_ref());
                    return Err(error);
                }
                Ok(true) => {}
            }
            let saved = {
                let mut store = state.lock().unwrap();
                store.receive(message).map(|new| (new, store.history.len()))
            };
            match saved {
                Ok((new, entries)) => self.log.event(
                    "reply_retained",
                    json!({
                        "duplicate": !new, "history_entries": entries,
                    }),
                ),
                Err(error) => {
                    self.log.failure("reply_journal", error.as_ref());
                    return Err(error);
                }
            }
            ready += 1;
            Ok(true)
        });
        match result {
            Ok(()) if ready != 0 => self
                .log
                .event("replies_acknowledged", json!({"count": ready})),
            Ok(()) => {}
            Err(error) => {
                healthy = false;
                self.log.failure("deliver_replies", error.as_ref());
            }
        }
        if waiting != 0 && (ready != 0 || !acknowledged.is_empty()) {
            self.log
                .event("replies_waiting_for_attachments", json!({"count": waiting}));
        }
        if let Err(error) = self.connection.ack(&acknowledged) {
            healthy = false;
            self.log.failure("acknowledge_control", error.as_ref());
        }
        healthy
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "event", content = "value", rename_all = "snake_case")]
enum Record {
    Queued(Message),
    Published { id: String },
    Received(Message),
}

struct Store {
    journal: File,
    _lock: File,
    pending: VecDeque<Message>,
    received: HashMap<String, String>,
    history: Arc<Vec<Entry>>,
    resident: Option<String>,
    presence: Presence,
    presence_at: u64,
    presence_until: Option<Instant>,
    revision: u64,
    status: &'static str,
    healthy: bool,
}

impl Store {
    fn open(path: &Path) -> Result<Self> {
        fs::create_dir_all(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = lock_channel(&path.join("session.lock"))
            .map_err(|_| "could not lock guest history for exclusive use")?;
        let journal = options.open(path.join("messages.jsonl"))?;
        #[cfg(all(unix, not(cosmo)))]
        File::open(path)?.sync_all()?;
        let mut reader = BufReader::new(journal.try_clone()?);
        let mut store = Self {
            journal,
            _lock: lock,
            pending: VecDeque::new(),
            received: HashMap::new(),
            history: Arc::default(),
            resident: None,
            presence: Presence::Offline,
            presence_at: 0,
            presence_until: None,
            revision: 1,
            status: "Connecting",
            healthy: true,
        };
        let mut end = 0;
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? != 0 {
            if line.last() != Some(&b'\n') {
                // No receipt can have been sent for an incomplete record.
                store.journal.set_len(end)?;
                store.journal.sync_all()?;
                break;
            }
            store.apply(serde_json::from_slice(&line)?)?;
            end += line.len() as u64;
            line.clear();
        }
        store.journal.seek(SeekFrom::Start(end))?;
        Ok(store)
    }

    fn observe_presence(&mut self, sent_at: u64, name: String, presence: Presence) -> bool {
        if !fresh_presence(sent_at)
            || sent_at < self.presence_at
            || name.is_empty()
            || name.len() > 1024
        {
            return false;
        }
        let age = Duration::from_secs(now_seconds().saturating_sub(sent_at));
        let Some(remaining) = PRESENCE_LEASE.checked_sub(age) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        self.presence_until = Some(Instant::now() + remaining);
        self.presence_at = sent_at;
        if self.presence != presence || self.resident.as_ref() != Some(&name) {
            self.presence = presence;
            self.resident = Some(name);
            self.revision += 1;
        }
        true
    }

    fn expire_presence(&mut self, now: Instant) {
        if self.presence_until.is_some_and(|deadline| now >= deadline) {
            self.presence_until = None;
            if self.presence != Presence::Offline {
                self.presence = Presence::Offline;
                self.revision += 1;
            }
        }
    }

    fn receive(&mut self, message: &Message) -> Result<bool> {
        let digest = hash_id(&serde_json::to_vec(message)?);
        if let Some(prior) = self.received.get(&message.id) {
            if prior != &digest {
                return Err("conflicting guest reply under an existing message ID".into());
            }
            return Ok(false);
        }
        self.append(Record::Received(message.clone()))?;
        Ok(true)
    }

    fn append(&mut self, event: Record) -> Result<()> {
        if !self.healthy {
            return Err("guest history is unavailable until restart".into());
        }
        let mut line = serde_json::to_vec(&event)?;
        line.push(b'\n');
        let offset = self.journal.stream_position()?;
        if let Err(error) = self
            .journal
            .write_all(&line)
            .and_then(|()| self.journal.sync_all())
        {
            self.healthy = self
                .journal
                .set_len(offset)
                .and_then(|()| self.journal.seek(SeekFrom::Start(offset)))
                .and_then(|_| self.journal.sync_all())
                .is_ok();
            return Err(error.into());
        }
        self.apply(event)?;
        self.revision += 1;
        Ok(())
    }

    fn apply(&mut self, event: Record) -> Result<()> {
        match event {
            Record::Queued(message) => {
                Arc::make_mut(&mut self.history).push(Entry {
                    sent: true,
                    message: message.clone(),
                });
                self.pending.push_back(message);
            }
            Record::Published { id } => {
                if self.pending.front().is_none_or(|packet| packet.id != id) {
                    return Err("guest publication record has no matching queued message".into());
                }
                self.pending.pop_front();
            }
            Record::Received(message) => {
                let digest = hash_id(&serde_json::to_vec(&message)?);
                self.received.insert(message.id.clone(), digest);
                Arc::make_mut(&mut self.history).push(Entry {
                    sent: false,
                    message,
                });
            }
        }
        Ok(())
    }

    fn set_status(&mut self, status: &'static str) {
        if status != self.status {
            self.status = status;
            self.revision += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_heartbeats_do_not_extend_presence_or_override_newer_state() -> Result<()> {
        let path = std::env::temp_dir().join(format!("boxen-presence-test-{}", new_id()?));
        {
            let mut store = Store::open(&path)?;
            let now = now_seconds();
            assert!(store.observe_presence(now - 10, "Resident".into(), Presence::Working));
            let deadline = store.presence_until.unwrap();
            assert!(deadline <= Instant::now() + Duration::from_secs(20));
            assert!(!store.observe_presence(now - 11, "Resident".into(), Presence::Ready));
            assert!(!store.observe_presence(now + 16, "Resident".into(), Presence::Ready));
            assert_eq!(store.presence, Presence::Working);
            assert_eq!(store.presence_until, Some(deadline));
            store.expire_presence(deadline);
            assert_eq!(store.presence, Presence::Offline);
            assert!(store.observe_presence(now, "Resident".into(), Presence::Ready));
            assert_eq!(store.presence, Presence::Ready);
        }
        fs::remove_dir_all(&path)?;
        Ok(())
    }

    #[test]
    fn restart_recovers_queued_messages_and_deduplicates_replies() -> Result<()> {
        let path = std::env::temp_dir().join(format!("boxen-guest-test-{}", new_id()?));
        let outgoing = Message::new("a".repeat(64), "Queued while offline".into(), Vec::new());
        let incoming = Message::new(
            "b".repeat(64),
            "Saved before acknowledgment".into(),
            Vec::new(),
        );
        {
            let mut store = Store::open(&path)?;
            assert!(Store::open(&path).is_err());
            store.append(Record::Queued(outgoing.clone()))?;
            store.receive(&incoming)?;
        }
        // An interrupted append must not prevent recovery of earlier receipts.
        OpenOptions::new()
            .append(true)
            .open(path.join("messages.jsonl"))?
            .write_all(b"{partial")?;
        {
            let mut store = Store::open(&path)?;
            assert_eq!(store.pending.front(), Some(&outgoing));
            store.receive(&incoming)?;
            assert_eq!(store.history.len(), 2);
            let conflict = Message::new(incoming.id, "Different reply".into(), Vec::new());
            assert!(store.receive(&conflict).is_err());
            store.append(Record::Published { id: outgoing.id })?;
        }
        {
            let store = Store::open(&path)?;
            assert!(store.pending.is_empty());
            assert_eq!(store.history.len(), 2);
        }
        fs::remove_dir_all(&path)?;
        Ok(())
    }
}
