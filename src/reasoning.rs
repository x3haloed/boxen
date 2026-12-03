//! Requested reasoning effort. The runtimes remain the authorities on model support.
use crate::Result;

pub fn validate(backend: &str, effort: &str) -> Result<()> {
    if effort == "default" {
        return Ok(());
    }
    use crate::runtime::Backend;
    let valid_name = !effort.is_empty()
        && effort.len() <= 64
        && effort
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    match Backend::parse(backend) {
        Ok(Backend::Codex) if valid_name => Ok(()),
        Ok(Backend::Antigravity) if valid_name => Ok(()),
        Ok(Backend::OpenRouter)
            if matches!(
                effort,
                "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
            ) =>
        {
            Ok(())
        }
        Ok(Backend::Codex) => Err("Codex reasoning effort requires a model-advertised name of 1–64 lowercase letters, digits, underscores or hyphens, or default".into()),
        Ok(Backend::Antigravity) => Err("Antigravity thinking level requires a model-advertised name of 1–64 lowercase letters, digits, underscores or hyphens, or default".into()),
        Ok(Backend::OpenRouter) => Err("OpenRouter reasoning effort accepts default, none, minimal, low, medium, high, xhigh or max; model and provider support vary".into()),
        Ok(Backend::ChatCompletions) => Err("A named Chat Completions endpoint uses its own reasoning settings; Boxen accepts default".into()),
        Ok(Backend::Claude) | Err(_) => Err("reasoning effort requires a supported backend".into()),
    }
}

pub fn requested(effort: Option<&str>) -> Option<&str> {
    effort.filter(|value| *value != "default")
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    pub expected_version: String,
    pub reasoning_effort: String,
}
