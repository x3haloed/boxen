//! Resident access and status projections of the existing authenticated APIs.
use crate::{
    Action, Data,
    model::{Destination, ThreadKey},
};
use eframe::egui::{self, Color32, RichText};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signal {
    Healthy,
    Running,
    Failed,
    Unknown,
}
impl Signal {
    fn color(self) -> Color32 {
        match self {
            Self::Healthy => Color32::from_rgb(102, 192, 137),
            Self::Running => Color32::from_rgb(105, 176, 236),
            Self::Failed => Color32::from_rgb(235, 112, 110),
            Self::Unknown => Color32::GRAY,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Healthy => "Available",
            Self::Running => "Running",
            Self::Failed => "Failed",
            Self::Unknown => "Status unavailable",
        }
    }
}
#[derive(Clone)]
struct Activity {
    id: String,
    status: String,
    at: u64,
}
#[derive(Default)]
struct Peer {
    residents: Vec<Value>,
    definitions: HashMap<String, String>,
    incidents: Vec<Value>,
    latest: HashMap<String, Activity>,
    histories: HashMap<String, Vec<Value>>,
    history_index: HashMap<String, crate::model::RunIndex>,
    metadata_error: Option<String>,
    runs_error: Option<String>,
    loaded: bool,
}
#[derive(Default)]
pub struct State {
    peers: HashMap<String, Peer>,
}
impl State {
    pub fn resident(&self, key: &ThreadKey) -> Option<&Value> {
        self.peers
            .get(&key.peer)?
            .residents
            .iter()
            .find(|r| r["id"] == key.id)
    }
    pub fn history(&self, key: &ThreadKey) -> Option<&[Value]> {
        let p = self.peers.get(&key.peer)?;
        let thread = p
            .residents
            .iter()
            .find(|r| r["id"] == key.id)
            .and_then(|r| r["thread_id"].as_str())
            .unwrap_or(&key.id);
        if !p.loaded {
            return None;
        }
        Some(
            p.histories
                .get(thread)
                .map(Vec::as_slice)
                .unwrap_or_default(),
        )
    }
    pub fn active_runs(&self) -> impl Iterator<Item = (ThreadKey, &Value)> {
        self.peers.iter().flat_map(|(peer, state)| {
            state
                .residents
                .iter()
                .filter_map(|resident| {
                    let id = resident["id"].as_str()?;
                    let thread = resident["thread_id"].as_str().unwrap_or(id);
                    let runs = state.histories.get(thread)?;
                    let index = state.history_index.get(thread)?;
                    (!index.active.is_empty()).then_some((id, runs, index))
                })
                .flat_map(move |(id, runs, index)| {
                    index.active.iter().filter_map(move |&i| {
                        Some((
                            ThreadKey {
                                peer: peer.clone(),
                                id: id.into(),
                            },
                            runs.get(i)?,
                        ))
                    })
                })
        })
    }

    pub fn error(&self, key: &ThreadKey) -> Option<&str> {
        let p = self.peers.get(&key.peer)?;
        p.runs_error.as_deref().or(p.metadata_error.as_deref())
    }

    pub fn setting_saved(&mut self, key: &ThreadKey, updated: &Value) {
        if let Some(p) = self.peers.get_mut(&key.peer)
            && let Some(row) = p.residents.iter_mut().find(|r| r["id"] == key.id)
            && updated["revision"].as_u64() >= row["revision"].as_u64()
        {
            row["access"] = updated["access"].clone();
            row["reasoning_effort"] = updated["reasoning_effort"].clone();
            row["revision"] = updated["revision"].clone();
        }
    }
    pub fn metadata(
        &mut self,
        peer: &str,
        residents: &Result<Vec<Value>, String>,
        definitions: Result<Value, String>,
        health: Result<Value, String>,
    ) {
        let p = self.peers.entry(peer.into()).or_default();
        match residents {
            Ok(rows) => {
                let mut refreshed = rows.clone();
                for r in &mut refreshed {
                    if let Some(old) = p.residents.iter().find(|o| {
                        o["id"] == r["id"] && o["revision"].as_u64() > r["revision"].as_u64()
                    }) {
                        *r = old.clone();
                    }
                }
                p.residents = refreshed;
                p.metadata_error = None;
            }
            Err(e) => p.metadata_error = Some(e.clone()),
        }
        if let Ok(v) = definitions {
            p.definitions = v["definitions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| Some((r["id"].as_str()?.into(), r["name"].as_str()?.into())))
                .collect();
        }
        // Optional enrichment: older daemons may not expose inference health.
        p.incidents = health
            .ok()
            .and_then(|v| v["incidents"].as_array().cloned())
            .unwrap_or_default();
    }
    pub fn activity(&mut self, peer: &str, result: &Result<Vec<Value>, String>) {
        let p = self.peers.entry(peer.into()).or_default();
        let runs = match result {
            Ok(v) => v,
            Err(e) => {
                p.runs_error = Some(e.clone());
                return;
            }
        };
        p.loaded = true;
        p.runs_error = None;
        p.latest.clear();
        p.histories.clear();
        p.history_index.clear();
        let identities: std::collections::HashSet<&str> = runs
            .iter()
            .filter(|r| {
                !r["record"]["resident"].is_null() || r["record"]["spec"]["resident_id"].is_string()
            })
            .filter_map(|r| r["record"]["spec"]["thread_id"].as_str())
            .chain(
                p.residents
                    .iter()
                    .filter_map(|r| r["thread_id"].as_str().or_else(|| r["id"].as_str())),
            )
            .collect();
        for r in runs {
            if let Some(thread) = r["record"]["spec"]["thread_id"]
                .as_str()
                .filter(|t| identities.contains(t))
            {
                // Catalog metadata only; original input and output arrive through retained-event replay.
                let compact = serde_json::json!({"record":{"spec":{"id":r["record"]["spec"]["id"],"thread_id":thread,"backend":r["record"]["spec"]["backend"]},"created_at":r["record"]["created_at"],"resident_activation":!r["record"]["resident"].is_null() || r["record"]["spec"]["resident_id"].is_string(),"mailbox":{"reason":r["record"]["mailbox"]["reason"]},"transcript_import":r["record"]["transcript_import"],"imported":r["record"]["imported"]},"status":r["status"],"last_seq":r["last_seq"]});
                p.histories.entry(thread.into()).or_default().push(compact);
            }
        }
        for (thread, history) in &mut p.histories {
            history.sort_by_key(|r| {
                (
                    r["record"]["created_at"].as_u64().unwrap_or(0),
                    r["record"]["spec"]["id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                )
            });
            p.history_index.insert(
                thread.clone(),
                crate::model::RunIndex::from_runs(peer, history),
            );
        }

        for r in runs {
            if !r["record"]["transcript_import"].is_null() || !r["record"]["imported"].is_null() {
                continue;
            }
            let Some(id) = r["record"]["spec"]["resident_id"]
                .as_str()
                .or_else(|| r["record"]["resident"]["id"].as_str())
            else {
                continue;
            };
            let a = Activity {
                id: r["record"]["spec"]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .into(),
                status: r["status"].as_str().unwrap_or("unknown").into(),
                at: r["record"]["created_at"].as_u64().unwrap_or(0),
            };
            let replace = p
                .latest
                .get(id)
                .is_none_or(|old| (a.at, &a.id) > (old.at, &old.id));
            if replace {
                p.latest.insert(id.into(), a);
            }
        }
    }
}
fn status(p: &Peer, id: &str) -> (Signal, String, String) {
    if let Some(error) = &p.metadata_error {
        return (Signal::Unknown, "Machine unavailable".into(), error.clone());
    }
    if let Some(error) = &p.runs_error {
        return (
            Signal::Unknown,
            "Activity unavailable".into(),
            error.clone(),
        );
    }
    if !p.loaded {
        return (Signal::Unknown, "Checking status…".into(), String::new());
    }
    let Some(a) = p.latest.get(id) else {
        return (
            Signal::Healthy,
            "Ready · no activations yet".into(),
            "No accepted activation has been observed.".into(),
        );
    };
    let (signal, text) = match a.status.as_str() {
        "completed" => (Signal::Healthy, "Idle"),
        "cancelled" => (Signal::Healthy, "Idle · cancelled"),
        "failed" => (Signal::Failed, "Failed"),
        "interrupted" => (Signal::Failed, "Interrupted"),
        "starting" => (Signal::Running, "Starting…"),
        "running" => (Signal::Running, "Running"),
        "waiting" => (Signal::Running, "Input"),
        "cancelling" => (Signal::Running, "Cancelling…"),
        _ => (Signal::Unknown, "Status unavailable"),
    };
    let incident = p
        .incidents
        .iter()
        .find(|v| v["last_run_id"] == a.id && v["active"] == true);
    let text = if signal == Signal::Failed {
        incident
            .and_then(|i| i["http_status"].as_u64())
            .map(|code| format!("Interrupted · HTTP {code}"))
            .unwrap_or(text.into())
    } else {
        text.into()
    };
    let detail = format!(
        "Run: {}\nLast activation: {}\n{}",
        a.id,
        a.status,
        incident
            .and_then(|i| i["description"].as_str())
            .unwrap_or(text.as_str())
    );
    (signal, text, detail)
}
struct Group<'a> {
    name: String,
    definition: Option<String>,
    residents: Vec<&'a Value>,
}
fn groups(p: &Peer, include_promoted_threads: bool) -> Vec<Group<'_>> {
    let mut classes: BTreeMap<String, Group<'_>> = BTreeMap::new();
    let mut out = vec![];
    for r in &p.residents {
        let mut definition = r["definition"]["id"].as_str();
        if definition.is_none() && include_promoted_threads {
            definition = promoted_thread_definition(p, r);
        }
        if let Some(id) = definition {
            classes
                .entry(id.into())
                .or_insert_with(|| Group {
                    name: p.definitions.get(id).cloned().unwrap_or_else(|| {
                        format!("Class {}", id.chars().take(8).collect::<String>())
                    }),
                    definition: Some(id.into()),
                    residents: vec![],
                })
                .residents
                .push(r);
        } else {
            out.push(Group {
                name: r["name"].as_str().unwrap_or("Resident").into(),
                definition: None,
                residents: vec![r],
            });
        }
    }
    out.extend(classes.into_values());
    for g in &mut out {
        g.residents.sort_by_key(|r| {
            (
                r["name"].as_str().unwrap_or_default(),
                r["id"].as_str().unwrap_or_default(),
            )
        });
    }
    out.sort_by_key(|g| (g.name.to_lowercase(), g.definition.clone()));
    out
}
// Earlier threaded residents were promoted with a generated name and
// kept promotion provenance instead of a definition association.
fn promoted_thread_definition<'a>(peer: &'a Peer, resident: &Value) -> Option<&'a str> {
    if resident["promoted"] != true {
        return None;
    }
    let (name, suffix) = resident["name"].as_str()?.rsplit_once('~')?;
    if resident["id"].as_str()? != suffix {
        return None;
    }
    let mut matches = peer.definitions.iter().filter(|(_, label)| label.as_str() == name);
    let (id, _) = matches.next()?;
    matches.next().is_none().then_some(id.as_str())
}

fn aggregate(signals: &[Signal]) -> Signal {
    if signals.contains(&Signal::Failed) {
        Signal::Failed
    } else if signals.contains(&Signal::Unknown) {
        Signal::Unknown
    } else if signals.contains(&Signal::Running) {
        Signal::Running
    } else {
        Signal::Healthy
    }
}
fn row(
    ui: &mut egui::Ui,
    name: &str,
    line: &str,
    signal: Signal,
    detail: &str,
    interactive: bool,
) -> (bool, bool) {
    let mut clicked = false;
    let mut double_clicked = false;
    ui.horizontal(|ui| {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(10., 10.), egui::Sense::hover());
        ui.painter()
            .circle_filled(rect.center(), 3.5, signal.color());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, true, signal.label())
        });
        response.on_hover_text(signal.label());
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.;
            ui.set_max_width((ui.available_width() - 65.).max(1.));
            let sense = if interactive {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            };
            let response = ui.add(egui::Label::new(name).truncate().sense(sense));
            if interactive {
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name)
                });
            }
            clicked |= response.clicked();
            double_clicked |= response.double_clicked();
            response.on_hover_text(detail);
            let response = ui.add(
                egui::Label::new(RichText::new(line).small().weak())
                    .truncate()
                    .sense(sense),
            );
            clicked |= response.clicked();
            double_clicked |= response.double_clicked();
            response.on_hover_text(detail);
        });
    });
    (clicked, double_clicked)
}
pub fn watchlist(
    ui: &mut egui::Ui,
    data: &Data,
    destinations: &[Destination],
    query: &str,
    actions: &mut Vec<Action>,
) {
    ui.label(RichText::new("RESIDENTS").monospace().small().weak());
    for destination in destinations {
        let Some(peer) = data.agents.peers.get(&destination.key) else {
            continue;
        };
        for group in groups(peer, true) {
            if let Some(id) = &group.definition {
                ui.push_id(("resident-family", &destination.key, id), |ui| {
                    watch_family(ui, data, destination, peer, &group, Some(query), actions);
                });
            } else if group.name.to_lowercase().contains(query) {
                watch_resident(ui, data, destination, peer, group.residents[0], actions);
            }
        }
    }

    ui.label(RichText::new("DEFINITIONS").monospace().small().weak());
    for destination in destinations {
        let Some(peer) = data.agents.peers.get(&destination.key) else {
            continue;
        };
        let classes = groups(peer, false);
        let mut definitions: BTreeMap<_, _> = peer
            .definitions
            .iter()
            .map(|(id, name)| (id.as_str(), (name.as_str(), Vec::new())))
            .collect();
        for class in &classes {
            if let Some(id) = class.definition.as_deref() {
                definitions.insert(id, (class.name.as_str(), class.residents.clone()));
            }
        }
        let mut definitions: Vec<_> = definitions.into_iter().collect();
        definitions.sort_by_key(|(id, (name, _))| (name.to_lowercase(), *id));
        for (id, (name, residents)) in definitions {
            if !name.to_lowercase().contains(query) {
                continue;
            }
            ui.push_id(("definition", &destination.key, id), |ui| {
                let group = Group {
                    name: name.to_owned(),
                    definition: Some(id.to_owned()),
                    residents,
                };
                watch_family(ui, data, destination, peer, &group, None, actions);
            });
        }
    }
}

fn watch_family(
    ui: &mut egui::Ui,
    data: &Data,
    destination: &Destination,
    peer: &Peer,
    group: &Group<'_>,
    resident_filter: Option<&str>,
    actions: &mut Vec<Action>,
) {
    let query = resident_filter.unwrap_or_default();
    let residents = &group.residents;
    let matches_name = group.name.to_lowercase().contains(query);
    let visible: Vec<_> = residents
        .iter()
        .copied()
        .filter(|resident| {
            matches_name
                || resident["name"].as_str().is_some_and(|name| name.to_lowercase().contains(query))
        })
        .collect();
    if !matches_name && visible.is_empty() {
        return;
    }
    let signals: Vec<_> = residents
        .iter()
        .map(|r| status(peer, r["id"].as_str().unwrap_or_default()).0)
        .collect();
    let running = signals
        .iter()
        .filter(|&&signal| signal == Signal::Running)
        .count();
    let failed = signals
        .iter()
        .filter(|&&signal| signal == Signal::Failed)
        .count();
    let ready = signals
        .iter()
        .filter(|&&signal| signal == Signal::Healthy)
        .count();
    let unknown = signals
        .iter()
        .filter(|&&signal| signal == Signal::Unknown)
        .count();
    let offline =
        data.errors.contains_key(&destination.key) || peer.metadata_error.is_some();
    let (state, color) = if offline {
        ("unseen".into(), Signal::Unknown.color())
    } else if running > 0 {
        (format!("{running} run"), Signal::Running.color())
    } else if ready > 0 || residents.is_empty() {
        (format!("{ready} idle"), ui.visuals().weak_text_color())
    } else if failed > 0 {
        (format!("{failed} stopped"), Signal::Failed.color())
    } else {
        (format!("{unknown} unseen"), Signal::Unknown.color())
    };
    let expanded = ui.make_persistent_id(("expanded", !query.is_empty()));
    let mut open = ui
        .data(|memory| memory.get_temp::<bool>(expanded))
        .unwrap_or(!matches_name);
    let last = if offline {
        "offline".into()
    } else if failed > 0 {
        format!("{failed} fail")
    } else {
        "—".into()
    };
    let response = crate::watchlist::Row {
        title: &group.name,
        state: &state,
        color,
        last: &last,
        age: "—",
        selected: open,
        muted: offline,
        context: None,
        identity: group.definition.as_deref().map(|definition| {
            crate::marks::Identity::Family { definition }
        }),
    }
    .show_with_disclosure(ui, data, resident_filter.map(|_| open))
    .on_hover_text(format!(
        "{} · {} independent instances",
        destination.label,
        residents.len()
    ));
    if crate::watchlist::opens(ui, &response).is_some() {
        open = !open;
        ui.data_mut(|memory| memory.insert_temp(expanded, open));
    }
    if open {
        ui.indent("instances", |ui| {
            if visible.is_empty() {
                ui.weak("No instances");
            }
            for resident in visible {
                watch_resident(ui, data, destination, peer, resident, actions);
            }
        });
    }
}

fn watch_resident(
    ui: &mut egui::Ui,
    data: &Data,
    destination: &Destination,
    peer: &Peer,
    resident: &Value,
    actions: &mut Vec<Action>,
) {
    let Some(id) = resident["id"].as_str() else {
        return;
    };
    let key = ThreadKey {
        peer: destination.key.clone(),
        id: id.into(),
    };
    let thread = resident["thread_id"].as_str().unwrap_or(id);
    let runs = if peer.loaded {
        peer.histories
            .get(thread)
            .map(Vec::as_slice)
            .unwrap_or_default()
    } else {
        &[]
    };
    let index = peer.loaded.then(|| peer.history_index.get(thread)).flatten();
    let (signal, line, detail) = status(peer, id);
    let offline = data.errors.contains_key(&key.peer) || peer.metadata_error.is_some();
    let event = index.and_then(|idx| crate::watchlist::latest_visible_indexed(data, &idx.tags));
    let last = if offline {
        "offline"
    } else {
        event.as_ref().map_or("—", |event| event.label)
    };
    let text = if offline {
        "unseen".into()
    } else if signal == Signal::Healthy {
        "idle".into()
    } else {
        line.to_lowercase().replace(" · http ", " ")
    };
    let color = if offline {
        Signal::Unknown.color()
    } else if line == "Input" {
        Color32::from_rgb(216, 162, 58)
    } else if signal == Signal::Healthy {
        ui.visuals().weak_text_color()
    } else {
        signal.color()
    };
    let response = ui
        .push_id((&key.peer, &key.id), |ui| {
            crate::watchlist::Row {
                title: resident["name"].as_str().unwrap_or("Resident"),
                state: &text,
                color,
                last,
                age: &event
                    .as_ref()
                    .map(|event| crate::pulse::age(event.at))
                    .or_else(|| {
                        index
                            .and_then(|idx| idx.max_created_at)
                            .map(|at| format!("~{}", crate::pulse::age(at)))
                    })
                    .unwrap_or_else(|| "—".into()),
                selected: data.selected_thread.as_ref() == Some(&key),
                muted: offline,
                context: Some((&key, runs)),
                identity: Some(crate::marks::Identity::Agent {
                    resident: id,
                    definition: resident["definition"]["id"].as_str(),
                }),
            }
            .show(ui, data)
        })
        .inner
        .on_hover_text(format!(
            "{}
{detail}",
            destination.label
        ));
    if let Some(pin) = crate::watchlist::opens(ui, &response) {
        actions.push(Action::OpenChat(key, pin));
    }
}

pub fn panel(ui: &mut egui::Ui, data: &Data, actions: &mut Vec<Action>) {
    egui::ScrollArea::vertical()
        .id_salt("agents-list")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut any = false;
            for destination in &data.saved.destinations {
                let Some(p) = data.agents.peers.get(&destination.key) else {
                    ui.weak(format!("{} · connecting…", destination.label));
                    continue;
                };
                let list = groups(p, false);
                if list.is_empty() {
                    if let Some(e) = &p.metadata_error {
                        ui.weak(format!("{} · unavailable", destination.label)).on_hover_text(e);
                    }
                    continue;
                }
                any = true;
                for g in list {
                    if let Some(definition) = g.definition {
                        let signals: Vec<_> = g.residents.iter()
                            .map(|r| status(p, r["id"].as_str().unwrap_or_default()).0).collect();
                        let running = signals.iter().filter(|s| **s == Signal::Running).count();
                        let failed = signals.iter().filter(|s| **s == Signal::Failed).count();
                        let unknown = signals.iter().filter(|s| **s == Signal::Unknown).count();
                        let line = if unknown == signals.len() {
                            format!("{} instances · unavailable", signals.len())
                        } else {
                            let mut text = format!("{} instances · {running} running · {failed} failed", signals.len());
                            if unknown > 0 {text.push_str(&format!(" · {unknown} unavailable"));}
                            text
                        };
                        let mut clicked = false;
                        let mut header = egui::collapsing_header::CollapsingState::load_with_default_open(
                            ui.ctx(), egui::Id::new(("agent-class", &destination.key, &definition)), false,
                        ).show_header(ui, |ui| {
                            let detail = format!("{}\nClass: {definition}\n{unknown} instances with unavailable status", destination.label);
                            clicked = row(ui, &g.name, &line, aggregate(&signals), &detail,true).0;
                        });
                        if clicked {header.toggle();}
                        header.body(|ui| {
                            for r in g.residents {resident_row(ui, p, r, destination, &data.model_catalogs, actions);}
                        });
                    } else {
                        resident_row(ui, p, g.residents[0], destination, &data.model_catalogs, actions);
                    }
                }
            }
            if !any {ui.weak("No residents discovered yet.");}
        });
}
fn resident_row(
    ui: &mut egui::Ui,
    p: &Peer,
    r: &Value,
    dest: &Destination,
    catalogs: &crate::model_catalogs::Catalogs,
    actions: &mut Vec<Action>,
) {
    let id = r["id"].as_str().unwrap_or_default();
    let (signal, line, detail) = status(p, id);
    let detail = format!(
        "{}\nResident: {id}\n{} · {}\n{detail}",
        dest.label,
        r["backend"].as_str().unwrap_or_default(),
        r["model"].as_str().unwrap_or_default()
    );
    let key = ThreadKey {
        peer: dest.key.clone(),
        id: id.into(),
    };
    ui.horizontal(|ui| {
        let (clicked, pin) = row(
            ui,
            r["name"].as_str().unwrap_or("Resident"),
            &format!("{line} · {}", dest.label),
            signal,
            &detail,
            true,
        );
        if clicked || pin {
            actions.push(Action::OpenChat(key.clone(), pin));
        }
        let hover_id = ui.id().with(("activity-hover", id));
        let was_hovered = ui
            .ctx()
            .data_mut(|d| d.get_temp::<bool>(hover_id).unwrap_or(false));
        let button = ui.add_visible(was_hovered, egui::Button::new("Activity").small());
        if button.clicked() {
            actions.push(Action::OpenActivity(key.clone(), button.double_clicked()));
        }
        let hovered = ui.rect_contains_pointer(ui.min_rect());
        ui.ctx().data_mut(|d| d.insert_temp(hover_id, hovered));
    });
    if let (Some(modes), Some(revision)) = (r["access_modes"].as_array(), r["revision"].as_u64()) {
        let label = modes
            .iter()
            .find(|m| m["id"] == r["access"])
            .and_then(|m| m["label"].as_str())
            .unwrap_or("Access");
        ui.push_id((&dest.key,id),|ui|{
                ui.menu_button(format!("Access · {label}"),|ui|{
                    ui.set_max_width(280.);
                    ui.label("Access for future activations");
                    ui.weak("Current runs keep their access. Reduced modes limit Boxen tools too. No mode guarantees OS isolation.");
                    for m in modes {
                        let Some(mode)=m["id"].as_str() else {continue};
                        let selected=r["access"]==mode;
                        if ui.selectable_label(selected,m["label"].as_str().unwrap_or(mode)).clicked() && !selected {
                            actions.push(Action::Mail(crate::correspondence::MailAction::Access(key.clone(),revision,mode.into())));
                            ui.close();
                        }
                        ui.small(m["detail"].as_str().unwrap_or_default());
                    }
                });
            });
    }
    let backend = r["backend"].as_str().unwrap_or_default();
    if crate::model_catalogs::supports_reasoning(backend)
        && let Some(revision) = r["revision"].as_u64()
    {
        let model = r["model"].as_str().unwrap_or_default();
        let current = r["reasoning_effort"].as_str().unwrap_or("default");
        ui.push_id((&dest.key, id, "resident-reasoning"), |ui| {
            ui.menu_button(
                format!(
                    "Reasoning · {}",
                    crate::model_catalogs::reasoning_label(current)
                ),
                |ui| {
                    ui.label("Reasoning for future activations");
                    let mut selected = current.to_owned();
                    catalogs.reasoning_picker(
                        ui,
                        None,
                        dest,
                        backend,
                        model,
                        &mut selected,
                        actions,
                    );
                    if selected != current {
                        actions.push(Action::Mail(crate::correspondence::MailAction::Reasoning(
                            key.clone(),
                            revision,
                            selected,
                        )));
                        ui.close();
                    }
                },
            );
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn run(id: &str, resident: &str, at: u64, status: &str) -> Value {
        json!({"record":{"spec":{"id":id,"resident_id":resident},"created_at":at},"status":status})
    }
    #[test]
    fn states_recover_and_disconnections_never_show_healthy() {
        let mut s = State::default();
        s.activity("p", &Ok(vec![run("a", "r", 1, "interrupted")]));
        assert_eq!(status(&s.peers["p"], "r").0, Signal::Failed);
        s.activity(
            "p",
            &Ok(vec![
                run("b", "r", 2, "running"),
                run("a", "r", 1, "interrupted"),
            ]),
        );
        assert_eq!(status(&s.peers["p"], "r").0, Signal::Running);
        s.activity("p", &Err("offline".into()));
        let (signal, label, _) = status(&s.peers["p"], "r");
        assert_eq!(signal, Signal::Unknown);
        assert_eq!(label, "Activity unavailable");
        s.metadata("p", &Err("offline".into()), Ok(json!({})), Ok(json!({})));
        assert_eq!(status(&s.peers["p"], "r").1, "Machine unavailable");
        s.metadata("p", &Ok(vec![]), Ok(json!({})), Ok(json!({})));
        s.activity("p", &Ok(vec![run("c", "r", 3, "completed")]));
        assert_eq!(status(&s.peers["p"], "r").0, Signal::Healthy);
    }
    #[test]
    fn classes_group_by_identity_and_imports_are_not_work() {
        let mut s = State::default();
        s.metadata("p",&Ok(vec![json!({"id":"one","name":"Worker 1","definition":{"id":"class-a"}}),json!({"id":"two","name":"Worker 2","definition":{"id":"class-a"}}),json!({"id":"three","name":"Solo"}),json!({"id":"four","name":"Other","definition":{"id":"class-b"}})]),Ok(json!({"definitions":[{"id":"class-a","name":"Workers"},{"id":"class-b","name":"Workers"}]})),Ok(json!({"incidents":[]})));
        let p = &s.peers["p"];
        let gs = groups(p, false);
        assert_eq!(gs.len(), 3);
        assert_eq!(gs.iter().filter(|g| g.name == "Workers").count(), 2);
        assert_eq!(
            gs.iter()
                .find(|g| g.definition.as_deref() == Some("class-a"))
                .unwrap()
                .residents
                .len(),
            2
        );
        let mut imported = run("i", "three", 1, "completed");
        imported["record"]["transcript_import"] = json!({});
        s.activity("p", &Ok(vec![imported]));
        assert!(status(&s.peers["p"], "three").1.contains("no activations"));
        assert_eq!(
            aggregate(&[Signal::Failed, Signal::Running]),
            Signal::Failed
        );
    }
    #[test]
    fn resident_click_opens_preview_and_double_click_pins() {
        use egui::{Event, Modifiers, PointerButton, pos2, vec2};
        let mut data = Data::default();
        data.saved.destinations.push(Destination {
            key: "p".into(),
            label: "Host".into(),
            address: "127.0.0.1:1".into(),
        });
        data.agents.metadata(
            "p",
            &Ok(vec![json!({"id":"resident","name":"A resident","backend":"codex","model":"fixture","access":"full","revision":8,"access_modes":[{"id":"full","label":"Full access"},{"id":"ask","label":"Ask for approval"}]})]),
            Ok(json!({"definitions":[]})),
            Ok(json!({"incidents":[]})),
        );
        let destination = data.saved.destinations[0].clone();
        let query = crate::model_catalogs::Runtime::Codex.into();
        let serial = data.model_catalogs.begin(&query, &destination).unwrap();
        data.model_catalogs.received(query, destination, serial, Ok(serde_json::from_value(json!({
            "models":[{"model":"fixture","label":"Fixture","reasoning_modes":[{"id":"persistent"}]}]
        })).unwrap()));
        let ctx = egui::Context::default();
        let mut time = 0.;
        let mut frame = |events| {
            time += 1. / 60.;
            let mut actions = vec![];
            let out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(400., 500.))),
                    events,
                    time: Some(time),
                    ..Default::default()
                },
                |ui| panel(ui, &data, &mut actions),
            );
            (out, actions)
        };
        let (out, _) = frame(vec![]);
        let pos = out
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::epaint::Shape::Text(t) = &s.shape {
                    (t.galley.job.text == "A resident").then_some(t.pos + t.galley.size() / 2.)
                } else {
                    None
                }
            })
            .unwrap();
        for pinned in [false, true] {
            frame(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ]);
            let (_, actions) = frame(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }]);
            assert!(
                matches!(&actions[..],[Action::OpenChat(k,p)] if k.peer=="p" && k.id=="resident" && *p==pinned)
            );
        }
        let (out, _) = frame(vec![Event::PointerMoved(pos)]);
        let activity = out
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::epaint::Shape::Text(t) = &s.shape {
                    (t.galley.job.text == "Activity").then_some(t.pos + t.galley.size() / 2.)
                } else {
                    None
                }
            })
            .expect("Hover reveals Activity");
        frame(vec![
            Event::PointerMoved(activity),
            Event::PointerButton {
                pos: activity,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        let (_, actions) = frame(vec![Event::PointerButton {
            pos: activity,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]);
        assert!(matches!(&actions[..], [Action::OpenActivity(k, _)] if k.id == "resident"));
        let find = |out: &egui::FullOutput, text: &str| {
            out.shapes
                .iter()
                .find_map(|s| {
                    if let egui::epaint::Shape::Text(t) = &s.shape {
                        (t.galley.job.text == text).then_some(t.pos + t.galley.size() / 2.)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| panic!("Missing {text}"))
        };
        let mut click = |text: &str| {
            frame(vec![]);
            let pos = find(&frame(vec![]).0, text);
            frame(vec![Event::PointerMoved(pos)]);
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            frame(vec![button(true)]);
            frame(vec![button(false)]).1
        };
        assert!(click("Access · Full access").is_empty());
        assert!(
            matches!(&click("Ask for approval")[..], [Action::Mail(crate::correspondence::MailAction::Access(k,8,mode))] if k.id=="resident" && k.peer=="p" && mode=="ask")
        );
        assert!(click("Reasoning · Default").is_empty());
        assert!(
            matches!(&click("Persistent")[..], [Action::Mail(crate::correspondence::MailAction::Reasoning(k,8,mode))] if k.id=="resident" && k.peer=="p" && mode=="persistent")
        );
    }
    #[test]
    fn watchlist_reveals_definition_instances_on_expand_or_search() {
        use egui::{Event, Modifiers, PointerButton, pos2, vec2};

        let mut data = Data::default();
        let destinations = [Destination {
            key: "p".into(),
            label: "Fixture host".into(),
            address: String::new(),
        }];
        data.agents.metadata(
            "p",
            &Ok(vec![
                json!({"id":"one","name":"coder~one","definition":{"id":"class"}}),
                json!({"id":"two","name":"Renamed instance","definition":{"id":"class"}}),
                json!({"id":"early","name":"coder~early","promoted":true}),
                json!({"id":"solo","name":"coder~solo"}),
            ]),
            Ok(json!({"definitions":[{"id":"class","name":"coder"}]})),
            Ok(json!({"incidents":[]})),
        );
        let ctx = egui::Context::default();
        let frame = |query, events| {
            let mut actions = vec![];
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(280., 500.))),
                    events,
                    ..Default::default()
                },
                |ui| watchlist(ui, &data, &destinations, query, &mut actions),
            );
            (output, actions)
        };
        let position = |output: &egui::FullOutput, name: &str| {
            output.shapes.iter().find_map(|clipped| {
                let egui::Shape::Text(text) = &clipped.shape else {
                    return None;
                };
                (text.galley.job.text == name).then_some(text.pos + text.galley.size() / 2.)
            })
        };
        let (filtered, _) = frame("renamed instance", vec![]);
        assert!(position(&filtered, "coder").is_some());
        assert!(position(&filtered, "Renamed instance").is_some());
        assert!(position(&filtered, "coder~one").is_none());

        let (collapsed, _) = frame("", vec![]);
        assert!(position(&collapsed, "coder~solo").is_some());
        let group = position(&collapsed, "coder").expect("definition disclosure");
        for name in ["coder~one", "Renamed instance", "coder~early"] {
            assert!(position(&collapsed, name).is_none());
        }
        for pressed in [true, false] {
            let (_, actions) = frame("", vec![
                Event::PointerMoved(group),
                Event::PointerButton {
                    pos: group,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
            assert!(actions.is_empty());
        }
        let (expanded, _) = frame("", vec![]);
        for name in ["coder~one", "Renamed instance", "coder~early"] {
            assert!(position(&expanded, name).is_some(), "{name}");
        }
    }

    #[test]
    fn class_name_click_expands_instances() {
        use egui::{Event, Modifiers, PointerButton, pos2, vec2};
        let mut data = Data::default();
        data.saved.destinations.push(Destination {
            key: "p".into(),
            label: "Host".into(),
            address: "127.0.0.1:1".into(),
        });
        data.agents.metadata(
            "p",
            &Ok(vec![
                json!({"id":"r","name":"An instance","definition":{"id":"class"}}),
            ]),
            Ok(json!({"definitions":[{"id":"class","name":"A class"}]})),
            Ok(json!({"incidents":[]})),
        );
        data.agents.activity("p", &Ok(vec![]));
        let ctx = egui::Context::default();
        let mut time = 0.;
        let mut frame = |events| {
            time += 1. / 60.;
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(pos2(0., 0.), vec2(400., 500.))),
                    events,
                    time: Some(time),
                    ..Default::default()
                },
                |ui| panel(ui, &data, &mut vec![]),
            )
        };
        let out = frame(vec![]);
        let pos = out
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::epaint::Shape::Text(t) = &s.shape {
                    (t.galley.job.text == "A class").then_some(t.pos + t.galley.size() / 2.)
                } else {
                    None
                }
            })
            .unwrap();
        frame(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        frame(vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]);
        for _ in 0..15 {
            frame(vec![]);
        }
        let out = frame(vec![]);
        assert!(out.shapes.iter().any(
            |s| matches!(&s.shape,egui::epaint::Shape::Text(t) if t.galley.job.text=="An instance")
        ));
    }
    #[test]
    #[ignore = "scripts/desktop-smoke.py supplies private paired daemons"]
    fn real_daemon_boundary_agents() {
        use crate::client::{Bus, Client, Update};
        use crate::correspondence::MailUpdate;
        use std::{
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            },
            time::Duration,
        };
        let home = std::path::PathBuf::from(std::env::var_os("BOXEN_GUI_TEST_HOME").unwrap());
        let client = Client::new(std::env::var("BOXEN_GUI_TEST_URL").unwrap(), &home).unwrap();
        let dest: Destination =
            serde_json::from_str(&std::env::var("BOXEN_GUI_TEST_DEST").unwrap()).unwrap();
        let definition = std::env::var("BOXEN_GUI_TEST_CLASS").unwrap();
        let active = std::env::var("BOXEN_GUI_TEST_ACTIVE_AGENT").unwrap();
        let key = client.status().unwrap()["identity"]
            .as_str()
            .unwrap()
            .to_owned();
        let bus = Bus::new(egui::Context::default());
        let stop = Arc::new(AtomicBool::new(false));
        client.mail_poll(
            dest.clone(),
            key,
            bus.publisher(),
            stop.clone(),
            Default::default(),
        );
        let mut state = State::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            assert!(std::time::Instant::now() < deadline);
            if let Update::Mail(MailUpdate::Page {
                residents,
                definitions,
                health,
                ..
            }) = bus.rx.recv_timeout(Duration::from_secs(12)).unwrap()
            {
                state.metadata(&dest.key, &residents, definitions, health);
                break;
            }
        }
        stop.store(true, Ordering::Relaxed);
        let rows = client.operation(&dest, json!({"op":"list"})).unwrap();
        state.activity(&dest.key, &Ok(rows.as_array().unwrap().clone()));
        let peer = &state.peers[&dest.key];
        let grouped = groups(peer, false);
        let class = grouped
            .iter()
            .find(|g| g.definition.as_deref() == Some(definition.as_str()))
            .unwrap();
        assert_eq!(class.name, "Fixture workers");
        assert_eq!(class.residents.len(), 3);
        assert!(
            class
                .residents
                .iter()
                .any(|r| status(peer, r["id"].as_str().unwrap()).0 == Signal::Failed)
        );
        assert!(class.residents.iter().any(|r| {
            status(peer, r["id"].as_str().unwrap())
                .1
                .contains("no activations")
        }));
        let accepted=client.operation(&dest,json!({"op":"resident_activate","id":active,"activation_id":crate::new_id(),"directions":"SLOW"})).unwrap();
        let run_id = accepted["record"]["spec"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let rows = client.operation(&dest, json!({"op":"list"})).unwrap();
        state.activity(&dest.key, &Ok(rows.as_array().unwrap().clone()));
        assert_eq!(status(&state.peers[&dest.key], &active).0, Signal::Running);
        let history_key = ThreadKey {
            peer: dest.key.clone(),
            id: active.clone(),
        };
        assert_eq!(state.history(&history_key).unwrap().len(), 1);
        let watching = Arc::new(AtomicBool::new(false));
        client.watch(
            dest.clone(),
            run_id.clone(),
            0,
            900,
            bus.publisher(),
            watching.clone(),
        );
        let mut transcript = crate::model::Transcript::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut early = false;
        loop {
            assert!(std::time::Instant::now() < deadline);
            if let Update::Batch(_, 900, batch) =
                bus.rx.recv_timeout(Duration::from_secs(12)).unwrap()
            {
                for event in batch["events"].as_array().unwrap() {
                    transcript.apply(event).unwrap();
                }
                if batch["done"] != true {
                    early = true;
                }
                if batch["done"] == true {
                    break;
                }
            }
        }
        assert!(early, "Resident activity streams before completion");
        for label in ["Thinking", "Command", "Agent", "Activation input"] {
            assert!(
                transcript.rows.iter().any(|r| r.label == label),
                "Missing {label}"
            );
        }
        let snapshot = client
            .operation(&dest, json!({"op":"get","id":run_id}))
            .unwrap();
        assert_eq!(transcript.seq, snapshot["last_seq"].as_u64().unwrap());
        let inbox = client
            .operation(
                &dest,
                json!({"op":"client_inbox","client_id":client.status().unwrap()["identity"]}),
            )
            .unwrap();
        assert!(
            !inbox["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["sender"]["id"] == active),
            "Observation delivered private narration"
        );
        let before = transcript.rows.len();
        client.watch(
            dest.clone(),
            run_id,
            transcript.seq,
            901,
            bus.publisher(),
            Arc::new(AtomicBool::new(false)),
        );
        loop {
            if let Update::Batch(_, 901, batch) =
                bus.rx.recv_timeout(Duration::from_secs(12)).unwrap()
            {
                for event in batch["events"].as_array().unwrap() {
                    transcript.apply(event).unwrap();
                }
                if batch["done"] == true {
                    break;
                }
            }
        }
        assert_eq!(
            transcript.rows.len(),
            before,
            "Cursor replay duplicated activity"
        );
        state.activity(&dest.key, &Err("Disconnected fixture".into()));
        assert_eq!(status(&state.peers[&dest.key], &active).0, Signal::Unknown);
        println!(
            "Agents: real remote discovery, class metadata/instances, idle, failed credential activation, running and disconnected projections passed"
        );
    }
}
