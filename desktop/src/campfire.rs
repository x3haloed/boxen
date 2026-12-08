use crate::{Action, Data, Desktop, client::Update, model::Pane};
use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2, pos2, vec2};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Hash)]
struct Identity {
    machine: String,
    resident: Option<String>,
}

#[derive(Deserialize)]
struct Seat {
    identity: Identity,
    name: String,
    position: usize,
}

#[derive(Deserialize)]
struct Post {
    author: Option<Identity>,
    arrival: Option<Identity>,
    name: String,
    body: String,
}

#[derive(Deserialize)]
struct Room {
    id: String,
    joined: bool,
    welcome: String,
    seats: Vec<Seat>,
    messages: Vec<Post>,
    next_after: usize,
    more: bool,
}

#[derive(Deserialize)]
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
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Refresh,
    Mutation,
}

#[derive(Default)]
pub(crate) struct Campfire {
    status: Option<Status>,
    inflight: Option<RequestKind>,
    due: Option<Instant>,
    error: Option<String>,
    operation_error: Option<String>,
    queued: Option<Value>,
    selected: Option<(Identity, String)>,
    draft: String,
    pending: Option<Value>,
    transcript: Vec<Post>,
    participants: Vec<(Identity, String)>,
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

    fn can_mutate(&self) -> bool {
        self.inflight != Some(RequestKind::Mutation) && self.queued.is_none()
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
        if self.ready
            && self
                .data
                .campfire
                .due
                .is_none_or(|due| Instant::now() >= due)
        {
            self.campfire_request(json!({"action":"status"}));
        }
        if let Some(due) = self.data.campfire.due {
            self.bus
                .ctx
                .request_repaint_after(due.saturating_duration_since(Instant::now()));
        }
    }

    pub(crate) fn campfire_event(&mut self, event: Event) {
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
        let request = match event {
            Event::Open => json!({"action":"status"}),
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
                if fire
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending["room_id"] != room_id)
                {
                    fire.pending = None;
                }
                let request = fire.pending.clone().unwrap_or_else(|| {
                    json!({
                        "action":"send", "room_id":room_id, "id":crate::new_id(), "body":fire.draft,
                    })
                });
                fire.pending = Some(request.clone());
                request
            }
        };
        if fire.inflight == Some(RequestKind::Refresh) && request["action"] != "status" {
            fire.queued = Some(request);
        } else {
            self.campfire_request(request);
        }
    }

    fn campfire_request(&mut self, mut args: Value) {
        let fire = &mut self.data.campfire;
        let Some(client) = self
            .client
            .clone()
            .filter(|_| self.ready && fire.inflight.is_none())
        else {
            return;
        };
        if let Some(room) = fire.room() {
            if args["room_id"].is_null() {
                args["room_id"] = json!(room.id);
            }
            args["after"] = json!(room.next_after);
        }
        let action = args["action"].as_str().unwrap_or("status").to_owned();
        fire.inflight = Some(if action == "status" {
            RequestKind::Refresh
        } else {
            RequestKind::Mutation
        });
        fire.due = None;
        let publisher = self.bus.publisher();
        std::thread::spawn(move || {
            let result = client.operation(&client.local(), json!({"op":"campfire","args":args}));
            publisher.send(Update::Campfire(action, result));
        });
    }

    pub(crate) fn campfire_received(&mut self, action: String, result: Result<Value, String>) {
        let fire = &mut self.data.campfire;
        fire.inflight = None;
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
                    && pending["body"] == fire.draft
                {
                    fire.draft.clear();
                }
                if status.room.as_ref().map(|room| &room.id) != fire.room().map(|room| &room.id) {
                    fire.selected = None;
                    fire.transcript.clear();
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
                }
                fire.due = Some(
                    Instant::now()
                        + match &status.room {
                            Some(room) if room.more => Duration::ZERO,
                            Some(_) => Duration::from_millis(900),
                            None => Duration::from_secs(4),
                        },
                );
                fire.status = Some(status);
            }
            Err(error) => {
                if action == "status" {
                    fire.error = Some(error);
                } else {
                    fire.operation_error = Some(error);
                }
                fire.due = Some(Instant::now() + Duration::from_secs(4));
            }
        }
        if let Some(request) = fire.queued.take() {
            self.campfire_request(request);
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
        ui.colored_label(Color32::LIGHT_RED, error);
    }
    let Some(room) = fire.status.as_ref().and_then(|status| status.room.as_ref()) else {
        ui.weak(if enabled {
            "The clearing is empty."
        } else if fire.status.is_none() && fire.inflight.is_some() {
            "Checking campfire mode…"
        } else {
            "Campfire mode is off."
        });
        return;
    };

    let height = (ui.available_height() * 0.46).clamp(108., 360.);
    if let Some(seat) = scene(
        ui,
        height,
        &room.seats,
        fire.selected.as_ref().map(|(id, _)| id),
    ) {
        fire.selected = Some((seat.identity.clone(), seat.name.clone()));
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
    let transcript_height = (ui.available_height() - 62.).max(38.);
    egui::ScrollArea::vertical()
        .id_salt((&room.id, fire.selected.as_ref().map(|(id, _)| id)))
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .max_height(transcript_height)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for post in &fire.transcript {
                if fire.selected.as_ref().is_some_and(|(id, _)| {
                    post.author.as_ref() != Some(id) && post.arrival.as_ref() != Some(id)
                }) {
                    continue;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&post.name);
                    ui.label(&post.body);
                });
            }
        });
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 85.).max(40.);
        ui.add(
            egui::TextEdit::multiline(&mut fire.draft)
                .hint_text("Share something…")
                .desired_width(width)
                .desired_rows(2),
        );
        if ui
            .add_enabled(
                available && (!fire.draft.is_empty() || fire.pending.is_some()),
                egui::Button::new(if fire.pending.is_some() {
                    "Retry send"
                } else {
                    "Send"
                }),
            )
            .clicked()
        {
            actions.push(Action::Campfire(Event::Send));
        }
    });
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
    fn face(&self, painter: &egui::Painter, vertices: &[Point], color: Color32) {
        painter.add(egui::Shape::convex_polygon(
            vertices.iter().map(|p| self.project(*p)).collect(),
            color,
            Stroke::NONE,
        ));
    }
    fn block(
        &self,
        painter: &egui::Painter,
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
            painter,
            &[e, c, Point(c.0, y, c.2), Point(e.0, y, e.2)],
            palette[1],
        );
        let side = if x > 0. { (a, e) } else { (b, c) };
        self.face(
            painter,
            &[
                side.0,
                side.1,
                Point(side.1.0, y, side.1.2),
                Point(side.0.0, y, side.0.2),
            ],
            palette[2],
        );
        self.face(painter, &[a, b, c, e], palette[0]);
    }
}

fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn scene<'a>(
    ui: &mut egui::Ui,
    height: f32,
    seats: &'a [Seat],
    selected: Option<&Identity>,
) -> Option<&'a Seat> {
    use std::f32::consts::{FRAC_PI_4, TAU};
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 3., rgb(17, 19, 34));
    let scale = (rect.width() / 11.).min(rect.height() / 4.6);
    let farthest = seats.iter().map(|s| s.position / 8).max().unwrap_or(0);
    let s = Scene {
        center: rect.center() + vec2(0., rect.height() * 0.12),
        scale: scale / (1. + farthest as f32 * 0.35),
    };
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

    for row in 0..10 {
        let top = rect.top() + rect.height() * row as f32 / 10.;
        let bottom = rect.top() + rect.height() * (row + 1) as f32 / 10.;
        painter.rect_filled(
            Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), bottom)),
            0.,
            rgb(23 - row, 26 - row, 48 - 2 * row),
        );
    }
    s.face(
        &painter,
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
                painter.rect_filled(Rect::from_min_size(dot, vec2(1., 1.)), 0., rgb(43, 43, 61));
            }
        }
    }
    let mut picked = None;
    let mut draw_seat = |seat: &'a Seat, point: Point| {
        let is_selected = selected == Some(&seat.identity);
        let seam = if is_selected {
            rgb(208, 247, 255)
        } else {
            rgb(83, 184, 217)
        };
        s.block(
            &painter,
            point,
            vec2(0.47, 0.40),
            0.34,
            [rgb(48, 50, 73), rgb(32, 33, 48), rgb(25, 27, 40)],
        );
        let Point(x, _, z) = point;
        s.block(
            &painter,
            Point(x, 0.34, z),
            vec2(0.47, 0.40),
            0.06,
            [seam, seam, rgb(47, 101, 142)],
        );
        s.block(
            &painter,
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
        let label = Rect::from_center_size(
            pos - vec2(0., galley.size().y * 0.5),
            galley.size() + vec2(8., 3.),
        );
        let zone = label.union(Rect::from_center_size(
            s.project(Point(x, 0.35, z)),
            vec2(s.scale, s.scale * 0.70),
        ));
        let hit = ui.interact(
            zone.intersect(rect),
            response.id.with(&seat.identity),
            egui::Sense::click(),
        );
        hit.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &seat.name));
        painter.rect_filled(
            label,
            2.,
            if hit.hovered() || is_selected {
                rgb(53, 70, 96)
            } else {
                rgb(24, 29, 48)
            },
        );
        painter.galley(
            label.center() - galley.size() / 2.,
            galley,
            rgb(216, 224, 241),
        );
        if hit.clicked() {
            picked = Some(seat);
        }
    };
    let front = places.partition_point(|(_, p)| p.2 < 0.);
    for &(seat, p) in &places[..front] {
        draw_seat(seat, p);
    }

    for i in 0..3 {
        let radius = 1.48 - i as f32 * 0.24;
        let glow: Vec<_> = (0..12)
            .map(|point| {
                let a = point as f32 * TAU / 12.;
                Point(radius * a.cos(), 0., radius * a.sin())
            })
            .collect();
        s.face(
            &painter,
            &glow,
            [rgb(61, 43, 47), rgb(81, 49, 45), rgb(107, 57, 43)][i],
        );
    }
    let stones = [rgb(82, 65, 69), rgb(57, 46, 57), rgb(42, 38, 52)];
    let stone = |i: usize| {
        let a = i as f32 * TAU / 12.;
        s.block(
            &painter,
            Point(0.78 * a.cos(), 0., 0.78 * a.sin()),
            vec2(0.17, 0.15),
            0.14 + (i % 3) as f32 * 0.035,
            stones,
        );
    };
    for i in 7..12 {
        stone(i);
    }
    s.block(
        &painter,
        Point(0., 0.06, 0.),
        vec2(0.59, 0.15),
        0.10,
        [rgb(140, 70, 38), rgb(87, 43, 38), rgb(106, 53, 34)],
    );
    let time = ui.input(|i| i.time) as f32;
    let frame = (time * 18.).floor() / 18.;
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
            (frame * (5. + i as f32)).sin() * 0.21,
            (1.40 - i as f32 * 0.24) * (1. + 0.15 * (frame * 11. + i as f32).sin()),
            0.05,
        );
        let left = Point(-width, 0.14, -0.05);
        let right = Point(width, 0.14, -0.05);
        let near = Point(0., 0.12, 0.34 - i as f32 * 0.035);
        s.face(&painter, &[left, near, tip], colors[0]);
        s.face(&painter, &[near, right, tip], colors[1]);
    }
    for i in 0..=6 {
        stone(i);
    }
    for i in 0..11 {
        let life = (frame * (0.50 + i as f32 * 0.018) + i as f32 * 0.19).fract();
        let x = (i as f32 * 2.4).sin() * life * 1.15;
        let pixel = s.project(Point(x, 0.34 + life * 2.4, -0.16));
        let alpha = ((1. - life) * 240.) as u8;
        painter.rect_filled(
            Rect::from_min_size(pixel, Vec2::splat(if i % 3 == 0 { 3. } else { 2. })),
            0.,
            Color32::from_rgba_unmultiplied(255, 178, 83, alpha),
        );
    }
    for &(seat, p) in &places[front..] {
        draw_seat(seat, p);
    }
    ui.ctx().request_repaint_after(Duration::from_millis(55));
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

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

        fire.queued = Some(json!({"action":"join"}));
        assert!(!fire.controls_available());
        fire.queued = None;
        fire.inflight = Some(RequestKind::Mutation);
        assert!(!fire.controls_available());
        fire.inflight = None;
        assert!(fire.controls_available());
    }
}
