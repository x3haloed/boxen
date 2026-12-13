use crate::{Action, Desktop, model::Destination};
use eframe::egui;
use serde::Deserialize;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Runtime {
    Codex,
    Antigravity,
    Claude,
    OpenRouter,
}

impl Runtime {
    pub fn for_backend(backend: &str) -> Option<Self> {
        match backend {
            "codex" => Some(Self::Codex),
            "antigravity" => Some(Self::Antigravity),
            "claude" => Some(Self::Claude),
            _ => None,
        }
    }

    pub fn operation(self) -> &'static str {
        match self {
            Self::Codex => "codex_models",
            Self::Antigravity => "antigravity_models",
            Self::Claude => "claude_models",
            Self::OpenRouter => "openrouter_reasoning_modes",
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Query {
    runtime: Runtime,
    pub model: String,
}

impl From<Runtime> for Query {
    fn from(runtime: Runtime) -> Self {
        Self {
            runtime,
            model: String::new(),
        }
    }
}

impl Query {
    pub fn operation(&self) -> &'static str {
        self.runtime.operation()
    }

    fn reasoning(backend: &str, model: &str) -> Option<Self> {
        match backend {
            "codex" => Some(Runtime::Codex.into()),
            "antigravity" => Some(Self {
                runtime: Runtime::Antigravity,
                model: model.into(),
            }),
            "openrouter" => Some(Runtime::OpenRouter.into()),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ReasoningMode {
    id: String,
    label: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct Model {
    pub model: String,
    pub label: String,
    #[serde(default)]
    is_default: bool,
    reasoning_default: Option<String>,
    #[serde(default)]
    reasoning_modes: Vec<ReasoningMode>,
}

#[derive(Debug, Deserialize)]
pub struct Catalog {
    pub models: Vec<Model>,
    #[serde(default)]
    reasoning_modes: Vec<ReasoningMode>,
}

enum Lookup {
    Loading(u64),
    Ready(Catalog, Instant),
    Failed(String),
}

#[derive(Default)]
pub struct Catalogs {
    machines: HashMap<String, HashMap<Query, (String, Lookup)>>,
    serial: u64,
}

impl Catalogs {
    pub fn clear(&mut self) {
        self.machines.clear();
    }

    fn lookup(&self, query: &Query, destination: &Destination) -> Option<&Lookup> {
        let (address, lookup) = self.machines.get(&destination.key)?.get(query)?;
        (address == &destination.address).then_some(lookup)
    }

    fn store(&mut self, query: Query, destination: Destination, lookup: Lookup) {
        self.machines
            .entry(destination.key)
            .or_default()
            .insert(query, (destination.address, lookup));
    }

    pub(crate) fn begin(&mut self, query: &Query, destination: &Destination) -> Option<u64> {
        if matches!(self.lookup(query, destination), Some(Lookup::Loading(_))) {
            return None;
        }
        self.serial += 1;
        self.store(
            query.clone(),
            destination.clone(),
            Lookup::Loading(self.serial),
        );
        Some(self.serial)
    }

    pub fn received(
        &mut self,
        query: Query,
        destination: Destination,
        serial: u64,
        result: Result<Catalog, String>,
    ) {
        if matches!(self.lookup(&query, &destination), Some(Lookup::Loading(active)) if *active == serial)
        {
            let lookup = match result {
                Ok(catalog) => Lookup::Ready(catalog, Instant::now()),
                Err(error) => Lookup::Failed(error),
            };
            self.store(query, destination, lookup);
        }
    }

    pub fn can_submit(
        &self,
        destination: Option<&Destination>,
        backend: &str,
        model: &str,
    ) -> bool {
        let Some(runtime) = Runtime::for_backend(backend) else {
            return true;
        };
        model.is_empty() || destination.is_some_and(|d| {
            matches!(self.lookup(&runtime.into(), d), Some(Lookup::Ready(catalog, _)) if catalog.models.iter().any(|item| item.model == model))
        })
    }

    pub fn picker(
        &self,
        ui: &mut egui::Ui,
        width: f32,
        runtime: Runtime,
        destination: Option<Destination>,
        model: &mut String,
        actions: &mut Vec<Action>,
    ) -> bool {
        let query = Query::from(runtime);
        let lookup = destination.as_ref().and_then(|d| self.lookup(&query, d));
        let models = match lookup {
            Some(Lookup::Ready(catalog, _)) => catalog.models.as_slice(),
            _ => &[],
        };
        let selected = models.iter().find(|item| item.model == *model);
        let label = if model.is_empty() {
            "Default model"
        } else {
            selected.map_or(model.as_str(), |item| item.label.as_str())
        };
        egui::ComboBox::from_id_salt(("model-catalog", runtime))
            .width(width)
            .selected_text(label)
            .show_ui(ui, |ui| {
                ui.selectable_value(model, String::new(), "Default model");
                for item in models {
                    ui.selectable_value(model, item.model.clone(), &item.label)
                        .on_hover_text(&item.model);
                }
                if models.is_empty() {
                    let status = match lookup {
                        Some(Lookup::Failed(_)) => "Model list unavailable",
                        Some(Lookup::Ready(_, _)) => "No models listed",
                        _ if destination.is_none() => "Waiting for the selected machine",
                        _ => "Loading models…",
                    };
                    ui.label(status);
                }
            });

        if let Some(destination) = destination {
            request_catalog(ui, query, destination, lookup, actions);
        }
        let valid = model.is_empty() || models.iter().any(|item| item.model == *model);
        if !valid && matches!(lookup, Some(Lookup::Ready(_, _))) {
            ui.label("This model is unavailable on the selected machine.");
        }
        valid
    }

    fn reasoning_choices<'a>(
        &'a self,
        destination: &Destination,
        query: &Query,
        model: &str,
    ) -> (&'a [ReasoningMode], Option<&'a str>) {
        let Some(Lookup::Ready(catalog, _)) = self.lookup(query, destination) else {
            return (&[], None);
        };
        if query.runtime == Runtime::OpenRouter {
            return (&catalog.reasoning_modes, None);
        }
        catalog
            .models
            .iter()
            .find(|entry| {
                if model.is_empty() {
                    entry.is_default
                } else {
                    entry.model == model
                }
            })
            .map_or((&[][..], None), |entry| {
                (&entry.reasoning_modes, entry.reasoning_default.as_deref())
            })
    }

    pub fn can_choose_reasoning(
        &self,
        destination: Option<&Destination>,
        backend: &str,
        model: &str,
        effort: &str,
    ) -> bool {
        effort == "default"
            || Query::reasoning(backend, model).is_some_and(|query| {
                destination.is_some_and(|destination| {
                    self.reasoning_choices(destination, &query, model)
                        .0
                        .iter()
                        .any(|mode| mode.id == effort)
                })
            })
    }

    pub fn reasoning_picker(
        &self,
        ui: &mut egui::Ui,
        width: Option<f32>,
        destination: &Destination,
        backend: &str,
        model: &str,
        selected: &mut String,
        actions: &mut Vec<Action>,
    ) {
        let Some(query) = Query::reasoning(backend, model) else {
            return;
        };
        let lookup = self.lookup(&query, destination);
        let (modes, default) = self.reasoning_choices(destination, &query, model);
        let default_label = if query.runtime == Runtime::Antigravity {
            "Use session setting"
        } else {
            "Default"
        };
        let selected_label = modes
            .iter()
            .find(|mode| mode.id == *selected)
            .and_then(|mode| mode.label.clone())
            .unwrap_or_else(|| {
                if selected == "default" {
                    default_label.into()
                } else {
                    reasoning_label(selected)
                }
            });
        let mut show_options = |ui: &mut egui::Ui| {
            let row = ui.selectable_value(selected, "default".into(), default_label);
            if let Some(default) = default {
                row.on_hover_text(format!("Model default · {}", reasoning_label(default)));
            }
            for mode in modes {
                let label = mode
                    .label
                    .clone()
                    .unwrap_or_else(|| reasoning_label(&mode.id));
                let row = ui.selectable_value(selected, mode.id.clone(), label);
                if let Some(description) = &mode.description {
                    row.on_hover_text(description);
                }
            }
            if modes.is_empty() && matches!(lookup, Some(Lookup::Ready(..))) {
                ui.weak("No reasoning modes listed for this model");
            }
            if query.runtime == Runtime::OpenRouter {
                ui.weak("Available modes vary by model and provider.");
            }
        };
        if let Some(width) = width {
            egui::ComboBox::from_id_salt("reasoning-mode")
                .width(width)
                .selected_text(selected_label)
                .show_ui(ui, show_options);
        } else {
            show_options(ui);
        }
        if let Some(Lookup::Ready(..)) = lookup
            && selected != "default"
            && !modes.iter().any(|mode| mode.id == *selected)
        {
            ui.weak("This mode is absent from the current catalog.");
        }
        request_catalog(ui, query, destination.clone(), lookup, actions);
    }
}

pub fn supports_reasoning(backend: &str) -> bool {
    Query::reasoning(backend, "").is_some()
}

pub fn reasoning_label(value: &str) -> String {
    if value == "xhigh" {
        return "Extra high".into();
    }
    let mut chars = value.chars();
    chars.next().map_or_else(
        || "Default".into(),
        |first| first.to_uppercase().chain(chars).collect(),
    )
}

fn request_catalog(
    ui: &mut egui::Ui,
    query: Query,
    destination: Destination,
    lookup: Option<&Lookup>,
    actions: &mut Vec<Action>,
) {
    match lookup {
        None => actions.push(Action::LoadModelCatalog(query, destination)),
        Some(Lookup::Loading(_)) => {
            ui.spinner().on_hover_text("Loading model capabilities");
        }
        Some(Lookup::Failed(error)) => {
            if ui.button("Retry model list").on_hover_text(error).clicked() {
                actions.push(Action::LoadModelCatalog(query, destination));
            }
        }
        Some(Lookup::Ready(_, fetched)) if fetched.elapsed() >= Duration::from_secs(60) => {
            actions.push(Action::LoadModelCatalog(query, destination));
        }
        _ => {}
    }
}

impl Desktop {
    pub fn load_model_catalog(&mut self, query: Query, destination: Destination) {
        if let Some(client) = &self.client
            && let Some(serial) = self.data.model_catalogs.begin(&query, &destination)
        {
            client.model_catalog(query, destination, serial, self.bus.publisher());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_choices_are_scoped_to_runtime_machine_and_connection() {
        let mut catalogs = Catalogs::default();
        let target = Destination {
            key: "fixture-local".into(),
            label: "Fixture local".into(),
            address: String::new(),
        };
        let other = Destination {
            key: "fixture-remote".into(),
            label: "Fixture remote".into(),
            address: "127.0.0.1:42426".into(),
        };
        let model = || {
            Ok(Catalog {
                models: vec![Model {
                    model: "fixture-model".into(),
                    label: "Fixture model".into(),
                    ..Default::default()
                }],
                reasoning_modes: Vec::new(),
            })
        };
        let old = catalogs
            .begin(&Runtime::Antigravity.into(), &target)
            .unwrap();
        catalogs.clear();
        let current = catalogs
            .begin(&Runtime::Antigravity.into(), &target)
            .unwrap();
        catalogs.received(Runtime::Antigravity.into(), target.clone(), old, model());
        assert!(!catalogs.can_submit(Some(&target), "antigravity", "fixture-model"));
        assert!(catalogs.can_submit(Some(&target), "antigravity", ""));
        catalogs.received(
            Runtime::Antigravity.into(),
            target.clone(),
            current,
            model(),
        );
        assert!(catalogs.can_submit(Some(&target), "antigravity", "fixture-model"));
        assert!(!catalogs.can_submit(Some(&target), "codex", "fixture-model"));
        assert!(!catalogs.can_submit(Some(&other), "antigravity", "fixture-model"));
    }
}
