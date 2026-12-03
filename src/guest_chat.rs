//! The guest correspondence binding and the Pub/Sub runner's local control client.
use crate::{
    Result, jobs,
    messaging::{self, Binding, Definition},
    state,
};
use serde_json::json;
use std::{path::Path, time::Duration};

pub const PROVIDER: &str = "guest_chat";

pub fn binding(definition: &Definition) -> Result<&Binding> {
    if definition.provider != PROVIDER
        || !definition.tools.is_empty()
        || definition.credential_file.is_some()
        || !definition.capabilities.iter().any(|c| c == "receive")
        || !definition.capabilities.iter().any(|c| c == "send")
    {
        return Err("guest chat instances support correspondence with a single binding".into());
    }
    match definition.bindings.as_slice() {
        [binding] if binding.receive && binding.send && !binding.accept_bots => Ok(binding),
        _ => Err("guest chat requires one two-way binding for human messages".into()),
    }
}

pub(crate) fn open_control(home: &Path, args: &mut Vec<String>) -> Result<messaging::Control> {
    let url =
        crate::take_option(args, "--url")?.unwrap_or_else(|| "http://127.0.0.1:42425".into());
    messaging::Control::open(
        home,
        &url,
        "control URL uses loopback HTTP",
        None,
        None,
        Duration::from_secs(5),
        1024 * 1024,
    )
}

pub fn create(home: &Path, mut args: Vec<String>) -> Result<()> {
    let name = crate::take_option(&mut args, "--name")?.unwrap_or_else(|| "Guest chat".into());
    let control = open_control(home, &mut args)?;
    let [resident] = args.as_slice() else {
        return Err("guest-chat-create takes one resident ID".into());
    };
    jobs::valid_id(resident)?;
    let instance = state::random_hex()?;
    let value = control.call(
        None,
        json!({
            "action":"create", "definition":{
                "id":instance, "name":name, "provider":PROVIDER, "account":"guest",
                "capabilities":["receive","send","replies"],
                "bindings":[{"conversation":"chat","resident":resident}],
            },
        }),
    )?;
    println!("{}", serde_json::to_string(&value)?);
    Ok(())
}
