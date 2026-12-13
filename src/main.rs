#[cfg(cosmo)]
extern crate cosmo_compat as _;

mod access;
mod acp_form;
mod agent_tools;
#[cfg(feature = "allocation-profile")]
mod allocation_profile;
mod antigravity;
mod attachments;
#[path = "../shared/browser_assignment.rs"]
mod browser_assignment;
mod browser_tools;
mod campfire;
mod chat;
mod claude;
mod codex;
#[path = "../shared/codex_executable.rs"]
mod codex_executable;
mod codex_reader;
mod context;
mod discord_connector;
mod events;
mod execution;
mod guest_chat;
mod guest_pubsub;
mod inference;
#[cfg(feature = "inference-probe")]
mod inference_probe;
mod infrastructure;
mod jobs;
mod knowledge;
mod logging;
mod mailbox;
mod media;
mod message_policy;
mod messaging;
mod network;
mod operator;
mod peer_addresses;
mod platform;
mod protocol;
mod repo_probe;
mod reasoning;
mod resident_bridge;
mod resident_definitions;
mod residents;
mod runtime;
mod runtime_policy;
mod scheduler;
mod state;
mod thread_history;
mod tool_approvals;
mod web;
mod work_tools;

use logging::{Context, Level, Target};
use state::State;
use std::{env, net::TcpListener, path::PathBuf, sync::Arc};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn main() {
    if let Err(error) = run() {
        eprintln!("boxen: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    if let [command, path] = args.as_slice()
        && command == "internal-read-attachment"
    {
        use std::io::Write;
        std::io::stdout().lock().write_all(&attachments::Store::read_local(
            std::path::Path::new(path),
        )?)?;
        return Ok(());
    }
    let directory = take_option(&mut args, "--data-dir")?
        .map(PathBuf::from)
        .or_else(|| env::var_os("BOXEN_HOME").map(PathBuf::from))
        .unwrap_or_else(|| {
            env::var_os("HOME")
                .or_else(|| env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".boxen")
        });
    if args.is_empty() || matches!(args[0].as_str(), "help" | "--help" | "-h") {
        println!(
            "Boxen — LAN pairing prototype\n\n\
boxen [--data-dir PATH] identity\n\
boxen [--data-dir PATH] trust PUBLIC_KEY LABEL [--address HOST:PORT]\n\
boxen [--data-dir PATH] untrust PUBLIC_KEY\n\
boxen [--data-dir PATH] peers\n\
boxen [--data-dir PATH] serve [--listen IP:PORT] [--ui IP:PORT] [--advertise HOST:PORT] [--name LABEL] [--codex PATH] [--antigravity auto|PATH] [--claude PATH] [--openrouter-key-file PATH] [--chat-endpoints PATH]\n\
boxen [--data-dir PATH] ping HOST:PORT PUBLIC_KEY [MESSAGE]\n\n\
boxen [--data-dir PATH] start HOST:PORT PUBLIC_KEY CWD MODEL PROMPT [--thread ID] [--id ID] [--backend codex|antigravity|claude|openrouter|chat-completions:NAME] [--require CAPABILITY,...] [--complete-on-handoff JSON] [--context JSON] [--reasoning-effort LEVEL]\n\
boxen [--data-dir PATH] request HOST:PORT PUBLIC_KEY JSON\n\
boxen [--data-dir PATH] messages HOST:PORT PUBLIC_KEY JSON\n\
boxen [--data-dir PATH] discord-connector --instance ID [--url http://127.0.0.1:PORT]\n\
boxen [--data-dir PATH] guest-chat-create RESIDENT_ID [--name NAME] [--url http://127.0.0.1:PORT]\n\
boxen [--data-dir PATH] guest-pubsub --instance ID [--config PATH] [--url http://127.0.0.1:PORT]\n\
boxen [--data-dir PATH] guest-pubsub --check [--config PATH]\n\
boxen [--data-dir PATH] events HOST:PORT PUBLIC_KEY JSON\n\
boxen [--data-dir PATH] schedule HOST:PORT PUBLIC_KEY JSON\n\
boxen thread-reasoning HOST:PORT PUBLIC_KEY THREAD_ID [VERSION LEVEL]\n\
boxen [--data-dir PATH] context HOST:PORT PUBLIC_KEY THREAD_ID JSON\n\
boxen [--data-dir PATH] runs HOST:PORT PUBLIC_KEY\n\
boxen [--data-dir PATH] import-transcript HOST:PORT PUBLIC_KEY REQUEST_JSON_FILE\n\
boxen [--data-dir PATH] import-codex HOST:PORT PUBLIC_KEY NATIVE_THREAD_ID [--id BOXEN_ID]\n\
boxen [--data-dir PATH] import-claude HOST:PORT PUBLIC_KEY NATIVE_SESSION_ID CWD [--id BOXEN_ID]\n\
boxen [--data-dir PATH] watch HOST:PORT PUBLIC_KEY RUN_ID [--after SEQUENCE] [--once]\n\
boxen [--data-dir PATH] cancel HOST:PORT PUBLIC_KEY RUN_ID\n\n\
boxen [--data-dir PATH] steer HOST:PORT PUBLIC_KEY RUN_ID MESSAGE\n\
boxen [--data-dir PATH] respond HOST:PORT PUBLIC_KEY RUN_ID REQUEST_ID_JSON RESULT_JSON\n\n\
boxen [--data-dir PATH] logs HOST:PORT PUBLIC_KEY [--level trace|debug|info|warn|error] [--targets peer,runtime] [--events PREFIX,...] [--run ID] [--thread ID] [--peer ID] [--payloads]\n\
boxen [--data-dir PATH] log-file HOST:PORT PUBLIC_KEY /absolute/daemon/path.jsonl [FILTER OPTIONS]\n\
boxen [--data-dir PATH] log-status HOST:PORT PUBLIC_KEY\n\
boxen [--data-dir PATH] log-off HOST:PORT PUBLIC_KEY\n\n\
boxen residents HOST:PORT PUBLIC_KEY\n\
boxen resident-promote HOST:PORT PUBLIC_KEY JSON_SPEC\n\
boxen resident-create HOST:PORT PUBLIC_KEY [--access MODE] NAME CWD MODEL [--backend codex|antigravity|claude|openrouter|chat-completions:NAME] [--reasoning-effort LEVEL] [--id ID] [--identity-file PATH] [--memory-file PATH] [--quota BYTES] [--auto-activate true|false]\n\
boxen resident-class HOST:PORT PUBLIC_KEY JSON\n\
boxen resident-get HOST:PORT PUBLIC_KEY RESIDENT_ID\n\
boxen resident-update HOST:PORT PUBLIC_KEY [--access MODE] RESIDENT_ID EXPECTED_REVISION [--model MODEL] [--reasoning-effort LEVEL] [--name NAME] [--identity-file PATH] [--memory-file PATH] [--quota BYTES] [--auto-activate true|false]\n\
boxen resident-message HOST:PORT PUBLIC_KEY RESIDENT_ID BODY [--id MESSAGE_ID] [--subject SUBJECT] [--client-id ID]\n\
boxen mailbox HOST:PORT PUBLIC_KEY RESIDENT_ID\n\
boxen inbox HOST:PORT PUBLIC_KEY [--client-id ID] [--after SEQUENCE]\n\
boxen inference-health HOST:PORT PUBLIC_KEY\n\
boxen inference-resume HOST:PORT PUBLIC_KEY FAILED_RUN_ID [--id NEW_RUN_ID]\n\
boxen resident-activate HOST:PORT PUBLIC_KEY RESIDENT_ID [--id RUN_ID] [--directions TEXT] [--require CAPABILITY,...]\n\
boxen thread-result HOST:PORT PUBLIC_KEY RUN_ID\n\n\
boxen codex-path [--codex auto|PATH]\n\n\
boxen platform-check\n\n\
Pair by exchanging identity public keys through a trusted channel and\n\
running trust on BOTH machines. --ui must bind to IPv4 loopback.\n\
Default data: ~/.boxen (or BOXEN_HOME). Default peer port: 42424.\n\
MODEL '-' selects the executing machine's configured default.\n\
Workloads use managed CLIs or the built-in inference runtime with Full access by default. Resident access modes: full, ask, auto-review, workspace (Codex), dont-ask (Claude), deny-requests (Antigravity), conversation (built-in)."
        );
        #[cfg(feature = "inference-probe")]
        println!(
            "\nExperimental transport commands (not daemon backends):\nboxen inference-probe --request PATH --journal NEW_PATH --key-file PATH\nboxen inference-replay --journal PATH"
        );
        return Ok(());
    }
    let command = args.remove(0);
    #[cfg(feature = "inference-probe")]
    if command == "inference-probe" || command == "inference-replay" {
        return inference_probe::run(&command, args);
    }
    if command == "codex-path" {
        let configured = take_option(&mut args, "--codex")?
            .or_else(|| env::var("BOXEN_CODEX").ok())
            .unwrap_or_else(|| "auto".into());
        if !args.is_empty() {
            return Err("unexpected codex-path arguments".into());
        }
        let selected = codex_executable::resolve(&configured, platform::host_os())?;
        println!(
            "{}",
            serde_json::json!({"executable":selected.path,"version":selected.version,"automatic":selected.automatic,"probe_fallback":selected.probe_fallback,"skipped_candidates":selected.skipped_candidates})
        );
        return Ok(());
    }
    if command == "platform-check" && args.is_empty() {
        println!("{}", platform::check()?);
        return Ok(());
    }
    if command == "inference-worker" {
        return inference::worker();
    }
    if command == "discord-connector" {
        return discord_connector::run(&directory, args);
    }
    if command == "guest-chat-create" {
        return guest_chat::create(&directory, args);
    }
    if command == "guest-pubsub" {
        return guest_pubsub::run(&directory, args);
    }
    let state = Arc::new(State::open(directory)?);
    match command.as_str() {
        "identity" if args.is_empty() => println!("{}", state.public_key()),
        "trust" => {
            let address = take_option(&mut args, "--address")?;
            if args.len() != 2 {
                return Err(
                    "trust accepts a public key, label and optional --address HOST:PORT".into(),
                );
            }
            state.trust(&args[0], &args[1])?;
            if let Some(address) = address {
                network::set_endpoint(&state, &args[0], &address)?;
            }
            println!("Trusted {} ({})", args[1], args[0]);
        }
        "untrust" if args.len() == 1 => {
            state.untrust(&args[0])?;
            println!("Removed trust for {}", args[0]);
        }
        "peers" if args.is_empty() => {
            println!("{}", serde_json::to_string_pretty(&state.peers()?)?)
        }
        "ping" if (2..=3).contains(&args.len()) => {
            let reply = protocol::ping(
                &state,
                &args[0],
                &args[1],
                args.get(2)
                    .map(String::as_str)
                    .unwrap_or("hello from Boxen"),
            )?;
            println!("{}", serde_json::to_string_pretty(&reply)?);
        }
        "serve" => {
            let endpoint = take_option(&mut args, "--openrouter-endpoint")?
                .unwrap_or_else(|| chat::ENDPOINT.into());
            let key_file = take_option(&mut args, "--openrouter-key-file")?
                .map(PathBuf::from)
                .unwrap_or_else(|| state.directory().join("credentials/openrouter.key"));
            let inference_config = inference::Config {
                endpoint,
                key_file: Some(key_file),
            };
            inference_config.validate()?;
            let chat_endpoints = take_option(&mut args, "--chat-endpoints")?.map(PathBuf::from);
            let chat_endpoints = inference::LocalEndpoints::load(chat_endpoints.as_deref())?;
            let codex = take_option(&mut args, "--codex")?
                .or_else(|| env::var("BOXEN_CODEX").ok())
                .unwrap_or_else(|| "codex".into());
            let antigravity = take_option(&mut args, "--antigravity")?
                .or_else(|| env::var("BOXEN_ANTIGRAVITY").ok())
                .unwrap_or_else(|| "auto".into());
            let claude = take_option(&mut args, "--claude")?
                .or_else(|| env::var("BOXEN_CLAUDE").ok())
                .or_else(|| claude::discover(state.directory()))
                .filter(|path| !path.is_empty());
            let listen =
                take_option(&mut args, "--listen")?.unwrap_or_else(|| "0.0.0.0:42424".into());
            let ui = take_option(&mut args, "--ui")?.unwrap_or_else(|| "127.0.0.1:42425".into());
            let advertise = take_option(&mut args, "--advertise")?.unwrap_or_default();
            let name = take_option(&mut args, "--name")?;
            if !args.is_empty() {
                return Err("unexpected serve arguments".into());
            }
            let ui_addr: std::net::SocketAddrV4 = ui.parse()?;
            if !ui_addr.ip().is_loopback() {
                return Err("UI must bind to IPv4 loopback".into());
            }
            let peer_listener = TcpListener::bind(&listen)?;
            let ui_listener = TcpListener::bind(ui_addr)?;
            let token = state.control_token()?;
            logging::install(state.public_key())?;
            let jobs = jobs::Jobs::open_with_runtimes(
                state.directory().join("runs"),
                codex,
                state.public_key().into(),
                inference_config,
                chat_endpoints,
                antigravity,
                claude,
            )?;
            network::configure(&state, name.as_deref(), &advertise)?;
            infrastructure::install(state.directory(), state.public_key())?;
            network::start(
                state.clone(),
                jobs.clone(),
                peer_listener.local_addr()?.port(),
            );
            jobs.start_dispatcher();
            logging::record(
                Level::Info,
                Target::Daemon,
                "started",
                Context::default(),
                || serde_json::json!({"listen":listen,"ui":ui}),
                || serde_json::Value::Null,
            );
            println!("Boxen identity: {}", state.public_key());
            println!("Peers listening: {}", peer_listener.local_addr()?);
            println!(
                "Local controls: http://{}/#{token}",
                ui_listener.local_addr()?
            );
            let web_state = state.clone();
            let web_jobs = jobs.clone();
            std::thread::spawn(move || web::serve(ui_listener, web_state, web_jobs, token));
            protocol::serve(peer_listener, state, jobs);
        }
        "resident-promote" if args.len() == 3 => {
            let spec: residents::Promote = serde_json::from_str(&args[2])?;
            println!(
                "{}",
                serde_json::to_string_pretty(&protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"resident_promote","spec":spec})
                )?)?
            );
        }
        "request" if args.len() == 3 => {
            let request: serde_json::Value = serde_json::from_str(&args[2])?;
            println!(
                "{}",
                protocol::request(&state, &args[0], &args[1], request)?
            );
        }
        "residents" if args.len() == 2 => {
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"resident_list"})
                )?
            );
        }
        "resident-class" if args.len() == 3 => {
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"resident_definition","args":serde_json::from_str::<serde_json::Value>(&args[2])?})
                )?
            );
        }
        "resident-get" if args.len() == 3 => {
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"resident_get","id":args[2]})
                )?
            );
        }
        "resident-create" => {
            let access = take_option(&mut args, "--access")?;
            let reasoning_effort = take_option(&mut args, "--reasoning-effort")?;
            let context: crate::context::Settings = take_option(&mut args, "--context")?
                .map(|s| serde_json::from_str(&s))
                .transpose()?
                .unwrap_or_else(crate::context::Settings::resident);
            let backend = take_option(&mut args, "--backend")?.unwrap_or_else(|| "codex".into());
            let auto = take_option(&mut args, "--auto-activate")?
                .map(|v| v.parse::<bool>())
                .transpose()?
                .unwrap_or(true);
            let id = take_option(&mut args, "--id")?.unwrap_or(state::random_hex()?);
            let identity = take_option(&mut args, "--identity-file")?
                .map(std::fs::read_to_string)
                .transpose()?
                .unwrap_or_default();
            let memory = take_option(&mut args, "--memory-file")?
                .map(std::fs::read_to_string)
                .transpose()?
                .unwrap_or_default();
            let quota = take_option(&mut args, "--quota")?
                .unwrap_or_else(|| "65536".into())
                .parse::<usize>()?;
            if args.len() != 5 {
                return Err("resident-create requires HOST:PORT PUBLIC_KEY NAME CWD MODEL".into());
            }
            println!(
                "{}",
                protocol::request(&state, &args[0], &args[1], {
                    let mut request = serde_json::json!({"op":"resident_create","spec":{"backend":backend,"reasoning_effort":reasoning_effort,"context":context,"id":id,"name":args[2],"cwd":args[3],"model":if args[4]=="-" {""}else{&args[4]},"identity":identity,"memory":memory,"quota_bytes":quota,"auto_activate":auto}});
                    if let Some(mode) = access {
                        request["spec"]["access"] = serde_json::json!(mode);
                    }
                    request
                })?
            );
        }
        "resident-update" => {
            let access = take_option(&mut args, "--access")?;
            let reasoning_effort = take_option(&mut args, "--reasoning-effort")?;
            let model = take_option(&mut args, "--model")?;
            let context: Option<crate::context::Settings> = take_option(&mut args, "--context")?
                .map(|s| serde_json::from_str(&s))
                .transpose()?;
            let identity = take_option(&mut args, "--identity-file")?
                .map(std::fs::read_to_string)
                .transpose()?;
            let memory = take_option(&mut args, "--memory-file")?
                .map(std::fs::read_to_string)
                .transpose()?;
            let name = take_option(&mut args, "--name")?;
            let auto = take_option(&mut args, "--auto-activate")?
                .map(|v| v.parse::<bool>())
                .transpose()?;
            let quota = take_option(&mut args, "--quota")?
                .map(|v| v.parse::<usize>())
                .transpose()?;
            if args.len() != 4 {
                return Err("resident-update requires HOST:PORT PUBLIC_KEY RESIDENT_ID EXPECTED_REVISION and update options".into());
            }
            let revision = args[3].parse::<u64>()?;
            println!(
                "{}",
                protocol::request(&state, &args[0], &args[1], {
                    let mut request = serde_json::json!({"op":"resident_update","id":args[2],"patch":{"expected_revision":revision,"reasoning_effort":reasoning_effort,"model":model,"context":context,"name":name,"identity":identity,"memory":memory,"quota_bytes":quota,"auto_activate":auto}});
                    if let Some(mode) = access {
                        request["patch"]["access"] = serde_json::json!(mode);
                    }
                    request
                })?
            );
        }
        "resident-message" => {
            let id = take_option(&mut args, "--id")?.unwrap_or(state::random_hex()?);
            let client =
                take_option(&mut args, "--client-id")?.unwrap_or_else(|| state.public_key().into());
            let subject = take_option(&mut args, "--subject")?.unwrap_or_else(|| "Message".into());
            if args.len() != 4 {
                return Err(
                    "resident-message requires HOST:PORT PUBLIC_KEY RESIDENT_ID BODY".into(),
                );
            }
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"mailbox_send","client_id":client,"message":{"id":id,"to":{"type":"resident","id":args[2]},"subject":subject,"body":args[3]}})
                )?
            );
        }
        "messages" if args.len() == 3 => {
            let request: serde_json::Value = serde_json::from_str(&args[2])?;
            println!(
                "{}",
                serde_json::to_string_pretty(&protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"messaging","args":request})
                )?)?
            );
        }
        "mailbox" if args.len() == 3 => {
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"resident_inbox","id":args[2]})
                )?
            );
        }
        "inbox" => {
            let client =
                take_option(&mut args, "--client-id")?.unwrap_or_else(|| state.public_key().into());
            let after = take_option(&mut args, "--after")?
                .unwrap_or_else(|| "0".into())
                .parse::<u64>()?;
            if args.len() != 2 {
                return Err("inbox requires HOST:PORT PUBLIC_KEY".into());
            }
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"client_inbox","client_id":client,"after":after})
                )?
            );
        }
        "inference-health" if args.len() == 2 => {
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"inference_health"})
                )?
            );
        }
        "inference-resume" => {
            let id = take_option(&mut args, "--id")?.unwrap_or(state::random_hex()?);
            if args.len() != 3 {
                return Err(
                    "inference-resume accepts HOST:PORT PUBLIC_KEY FAILED_RUN_ID [--id NEW_RUN_ID]"
                        .into(),
                );
            }
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"inference_resume","failed_run_id":args[2],"id":id})
                )?
            );
        }
        "resident-activate" => {
            let required_capabilities = take_requirements(&mut args)?;
            let op = if required_capabilities.is_empty() {
                "resident_activate"
            } else {
                "resident_activate_checked"
            };
            let activation = take_option(&mut args, "--id")?.unwrap_or(state::random_hex()?);
            let directions = take_option(&mut args, "--directions")?.unwrap_or_default();
            if args.len() != 3 {
                return Err("resident-activate requires HOST:PORT PUBLIC_KEY RESIDENT_ID".into());
            }
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    if required_capabilities.is_empty() {
                        serde_json::json!({"op":op,"id":args[2],"activation_id":activation,"directions":directions})
                    } else {
                        serde_json::json!({"op":op,"id":args[2],"activation_id":activation,"directions":directions,"required_capabilities":required_capabilities})
                    }
                )?
            );
        }
        "thread-result" if args.len() == 3 => {
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"thread_result","id":args[2]})
                )?
            );
        }
        "events" | "schedule" if args.len() == 3 => {
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":command,"args":serde_json::from_str::<serde_json::Value>(&args[2])?})
                )?
            );
        }
        "context" if args.len() == 4 => {
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"context","thread_id":args[2],"args":serde_json::from_str::<serde_json::Value>(&args[3])?})
                )?
            );
        }
        "thread-reasoning" if matches!(args.len(), 3 | 5) => {
            let mut request = serde_json::json!({"op":"thread_reasoning","id":args[2]});
            if args.len() == 5 {
                request["patch"] =
                    serde_json::json!({"expected_version":args[3],"reasoning_effort":args[4]});
            }
            println!(
                "{}",
                protocol::request(&state, &args[0], &args[1], request)?
            );
        }
        "start" => {
            let required_capabilities = take_requirements(&mut args)?;
            let completion_handoff = take_option(&mut args, "--complete-on-handoff")?
                .map(|value| serde_json::from_str(&value))
                .transpose()?;
            let reasoning_effort = take_option(&mut args, "--reasoning-effort")?;
            let context = take_option(&mut args, "--context")?
                .map(|v| serde_json::from_str(&v))
                .transpose()?;
            let backend = take_option(&mut args, "--backend")?.unwrap_or_else(|| "codex".into());
            let thread = take_option(&mut args, "--thread")?;
            let id = take_option(&mut args, "--id")?.unwrap_or(state::random_hex()?);
            if args.len() != 5 {
                return Err("start requires HOST:PORT PUBLIC_KEY CWD MODEL PROMPT".into());
            }
            let spec = jobs::Spec {
                completion_handoff,
                required_capabilities,
                reasoning_effort,
                attachments: vec![],
                resident_id: None,
                context,
                id: id.clone(),
                thread_id: thread.unwrap_or(id),
                backend,
                cwd: args[2].clone(),
                model: if args[3] == "-" {
                    String::new()
                } else {
                    args[3].clone()
                },
                prompt: args[4].clone(),
            };
            let op = spec.start_operation();
            println!(
                "{}",
                serde_json::to_string_pretty(&protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":op,"spec":spec})
                )?)?
            );
        }
        "import-transcript" => {
            use std::io::Read;
            if args.len() != 3 {
                return Err(
                    "import-transcript accepts HOST:PORT PUBLIC_KEY REQUEST_JSON_FILE".into(),
                );
            }
            let mut bytes = Vec::new();
            std::fs::File::open(&args[2])?
                .take(384 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 384 * 1024 {
                return Err("text import file exceeds 384 KiB".into());
            }
            let request: crate::jobs::transcript_import::Request = serde_json::from_slice(&bytes)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"transcript_import","spec":request})
                )?)?
            );
        }
        "import-codex" | "import-claude" => {
            let claude = command == "import-claude";
            let id = take_option(&mut args, "--id")?.unwrap_or(state::random_hex()?);
            if args.len() != if claude { 4 } else { 3 } {
                return Err(format!("{command} accepts HOST:PORT PUBLIC_KEY NATIVE_THREAD_ID{} and optional --id BOXEN_ID", if claude { " CWD" } else { "" }).into());
            }
            let mut spec = serde_json::json!({"id":id,"backend_thread_id":args[2]});
            if claude {
                spec["backend"] = "claude".into();
                spec["cwd"] = args[3].clone().into();
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"thread_import","spec":spec})
                )?)?
            );
        }
        "runs" if args.len() == 2 => {
            println!(
                "{}",
                serde_json::to_string_pretty(&protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"list"})
                )?)?
            );
        }
        "cancel" if args.len() == 3 => {
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"control","id":args[2],"action":{"type":"cancel"}})
                )?
            );
        }
        "steer" if args.len() == 4 => {
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"control","id":args[2],"action":{"type":"steer","text":args[3]}})
                )?
            );
        }
        "respond" if args.len() == 5 => {
            let request_id: serde_json::Value = serde_json::from_str(&args[3])?;
            let result: serde_json::Value = serde_json::from_str(&args[4])?;
            println!(
                "{}",
                protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":"control","id":args[2],"action":{"type":"respond","request_id":request_id,"result":result}})
                )?
            );
        }
        "watch" => {
            use std::io::Write;
            let mut after = take_option(&mut args, "--after")?
                .unwrap_or_else(|| "0".into())
                .parse::<u64>()?;
            let once = if let Some(index) = args.iter().position(|arg| arg == "--once") {
                args.remove(index);
                true
            } else {
                false
            };
            if args.len() != 3 {
                return Err("watch requires HOST:PORT PUBLIC_KEY RUN_ID".into());
            }
            jobs::valid_id(&args[2])?;
            state.require_trust(&args[1])?;
            enum WatchEnd {
                Complete,
                ConsumerClosed,
                OutputFailed(std::io::Error),
            }
            let mut delay = 500;
            loop {
                let outcome = (|| -> Result<WatchEnd> {
                    let mut session = protocol::connect(&state, &args[0], &args[1])?;
                    session.send(&serde_json::json!({"op":"watch","id":args[2],"after":after}))?;
                    loop {
                        let batch = protocol::result(session.receive()?)?;
                        delay = 500;
                        for event in batch["events"].as_array().ok_or("missing event batch")? {
                            let seq = event["seq"].as_u64().ok_or("missing event sequence")?;
                            if seq <= after {
                                continue;
                            }
                            if seq != after + 1 {
                                return Err("event sequence gap".into());
                            }
                            // Advance only after successful publication to the consumer.
                            if let Err(error) = writeln!(std::io::stdout(), "{event}") {
                                return Ok(if error.kind() == std::io::ErrorKind::BrokenPipe {
                                    WatchEnd::ConsumerClosed
                                } else {
                                    WatchEnd::OutputFailed(error)
                                });
                            }
                            after = seq;
                        }
                        if batch["done"] == true {
                            return Ok(WatchEnd::Complete);
                        }
                    }
                })();
                match outcome {
                    Ok(WatchEnd::OutputFailed(error)) => return Err(error.into()),
                    Ok(WatchEnd::Complete | WatchEnd::ConsumerClosed) => break,
                    // A socket EPIPE is a recoverable network failure. Only
                    // stdout closure above means the consumer stopped watching.
                    Err(error) if once || error.downcast_ref::<protocol::Rejected>().is_some() => {
                        return Err(error);
                    }
                    Err(error) => {
                        eprintln!(
                            "Machine unreachable; execution outcome unknown. Reconnecting after event {after}: {error}"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(delay));
                        delay = (delay * 2).min(5000);
                    }
                }
            }
        }
        "log-status" | "log-off" if args.len() == 2 => {
            let op = if command == "log-status" {
                "log_status"
            } else {
                "log_off"
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&protocol::request(
                    &state,
                    &args[0],
                    &args[1],
                    serde_json::json!({"op":op})
                )?)?
            );
        }
        "logs" | "log-file" => {
            let filter = log_filter(&mut args)?;
            let expected = if command == "logs" { 2 } else { 3 };
            if args.len() != expected {
                return Err("logs requires HOST:PORT PUBLIC_KEY; log-file additionally requires an absolute destination path".into());
            }
            if command == "log-file" {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&protocol::request(
                        &state,
                        &args[0],
                        &args[1],
                        serde_json::json!({"op":"log_file","path":args[2],"filter":filter})
                    )?)?
                );
            } else {
                use std::io::Write;
                let mut session = protocol::connect(&state, &args[0], &args[1])?;
                session.diagnostics(false);
                session.send(&serde_json::json!({"op":"logs","filter":filter}))?;
                let mut output = std::io::stdout().lock();
                loop {
                    let batch = protocol::result(session.receive()?)?;
                    if let Some(session) = batch.get("session") {
                        eprintln!(
                            "Attached to daemon diagnostics (session {session}); Ctrl-C detaches."
                        );
                    }
                    for record in batch["records"].as_array().ok_or("missing log records")? {
                        if let Err(error) =
                            writeln!(output, "{record}").and_then(|_| output.flush())
                        {
                            if error.kind() == std::io::ErrorKind::BrokenPipe {
                                return Ok(());
                            }
                            return Err(error.into());
                        }
                    }
                    if batch["done"] == true {
                        break;
                    }
                }
            }
        }
        _ => return Err("invalid command or arguments; use boxen --help".into()),
    }
    Ok(())
}

fn log_filter(args: &mut Vec<String>) -> Result<logging::Filter> {
    let mut value = serde_json::json!({});
    for (option, key) in [
        ("--level", "level"),
        ("--run", "run_id"),
        ("--thread", "thread_id"),
        ("--peer", "peer_id"),
    ] {
        if let Some(text) = take_option(args, option)? {
            value[key] = serde_json::json!(text);
        }
    }
    for (option, key) in [("--targets", "targets"), ("--events", "events")] {
        if let Some(text) = take_option(args, option)? {
            value[key] = serde_json::json!(text.split(',').collect::<Vec<_>>());
        }
    }
    if let Some(index) = args.iter().position(|arg| arg == "--payloads") {
        args.remove(index);
        value["payloads"] = serde_json::json!(true);
    }
    Ok(serde_json::from_value(value)?)
}

fn take_requirements(args: &mut Vec<String>) -> Result<runtime::Requirements> {
    let Some(names) = take_option(args, "--require")? else {
        return Ok(runtime::Requirements::new());
    };
    runtime::requirements(Some(&serde_json::json!(
        names.split(',').collect::<Vec<_>>()
    )))
}

fn take_option(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    let Some(index) = args.iter().position(|arg| arg == name) else {
        return Ok(None);
    };
    if index + 1 == args.len() {
        return Err(format!("{name} requires a value").into());
    }
    let value = args.remove(index + 1);
    args.remove(index);
    Ok(Some(value))
}
