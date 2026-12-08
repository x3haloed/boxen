use crate::{
    Action, Data, Desktop,
    client::{Client, Publisher, Update},
    console_style::{ACCENT, EDGE, ERROR, FIELD, MIN_TARGET, WARN},
    model::Pane,
};
use eframe::egui::{self, Color32, Mesh, Pos2, Rect, Stroke, Vec2, epaint, pos2, vec2};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

const MAX_BODY_BYTES: usize = 32 * 1024;
const SCENE_FPS: f64 = 18.;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Hash)]
struct Identity {
    machine: String,
    resident: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Seat {
    identity: Identity,
    name: String,
    position: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Post {
    author: Option<Identity>,
    arrival: Option<Identity>,
    name: String,
    body: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Room {
    id: String,
    joined: bool,
    welcome: String,
    seats: Vec<Seat>,
    messages: Vec<Post>,
    next_after: usize,
    more: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Status {
    enabled: bool,
    room: Option<Room>,
}

#[derive(Clone)]
pub(crate) enum Event {
    Open,
    Toggle,
    Join,
    Leave,
    Send,
    RetrySend,
    DiscardPending,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Refresh,
    Mutation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingSend {
    room_id: String,
    id: String,
    body: String,
    in_flight: bool,
}

struct WorkerShared {
    stop: bool,
    visible: bool,
    wake: bool,
    mutation: Option<Value>,
}

struct CampfireWorker {
    shared: Arc<(Mutex<WorkerShared>, Condvar)>,
}

impl CampfireWorker {
    fn start(client: Client, publisher: Publisher, visible: bool) -> Self {
        let shared = Arc::new((
            Mutex::new(WorkerShared {
                stop: false,
                visible,
                wake: true,
                mutation: None,
            }),
            Condvar::new(),
        ));
        let worker = Arc::clone(&shared);
        let _ = std::thread::Builder::new()
            .name("boxen-campfire".into())
            .spawn(move || run_worker(client, publisher, worker));
        Self { shared }
    }

    fn set_visible(&self, visible: bool) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();
        if state.visible != visible {
            state.visible = visible;
            if visible {
                state.wake = true;
                cvar.notify_one();
            }
        }
    }

    fn wake(&self) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();
        state.wake = true;
        cvar.notify_one();
    }

    fn enqueue_mutation(&self, request: Value) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();
        state.mutation = Some(request);
        state.wake = true;
        cvar.notify_one();
    }
}

impl Drop for CampfireWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();
        state.stop = true;
        cvar.notify_all();
    }
}

fn normalized_snapshot(value: &Value) -> Value {
    let mut snap = value.clone();
    if let Some(room) = snap.get_mut("room").and_then(Value::as_object_mut) {
        room.insert("messages".into(), json!([]));
    }
    snap
}

fn poll_interval(
    visible: bool,
    enabled: bool,
    active: bool,
    joined: bool,
    more: bool,
    errored: bool,
) -> Duration {
    if errored {
        return Duration::from_secs(5);
    }
    if more {
        return Duration::ZERO;
    }
    if active {
        if visible && joined {
            Duration::from_millis(900)
        } else if visible {
            Duration::from_millis(1800)
        } else {
            Duration::from_secs(4)
        }
    } else if enabled {
        if visible {
            Duration::from_secs(3)
        } else {
            Duration::from_secs(5)
        }
    } else if visible {
        Duration::from_secs(4)
    } else {
        Duration::from_secs(10)
    }
}

fn run_worker(client: Client, publisher: Publisher, shared: Arc<(Mutex<WorkerShared>, Condvar)>) {
    let mut last_room: Option<(String, usize)> = None;
    let mut last_snapshot: Option<Result<Value, String>> = None;
    let mut last_enabled = false;
    let mut last_active = false;
    let mut last_joined = false;
    let mut last_more = false;
    let mut last_errored = false;

    loop {
        let (request, is_mutation) = {
            let (lock, cvar) = &*shared;
            let mut state = lock.lock().unwrap();
            if state.stop {
                return;
            }
            if state.mutation.is_none() && !state.wake {
                let wait = poll_interval(
                    state.visible,
                    last_enabled,
                    last_active,
                    last_joined,
                    last_more,
                    last_errored,
                );
                if !wait.is_zero() {
                    let (guard, _) = cvar
                        .wait_timeout_while(state, wait, |s| {
                            !s.stop && !s.wake && s.mutation.is_none()
                        })
                        .unwrap();
                    state = guard;
                }
            }
            if state.stop {
                return;
            }
            state.wake = false;
            if let Some(mutation) = state.mutation.take() {
                (mutation, true)
            } else {
                (json!({"action":"status"}), false)
            }
        };

        let mut args = request;
        if let Some((room_id, next_after)) = &last_room {
            if args["room_id"].is_null() {
                args["room_id"] = json!(room_id);
            }
            if args["room_id"].as_str() == Some(room_id.as_str()) {
                args["after"] = json!(next_after);
            }
        }
        let action = args["action"].as_str().unwrap_or("status").to_owned();
        let result = client.operation(&client.local(), json!({"op":"campfire","args":args}));

        let changed = match &result {
            Ok(value) => {
                last_errored = false;
                last_enabled = value["enabled"].as_bool().unwrap_or(false);
                if let Some(room) = value["room"].as_object() {
                    let id = room
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let next_after =
                        room.get("next_after").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let joined = room.get("joined").and_then(Value::as_bool).unwrap_or(false);
                    let more = room.get("more").and_then(Value::as_bool).unwrap_or(false);
                    let has_messages = room
                        .get("messages")
                        .and_then(Value::as_array)
                        .is_some_and(|m| !m.is_empty());
                    last_active = true;
                    last_joined = joined;
                    last_more = more;
                    last_room = Some((id, next_after));
                    let snap = Ok(normalized_snapshot(value));
                    let diff = has_messages || last_snapshot.as_ref() != Some(&snap);
                    last_snapshot = Some(snap);
                    diff
                } else {
                    last_active = false;
                    last_joined = false;
                    last_more = false;
                    last_room = None;
                    let snap = Ok(normalized_snapshot(value));
                    let diff = last_snapshot.as_ref() != Some(&snap);
                    last_snapshot = Some(snap);
                    diff
                }
            }
            Err(error) => {
                if !is_mutation {
                    last_errored = true;
                    let snap = Err(error.clone());
                    let diff = last_snapshot.as_ref() != Some(&snap);
                    last_snapshot = Some(snap);
                    diff
                } else {
                    true
                }
            }
        };

        if (is_mutation || changed) && !publisher.send(Update::Campfire(action, result)) {
            return;
        }
    }
}

#[derive(Default)]
struct TranscriptCache {
    room_id: String,
    selected: Option<Identity>,
    width_bits: u32,
    heights: Vec<Option<f32>>,
}

#[derive(Default)]
pub(crate) struct Campfire {
    status: Option<Status>,
    inflight: Option<RequestKind>,
    error: Option<String>,
    operation_error: Option<String>,
    selected: Option<(Identity, String)>,
    draft: String,
    pending: Option<PendingSend>,
    refocus_composer: bool,
    footer_height: Option<f32>,
    transcript: Vec<Post>,
    participants: Vec<(Identity, String)>,
    worker: Option<CampfireWorker>,
    scene_cache: SceneCache,
    transcript_cache: TranscriptCache,
}

impl Campfire {
    pub(crate) fn enabled(&self) -> bool {
        self.status.as_ref().is_some_and(|status| status.enabled)
    }

    pub(crate) fn joined(&self) -> bool {
        self.room().is_some_and(|room| room.joined)
    }

    pub(crate) fn active(&self) -> bool {
        self.error.is_none() && self.room().is_some()
    }

    pub(crate) fn stop_worker(&mut self) {
        self.worker = None;
        self.inflight = None;
    }

    fn can_mutate(&self) -> bool {
        self.inflight != Some(RequestKind::Mutation)
    }

    fn controls_available(&self) -> bool {
        self.status.is_some() && self.error.is_none() && self.can_mutate()
    }

    fn room(&self) -> Option<&Room> {
        self.status.as_ref()?.room.as_ref()
    }
}

impl Desktop {
    pub(crate) fn campfire_poll(&mut self) {
        if !self.ready || self.client.is_none() {
            self.data.campfire.stop_worker();
            return;
        }
        let visible = self
            .data
            .saved
            .workspace
            .visible_editors()
            .contains(&&Pane::Campfire);
        if let Some(worker) = &self.data.campfire.worker {
            worker.set_visible(visible);
        } else if let Some(client) = self.client.clone() {
            self.data.campfire.worker =
                Some(CampfireWorker::start(client, self.bus.publisher(), visible));
        }
    }

    pub(crate) fn campfire_event(&mut self, event: Event) {
        if matches!(event, Event::DiscardPending) {
            let fire = &mut self.data.campfire;
            if fire.pending.as_ref().is_some_and(|p| !p.in_flight) {
                fire.pending = None;
                fire.operation_error = None;
                fire.refocus_composer = true;
            }
            return;
        }
        let fire = &mut self.data.campfire;
        if !matches!(event, Event::Open) && !fire.can_mutate() {
            return;
        }
        if matches!(event, Event::Open | Event::Join | Event::Toggle) {
            let workspace = &mut self.data.saved.workspace;
            let is_new = workspace.grid.as_ref().is_some_and(|grid| {
                !grid.slots.iter().any(|slot| slot.pane == Pane::Campfire)
                    && grid.open_here.is_none()
            });
            workspace.open_editor(Pane::Campfire, true);
            if is_new && let Some(grid) = &mut workspace.grid {
                grid.span(&Pane::Campfire, 2, 2);
            }
        }
        if matches!(event, Event::Open) {
            self.campfire_poll();
            if let Some(worker) = &self.data.campfire.worker {
                worker.wake();
            }
            return;
        }
        let fire = &mut self.data.campfire;
        let request = match event {
            Event::Open | Event::DiscardPending => unreachable!(),
            Event::Toggle => {
                json!({"action":"set_enabled","enabled":!fire.status.as_ref().is_some_and(|s| s.enabled)})
            }
            Event::Join => json!({"action":"join","duration_seconds":1800}),
            Event::Leave => json!({"action":"leave","room_id":fire.room().map(|room| &room.id)}),
            Event::Send => {
                let Some(room_id) = fire
                    .room()
                    .filter(|room| room.joined)
                    .map(|room| room.id.clone())
                else {
                    return;
                };
                if fire.pending.is_some()
                    || fire.draft.trim().is_empty()
                    || fire.draft.len() > MAX_BODY_BYTES
                {
                    return;
                }
                let id = crate::new_id();
                let body = fire.draft.clone();
                fire.pending = Some(PendingSend {
                    room_id: room_id.clone(),
                    id: id.clone(),
                    body: body.clone(),
                    in_flight: true,
                });
                fire.operation_error = None;
                json!({"action":"send","room_id":room_id,"id":id,"body":body})
            }
            Event::RetrySend => {
                let Some(room_id) = fire
                    .room()
                    .filter(|room| room.joined)
                    .map(|room| room.id.clone())
                else {
                    return;
                };
                let Some(pending) = fire.pending.as_mut() else {
                    return;
                };
                if pending.room_id != room_id || pending.in_flight {
                    return;
                }
                pending.in_flight = true;
                fire.operation_error = None;
                json!({
                    "action":"send",
                    "room_id":pending.room_id,
                    "id":pending.id,
                    "body":pending.body,
                })
            }
        };
        self.campfire_mutate(request);
    }

    fn campfire_mutate(&mut self, args: Value) {
        if !self.ready || self.client.is_none() {
            return;
        }
        self.campfire_poll();
        if let Some(worker) = &self.data.campfire.worker {
            self.data.campfire.inflight = Some(RequestKind::Mutation);
            worker.enqueue_mutation(args);
        }
    }

    pub(crate) fn campfire_received(&mut self, action: String, result: Result<Value, String>) {
        let fire = &mut self.data.campfire;
        if action != "status" || fire.inflight == Some(RequestKind::Refresh) {
            fire.inflight = None;
        }
        match result
            .and_then(|value| serde_json::from_value::<Status>(value).map_err(|e| e.to_string()))
        {
            Ok(mut status) => {
                fire.error = None;
                if action != "status" {
                    fire.operation_error = None;
                }
                if action == "send"
                    && let Some(pending) = fire.pending.take()
                {
                    if pending.body == fire.draft {
                        fire.draft.clear();
                    }
                    fire.refocus_composer = true;
                }
                if status.room.as_ref().map(|room| &room.id) != fire.room().map(|room| &room.id) {
                    fire.selected = None;
                    fire.transcript.clear();
                    fire.transcript_cache.heights.clear();
                    fire.participants.clear();
                    fire.pending = None;
                }
                if let Some(room) = &mut status.room {
                    let named = room
                        .seats
                        .iter()
                        .map(|seat| (&seat.identity, &seat.name))
                        .chain(room.messages.iter().filter_map(|post| {
                            post.author.as_ref().map(|author| (author, &post.name))
                        }));
                    for (identity, name) in named {
                        if !fire.participants.iter().any(|(known, _)| known == identity) {
                            fire.participants.push((identity.clone(), name.clone()));
                        }
                    }
                    fire.transcript.append(&mut room.messages);
                }
                if !status.room.as_ref().is_some_and(|room| room.joined) {
                    fire.transcript.clear();
                    fire.transcript_cache.heights.clear();
                }
                fire.status = Some(status);
            }
            Err(error) => {
                if action == "status" {
                    fire.error = Some(error);
                } else {
                    if action == "send"
                        && let Some(pending) = fire.pending.as_mut()
                    {
                        pending.in_flight = false;
                    }
                    fire.operation_error = Some(error);
                }
            }
        }
    }
}

pub(crate) fn panel(ui: &mut egui::Ui, data: &mut Data, actions: &mut Vec<Action>) {
    let fire = &mut data.campfire;
    let enabled = fire.status.as_ref().is_some_and(|s| s.enabled);
    let available = fire.controls_available();
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(
                available,
                egui::Button::new(if enabled {
                    "Turn off campfire mode"
                } else {
                    "Turn on campfire mode"
                }),
            )
            .clicked()
        {
            actions.push(Action::Campfire(Event::Toggle));
        }
        if enabled
            && ui
                .add_enabled(
                    available,
                    egui::Button::new(match fire.room() {
                        Some(room) if room.joined => "Leave",
                        Some(_) => "Join campfire",
                        None => "Start campfire",
                    }),
                )
                .clicked()
        {
            actions.push(Action::Campfire(
                if fire.room().is_some_and(|room| room.joined) {
                    Event::Leave
                } else {
                    Event::Join
                },
            ));
        }
    });
    if let Some(error) = fire.error.as_ref().or(fire.operation_error.as_ref()) {
        ui.colored_label(ERROR, error);
    }
    let Some(room) = fire.status.as_ref().and_then(|status| status.room.as_ref()) else {
        ui.weak(if enabled {
            "The clearing is empty."
        } else if fire.status.is_none() && fire.worker.is_some() {
            "Checking campfire mode…"
        } else {
            "Campfire mode is off."
        });
        return;
    };

    let height = (ui.available_height() * 0.46).clamp(108., 360.);
    if let Some((identity, name)) = scene(
        ui,
        height,
        &room.seats,
        fire.selected.as_ref().map(|(id, _)| id),
        &mut fire.scene_cache,
    ) {
        if fire
            .selected
            .as_ref()
            .is_some_and(|(id, _)| id == &identity)
        {
            fire.selected = None;
        } else {
            fire.selected = Some((identity, name));
        }
    }
    ui.label(&room.welcome);
    if !room.joined {
        return;
    }
    egui::ComboBox::from_id_salt("campfire-transcript")
        .selected_text(
            fire.selected
                .as_ref()
                .map_or("Everyone", |(_, name)| name.as_str()),
        )
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut fire.selected, None, "Everyone");
            for (identity, name) in &fire.participants {
                let seated = room.seats.iter().any(|seat| &seat.identity == identity);
                let label = if seated {
                    name.clone()
                } else {
                    format!("{name} (left)")
                };
                ui.selectable_value(
                    &mut fire.selected,
                    Some((identity.clone(), name.clone())),
                    label,
                );
            }
        });

    let reserved_footer = fire.footer_height.unwrap_or(44.);
    let transcript_height = (ui.available_height() - reserved_footer).max(38.);
    let selected_id = fire.selected.as_ref().map(|(id, _)| id);
    egui::ScrollArea::vertical()
        .id_salt((&room.id, selected_id))
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .max_height(transcript_height)
        .show_viewport(ui, |ui, viewport| {
            let width = ui.available_width();
            ui.set_width(width);
            let width_bits = width.to_bits();
            let cache = &mut fire.transcript_cache;
            if cache.room_id != room.id
                || cache.selected.as_ref() != selected_id
                || cache.width_bits != width_bits
            {
                cache.room_id.clone_from(&room.id);
                cache.selected = selected_id.cloned();
                cache.width_bits = width_bits;
                cache.heights.clear();
            }
            cache.heights.resize(fire.transcript.len(), None);
            let spacing = ui.spacing().item_spacing.y;
            let mut y = 0.0_f32;
            for (index, post) in fire.transcript.iter().enumerate() {
                if selected_id.is_some_and(|id| {
                    post.author.as_ref() != Some(id) && post.arrival.as_ref() != Some(id)
                }) {
                    continue;
                }
                if let Some(cached_h) = cache.heights[index]
                    && (y + cached_h < viewport.min.y - 40. || y > viewport.max.y + 40.)
                {
                    ui.allocate_space(vec2(width, cached_h));
                    y += cached_h + spacing;
                    continue;
                }
                let row = ui.horizontal_wrapped(|ui| {
                    ui.strong(&post.name);
                    ui.add(egui::Label::new(&post.body).wrap().selectable(true));
                });
                let h = row.response.rect.height();
                cache.heights[index] = Some(h);
                y += h + spacing;
            }
        });

    let footer_bounds = ui
        .scope(|ui| {
            composer(
                ui,
                &mut fire.draft,
                &fire.pending,
                &mut fire.refocus_composer,
                &room.id,
                available,
                actions,
            );
        })
        .response
        .rect;
    let measured = footer_bounds.height() + ui.spacing().item_spacing.y;
    if fire
        .footer_height
        .is_none_or(|prev| (prev - measured).abs() > 0.5)
    {
        fire.footer_height = Some(measured);
        ui.ctx().request_repaint();
    }
}

fn composer(
    ui: &mut egui::Ui,
    draft: &mut String,
    pending: &Option<PendingSend>,
    refocus_composer: &mut bool,
    room_id: &str,
    available: bool,
    actions: &mut Vec<Action>,
) {
    ui.separator();
    let sending = pending.as_ref().is_some_and(|p| p.in_flight);
    let unconfirmed = pending.as_ref().is_some_and(|p| !p.in_flight);
    if unconfirmed {
        ui.horizontal_wrapped(|ui| {
            ui.weak("Message unconfirmed");
            if ui
                .add_enabled(available, egui::Button::new("Retry same message"))
                .clicked()
            {
                actions.push(Action::Campfire(Event::RetrySend));
            }
            if ui.button("Discard").clicked() {
                actions.push(Action::Campfire(Event::DiscardPending));
            }
        });
    }
    let editor_id = egui::Id::new(("campfire-composer", room_id));
    if *refocus_composer && pending.is_none() {
        ui.memory_mut(|memory| memory.request_focus(editor_id));
        *refocus_composer = false;
    }
    let enter = crate::conversation::send_on_enter(ui, editor_id);
    let max_height = (ui.clip_rect().height() * 0.32).clamp(22., 104.);
    let editable = pending.is_none();
    let (editor, valid, clicked) = ui
        .horizontal_top(|ui| {
            let button_label = if sending { "Sending…" } else { "Send" };
            let send_width = if sending { 62. } else { 42. };
            let width = (ui.available_width() - send_width - ui.spacing().item_spacing.x).max(0.);
            let input_rect =
                Rect::from_min_size(ui.next_widget_position(), vec2(width, max_height));
            let editor = ui
                .scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(input_rect)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                    |ui| {
                        let border = if editable && ui.memory(|memory| memory.has_focus(editor_id))
                        {
                            ACCENT
                        } else {
                            EDGE
                        };
                        egui::Frame::new()
                            .fill(FIELD)
                            .stroke(Stroke::new(1., border))
                            .inner_margin(egui::Margin::symmetric(5, 3))
                            .corner_radius(3)
                            .show(ui, |ui| {
                                ui.visuals_mut().clip_rect_margin = 0.;
                                ui.spacing_mut().scroll = egui::style::ScrollStyle {
                                    foreground_color: true,
                                    fade: egui::style::ScrollFadeStyle {
                                        strength: 0.,
                                        size: 0.,
                                    },
                                    ..egui::style::ScrollStyle::solid()
                                };
                                egui::ScrollArea::vertical()
                                    .id_salt(("campfire-composer-input", room_id))
                                    .auto_shrink([false, true])
                                    .animated(false)
                                    .show(ui, |ui| {
                                        let output = egui::TextEdit::multiline(draft)
                                            .id(editor_id)
                                            .interactive(editable)
                                            .return_key(egui::KeyboardShortcut::new(
                                                egui::Modifiers::SHIFT,
                                                egui::Key::Enter,
                                            ))
                                            .frame(egui::Frame::NONE)
                                            .desired_rows(1)
                                            .desired_width(f32::INFINITY)
                                            .show(ui);
                                        if draft.is_empty() {
                                            ui.painter()
                                                .with_clip_rect(output.text_clip_rect)
                                                .text(
                                                    output.galley_pos,
                                                    egui::Align2::LEFT_TOP,
                                                    "Share something…",
                                                    egui::TextStyle::Body.resolve(ui.style()),
                                                    ui.visuals().weak_text_color(),
                                                );
                                        }
                                        output.response
                                    })
                                    .inner
                            })
                            .inner
                    },
                )
                .inner;
            ui.ctx().accesskit_node_builder(editor.id, |node| {
                node.set_label("Campfire message");
                node.set_placeholder("Share something…");
            });
            let valid =
                available && editable && !draft.trim().is_empty() && draft.len() <= MAX_BODY_BYTES;
            let tooltip = "Enter sends · Shift+Enter adds a line";
            let clicked = ui
                .add_enabled(
                    valid,
                    egui::Button::new(button_label).min_size(vec2(send_width, MIN_TARGET)),
                )
                .on_hover_text(tooltip)
                .on_disabled_hover_text(tooltip)
                .clicked();
            (editor, valid, clicked)
        })
        .inner;
    if draft.len() > MAX_BODY_BYTES {
        ui.colored_label(WARN, format!("Text limit: {} KiB", MAX_BODY_BYTES / 1024));
    }
    if valid && (enter || clicked) {
        editor.request_focus();
        actions.push(Action::Campfire(Event::Send));
    }
}

#[derive(Clone, Copy)]
struct Point(f32, f32, f32);

struct Scene {
    center: Pos2,
    scale: f32,
}

impl Scene {
    fn project(&self, p: Point) -> Pos2 {
        let x = (self.center.x + (p.0 + p.2 * 0.25) * self.scale).round();
        let y = (self.center.y + (p.2 * 0.48 - p.1 * 0.88) * self.scale).round();
        pos2(x, y)
    }

    fn face(&self, mesh: &mut Mesh, vertices: &[Point], color: Color32) {
        if vertices.len() < 3 {
            return;
        }
        let base = mesh.vertices.len() as u32;
        for vertex in vertices {
            mesh.vertices.push(epaint::Vertex {
                pos: self.project(*vertex),
                uv: epaint::WHITE_UV,
                color,
            });
        }
        for i in 1..(vertices.len() as u32 - 1) {
            mesh.indices.push(base);
            mesh.indices.push(base + i);
            mesh.indices.push(base + i + 1);
        }
    }

    fn block(
        &self,
        mesh: &mut Mesh,
        Point(x, y, z): Point,
        Vec2 { x: w, y: d }: Vec2,
        h: f32,
        palette: [Color32; 3],
    ) {
        let a = Point(x - w, y + h, z - d);
        let b = Point(x + w, y + h, z - d);
        let c = Point(x + w, y + h, z + d);
        let e = Point(x - w, y + h, z + d);
        self.face(
            mesh,
            &[e, c, Point(c.0, y, c.2), Point(e.0, y, e.2)],
            palette[1],
        );
        let side = if x > 0. { (a, e) } else { (b, c) };
        self.face(
            mesh,
            &[
                side.0,
                side.1,
                Point(side.1.0, y, side.1.2),
                Point(side.0.0, y, side.0.2),
            ],
            palette[2],
        );
        self.face(mesh, &[a, b, c, e], palette[0]);
    }
}

fn push_rect(mesh: &mut Mesh, rect: Rect, color: Color32) {
    let base = mesh.vertices.len() as u32;
    for pos in [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ] {
        mesh.vertices.push(epaint::Vertex {
            pos,
            uv: epaint::WHITE_UV,
            color,
        });
    }
    mesh.indices
        .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StaticKey {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    farthest: usize,
}

impl StaticKey {
    fn new(rect: Rect, farthest: usize) -> Self {
        Self {
            left: rect.left().to_bits(),
            top: rect.top().to_bits(),
            width: rect.width().to_bits(),
            height: rect.height().to_bits(),
            farthest,
        }
    }
}

struct StaticLayers {
    key: StaticKey,
    backdrop: Arc<Mesh>,
    firepit_back: Arc<Mesh>,
    firepit_front: Arc<Mesh>,
}

struct CachedSeat {
    identity: Identity,
    name: String,
    is_back: bool,
    is_selected: bool,
    label_rect: Rect,
    zone_rect: Rect,
    galley: Arc<egui::Galley>,
}

struct SeatLayers {
    key: StaticKey,
    ppp_bits: u32,
    seats: Vec<Seat>,
    selected: Option<Identity>,
    back_blocks: Arc<Mesh>,
    front_blocks: Arc<Mesh>,
    labels: Vec<CachedSeat>,
}

struct DynamicLayers {
    key: StaticKey,
    step: u64,
    flames: Arc<Mesh>,
    embers: Arc<Mesh>,
}

#[derive(Default)]
struct SceneCache {
    static_layers: Option<StaticLayers>,
    seat_layers: Option<SeatLayers>,
    dynamic_layers: Option<DynamicLayers>,
}

fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn make_scene(rect: Rect, farthest: usize) -> Scene {
    let scale = (rect.width() / 11.).min(rect.height() / 4.6);
    Scene {
        center: rect.center() + vec2(0., rect.height() * 0.12),
        scale: scale / (1. + farthest as f32 * 0.35),
    }
}

fn build_static_layers(rect: Rect, farthest: usize, s: &Scene) -> StaticLayers {
    use std::f32::consts::TAU;
    let mut backdrop = Mesh::default();
    for row in 0..10 {
        let top = rect.top() + rect.height() * row as f32 / 10.;
        let bottom = rect.top() + rect.height() * (row + 1) as f32 / 10.;
        push_rect(
            &mut backdrop,
            Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), bottom)),
            rgb(23 - row, 26 - row, 48 - 2 * row),
        );
    }
    s.face(
        &mut backdrop,
        &[
            Point(0., 0., -5.),
            Point(6., 0., 0.),
            Point(0., 0., 5.),
            Point(-6., 0., 0.),
        ],
        rgb(33, 35, 52),
    );
    for z in -16..17 {
        for x in -26..27 {
            if (x + z) % 2 == 0 && (x as f32 / 27.).abs() + (z as f32 / 17.).abs() < 1. {
                let dot = s.project(Point(x as f32 * 0.22, 0., z as f32 * 0.30));
                push_rect(
                    &mut backdrop,
                    Rect::from_min_size(dot, vec2(1., 1.)),
                    rgb(43, 43, 61),
                );
            }
        }
    }

    let mut firepit_back = Mesh::default();
    let glow_colors = [rgb(61, 43, 47), rgb(81, 49, 45), rgb(107, 57, 43)];
    let mut glow = [Point(0., 0., 0.); 12];
    for (i, color) in glow_colors.into_iter().enumerate() {
        let radius = 1.48 - i as f32 * 0.24;
        for (point, slot) in glow.iter_mut().enumerate() {
            let a = point as f32 * TAU / 12.;
            *slot = Point(radius * a.cos(), 0., radius * a.sin());
        }
        s.face(&mut firepit_back, &glow, color);
    }
    let stones = [rgb(82, 65, 69), rgb(57, 46, 57), rgb(42, 38, 52)];
    let stone = |mesh: &mut Mesh, i: usize| {
        let a = i as f32 * TAU / 12.;
        s.block(
            mesh,
            Point(0.78 * a.cos(), 0., 0.78 * a.sin()),
            vec2(0.17, 0.15),
            0.14 + (i % 3) as f32 * 0.035,
            stones,
        );
    };
    for i in 7..12 {
        stone(&mut firepit_back, i);
    }
    s.block(
        &mut firepit_back,
        Point(0., 0.06, 0.),
        vec2(0.59, 0.15),
        0.10,
        [rgb(140, 70, 38), rgb(87, 43, 38), rgb(106, 53, 34)],
    );

    let mut firepit_front = Mesh::default();
    for i in 0..=6 {
        stone(&mut firepit_front, i);
    }

    StaticLayers {
        key: StaticKey::new(rect, farthest),
        backdrop: Arc::new(backdrop),
        firepit_back: Arc::new(firepit_back),
        firepit_front: Arc::new(firepit_front),
    }
}

fn build_seat_layers(
    painter: &egui::Painter,
    rect: Rect,
    key: StaticKey,
    ppp_bits: u32,
    s: &Scene,
    seats: &[Seat],
    selected: Option<&Identity>,
) -> SeatLayers {
    use std::f32::consts::FRAC_PI_4;
    // The camera uses the same eight directions as the daemon's arrival descriptions.
    let mut places: Vec<_> = seats
        .iter()
        .map(|seat| {
            let angle = (seat.position % 8) as f32 * FRAC_PI_4;
            let radius = 2.6 + (seat.position / 8) as f32 * 1.25;
            (seat, Point(radius * angle.sin(), 0., -radius * angle.cos()))
        })
        .collect();
    places.sort_by(|(_, a), (_, b)| a.2.total_cmp(&b.2));
    let front = places.partition_point(|(_, p)| p.2 < 0.);

    let mut back_blocks = Mesh::default();
    let mut front_blocks = Mesh::default();
    let mut labels = Vec::with_capacity(places.len());
    for (idx, (seat, point)) in places.into_iter().enumerate() {
        let is_back = idx < front;
        let is_selected = selected == Some(&seat.identity);
        let seam = if is_selected {
            rgb(208, 247, 255)
        } else {
            rgb(83, 184, 217)
        };
        let target = if is_back {
            &mut back_blocks
        } else {
            &mut front_blocks
        };
        s.block(
            target,
            point,
            vec2(0.47, 0.40),
            0.34,
            [rgb(48, 50, 73), rgb(32, 33, 48), rgb(25, 27, 40)],
        );
        let Point(x, _, z) = point;
        s.block(
            target,
            Point(x, 0.34, z),
            vec2(0.47, 0.40),
            0.06,
            [seam, seam, rgb(47, 101, 142)],
        );
        s.block(
            target,
            Point(x, 0.40, z),
            vec2(0.43, 0.35),
            0.22,
            [rgb(63, 64, 91), rgb(43, 43, 63), rgb(32, 34, 52)],
        );
        let pos = s.project(Point(x, 0.78, z));
        let galley = painter.layout(
            seat.name.clone(),
            egui::FontId::proportional(12.),
            rgb(216, 224, 241),
            (rect.width() / 5.).max(42.),
        );
        let label_rect = Rect::from_center_size(
            pos - vec2(0., galley.size().y * 0.5),
            galley.size() + vec2(8., 3.),
        );
        let zone_rect = label_rect
            .union(Rect::from_center_size(
                s.project(Point(x, 0.35, z)),
                vec2(s.scale, s.scale * 0.70),
            ))
            .intersect(rect);
        labels.push(CachedSeat {
            identity: seat.identity.clone(),
            name: seat.name.clone(),
            is_back,
            is_selected,
            label_rect,
            zone_rect,
            galley,
        });
    }
    SeatLayers {
        key,
        ppp_bits,
        seats: seats.to_vec(),
        selected: selected.cloned(),
        back_blocks: Arc::new(back_blocks),
        front_blocks: Arc::new(front_blocks),
        labels,
    }
}

fn build_dynamic_layers(key: StaticKey, step: u64, s: &Scene) -> DynamicLayers {
    let frame = step as f64 / SCENE_FPS;
    let mut flames = Mesh::default();
    flames.vertices.reserve(24);
    flames.indices.reserve(24);
    for (i, colors) in [
        [rgb(232, 85, 38), rgb(147, 48, 42)],
        [rgb(255, 151, 51), rgb(221, 79, 33)],
        [rgb(255, 220, 111), rgb(255, 140, 48)],
        [rgb(255, 243, 180), rgb(255, 179, 74)],
    ]
    .into_iter()
    .enumerate()
    {
        let width = 0.52 - i as f32 * 0.10;
        let tip = Point(
            ((frame * (5. + i as f64)).sin() as f32) * 0.21,
            (1.40 - i as f32 * 0.24) * (1. + 0.15 * ((frame * 11. + i as f64).sin() as f32)),
            0.05,
        );
        let left = Point(-width, 0.14, -0.05);
        let right = Point(width, 0.14, -0.05);
        let near = Point(0., 0.12, 0.34 - i as f32 * 0.035);
        s.face(&mut flames, &[left, near, tip], colors[0]);
        s.face(&mut flames, &[near, right, tip], colors[1]);
    }

    let mut embers = Mesh::default();
    embers.vertices.reserve(44);
    embers.indices.reserve(66);
    for i in 0..11 {
        let life = (frame * (0.50 + i as f64 * 0.018) + i as f64 * 0.19).fract() as f32;
        let x = (i as f32 * 2.4).sin() * life * 1.15;
        let pixel = s.project(Point(x, 0.34 + life * 2.4, -0.16));
        let alpha = ((1. - life) * 240.) as u8;
        push_rect(
            &mut embers,
            Rect::from_min_size(pixel, Vec2::splat(if i % 3 == 0 { 3. } else { 2. })),
            Color32::from_rgba_unmultiplied(255, 178, 83, alpha),
        );
    }

    DynamicLayers {
        key,
        step,
        flames: Arc::new(flames),
        embers: Arc::new(embers),
    }
}

fn scene(
    ui: &mut egui::Ui,
    height: f32,
    seats: &[Seat],
    selected: Option<&Identity>,
    cache: &mut SceneCache,
) -> Option<(Identity, String)> {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 3., rgb(17, 19, 34));

    let farthest = seats.iter().map(|s| s.position / 8).max().unwrap_or(0);
    let key = StaticKey::new(rect, farthest);
    let s = make_scene(rect, farthest);

    if cache.static_layers.as_ref().is_none_or(|c| c.key != key) {
        cache.static_layers = Some(build_static_layers(rect, farthest, &s));
    }
    let ppp_bits = ui.ctx().pixels_per_point().to_bits();
    let seats_stale = cache.seat_layers.as_ref().is_none_or(|c| {
        c.key != key
            || c.ppp_bits != ppp_bits
            || c.seats != seats
            || c.selected.as_ref() != selected
    });
    if seats_stale {
        cache.seat_layers = Some(build_seat_layers(
            &painter, rect, key, ppp_bits, &s, seats, selected,
        ));
    }

    let time = ui.input(|i| i.time);
    let step = (time * SCENE_FPS).floor().max(0.) as u64;
    if cache
        .dynamic_layers
        .as_ref()
        .is_none_or(|c| c.key != key || c.step != step)
    {
        cache.dynamic_layers = Some(build_dynamic_layers(key, step, &s));
    }

    let static_layers = cache.static_layers.as_ref().unwrap();
    let seat_layers = cache.seat_layers.as_ref().unwrap();
    let dynamic_layers = cache.dynamic_layers.as_ref().unwrap();

    let mut picked = None;
    let mut draw_labels = |back: bool| {
        for seat in seat_layers.labels.iter().filter(|l| l.is_back == back) {
            let hit = ui.interact(
                seat.zone_rect,
                response.id.with(&seat.identity),
                egui::Sense::click(),
            );
            hit.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &seat.name)
            });
            painter.rect_filled(
                seat.label_rect,
                2.,
                if hit.hovered() || seat.is_selected {
                    rgb(53, 70, 96)
                } else {
                    rgb(24, 29, 48)
                },
            );
            painter.galley(
                seat.label_rect.center() - seat.galley.size() / 2.,
                Arc::clone(&seat.galley),
                rgb(216, 224, 241),
            );
            if hit.clicked() {
                picked = Some((seat.identity.clone(), seat.name.clone()));
            }
        }
    };

    painter.add(egui::Shape::Mesh(Arc::clone(&static_layers.backdrop)));
    painter.add(egui::Shape::Mesh(Arc::clone(&seat_layers.back_blocks)));
    draw_labels(true);
    painter.add(egui::Shape::Mesh(Arc::clone(&static_layers.firepit_back)));
    painter.add(egui::Shape::Mesh(Arc::clone(&dynamic_layers.flames)));
    painter.add(egui::Shape::Mesh(Arc::clone(&static_layers.firepit_front)));
    painter.add(egui::Shape::Mesh(Arc::clone(&dynamic_layers.embers)));
    painter.add(egui::Shape::Mesh(Arc::clone(&seat_layers.front_blocks)));
    draw_labels(false);

    let minimized = ui.input(|i| i.viewport().minimized == Some(true));
    if !minimized {
        let next_step = (step + 1) as f64 / SCENE_FPS;
        let wait = (next_step - time).clamp(0.001, 1. / SCENE_FPS);
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f64(wait));
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined_data(room_id: &str) -> Data {
        let mut data = Data::default();
        data.campfire.status = Some(Status {
            enabled: true,
            room: Some(Room {
                id: room_id.into(),
                joined: true,
                welcome: "Welcome".into(),
                seats: vec![Seat {
                    identity: Identity {
                        machine: "m1".into(),
                        resident: None,
                    },
                    name: "Human".into(),
                    position: 0,
                }],
                messages: Vec::new(),
                next_after: 0,
                more: false,
            }),
        });
        data
    }

    #[test]
    fn background_refresh_keeps_campfire_controls_available() {
        let mut fire = Campfire {
            status: Some(Status {
                enabled: true,
                room: None,
            }),
            ..Default::default()
        };
        assert!(fire.controls_available());
        fire.inflight = Some(RequestKind::Refresh);
        assert!(fire.controls_available());

        fire.inflight = Some(RequestKind::Mutation);
        assert!(!fire.controls_available());
        fire.inflight = None;
        assert!(fire.controls_available());
    }

    #[test]
    fn enter_sends_and_shift_enter_inserts_newline() {
        let ctx = egui::Context::default();
        let mut data = joined_data("room-1");
        data.campfire.draft = "Hello".into();

        // First frame establishes editor ID and focuses it.
        let mut actions = Vec::new();
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(600., 500.))),
                ..Default::default()
            },
            |ui| {
                panel(ui, &mut data, &mut actions);
                let editor_id = egui::Id::new(("campfire-composer", "room-1"));
                ui.memory_mut(|m| m.request_focus(editor_id));
            },
        );
        assert!(actions.is_empty());

        let key_press = |modifiers| {
            [true, false]
                .into_iter()
                .map(move |pressed| egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: Some(egui::Key::Enter),
                    pressed,
                    repeat: false,
                    modifiers,
                })
                .collect::<Vec<_>>()
        };

        // Shift+Enter inserts a newline and does not send.
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(600., 500.))),
                events: key_press(egui::Modifiers::SHIFT),
                ..Default::default()
            },
            |ui| panel(ui, &mut data, &mut actions),
        );
        assert!(actions.is_empty());
        assert!(data.campfire.draft.contains('\n'));

        // Plain Enter sends the message.
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(600., 500.))),
                events: key_press(egui::Modifiers::NONE),
                ..Default::default()
            },
            |ui| panel(ui, &mut data, &mut actions),
        );
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], Action::Campfire(Event::Send)));
    }

    #[test]
    fn whitespace_and_oversized_drafts_do_not_send_on_enter() {
        let ctx = egui::Context::default();
        let mut data = joined_data("room-2");
        let run_enter = |data: &mut Data| {
            let mut actions = Vec::new();
            for events in [
                vec![],
                vec![egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: Some(egui::Key::Enter),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            ] {
                let _ = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(600., 500.))),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        panel(ui, data, &mut actions);
                        let editor_id = egui::Id::new(("campfire-composer", "room-2"));
                        ui.memory_mut(|m| m.request_focus(editor_id));
                    },
                );
            }
            actions
        };

        data.campfire.draft = "   \n  ".into();
        assert!(run_enter(&mut data).is_empty());

        data.campfire.draft = "a".repeat(MAX_BODY_BYTES + 1);
        assert!(run_enter(&mut data).is_empty());
    }

    #[test]
    fn scene_caches_static_and_dynamic_layers_and_pauses_when_minimized() {
        let ctx = egui::Context::default();
        let mut data = joined_data("room-3");
        let run = |data: &mut Data, time: f64, minimized: bool| {
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(600., 500.))),
                time: Some(time),
                ..Default::default()
            };
            raw.viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .minimized = Some(minimized);
            let mut actions = Vec::new();
            ctx.run_ui(raw, |ui| panel(ui, data, &mut actions))
        };

        let out1 = run(&mut data, 1.00, false);
        let static_ptr = Arc::as_ptr(
            &data
                .campfire
                .scene_cache
                .static_layers
                .as_ref()
                .unwrap()
                .backdrop,
        );
        let flame_ptr1 = Arc::as_ptr(
            &data
                .campfire
                .scene_cache
                .dynamic_layers
                .as_ref()
                .unwrap()
                .flames,
        );
        assert!(
            out1.viewport_output[&egui::ViewportId::ROOT].repaint_delay < Duration::from_secs(1)
        );

        // Same 1/18s step reuses both static and dynamic meshes.
        let _ = run(&mut data, 1.01, false);
        assert_eq!(
            static_ptr,
            Arc::as_ptr(
                &data
                    .campfire
                    .scene_cache
                    .static_layers
                    .as_ref()
                    .unwrap()
                    .backdrop
            )
        );
        assert_eq!(
            flame_ptr1,
            Arc::as_ptr(
                &data
                    .campfire
                    .scene_cache
                    .dynamic_layers
                    .as_ref()
                    .unwrap()
                    .flames
            )
        );

        // Next 1/18s step keeps static backdrop cached while advancing flames.
        let _ = run(&mut data, 1.10, false);
        assert_eq!(
            static_ptr,
            Arc::as_ptr(
                &data
                    .campfire
                    .scene_cache
                    .static_layers
                    .as_ref()
                    .unwrap()
                    .backdrop
            )
        );
        assert_ne!(
            flame_ptr1,
            Arc::as_ptr(
                &data
                    .campfire
                    .scene_cache
                    .dynamic_layers
                    .as_ref()
                    .unwrap()
                    .flames
            )
        );

        // Minimized window does not schedule an 18 FPS animation repaint.
        let out_min = run(&mut data, 1.20, true);
        assert_eq!(
            out_min.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            Duration::MAX
        );
    }

    #[test]
    fn normalized_snapshot_ignores_empty_message_pages() {
        let with_msg = json!({
            "enabled": true,
            "room": {
                "id": "r1",
                "joined": true,
                "welcome": "hi",
                "seats": [],
                "messages": [{"name": "A", "body": "hello"}],
                "next_after": 1,
                "more": false
            }
        });
        let without_msg = json!({
            "enabled": true,
            "room": {
                "id": "r1",
                "joined": true,
                "welcome": "hi",
                "seats": [],
                "messages": [],
                "next_after": 1,
                "more": false
            }
        });
        assert_eq!(
            normalized_snapshot(&with_msg),
            normalized_snapshot(&without_msg)
        );
    }

    #[test]
    fn pending_send_shows_retry_and_discard_after_failure_and_keeps_draft() {
        let ctx = egui::Context::default();
        let mut data = joined_data("room-4");
        data.campfire.draft = "Hello fire".into();
        data.campfire.pending = Some(PendingSend {
            room_id: "room-4".into(),
            id: "a".repeat(64),
            body: "Hello fire".into(),
            in_flight: false,
        });
        data.campfire.operation_error = Some("Temporary failure".into());

        let mut actions = Vec::new();
        let out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(600., 500.))),
                ..Default::default()
            },
            |ui| panel(ui, &mut data, &mut actions),
        );
        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t == "Retry same message"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "Discard"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "Send"), "{texts:?}");
    }
}
