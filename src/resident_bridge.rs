//! Per-activation MCP projection of the existing daemon-owned agent operations.
//! No global Codex config, new mail store, or independent execution authority.
use crate::{
    Result, agent_tools,
    jobs::{Jobs, Run, terminal},
    logging::Level,
    residents::Resident,
    state,
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub const TOKEN_ENV: &str = "BOXEN_RESIDENT_BRIDGE_TOKEN";

enum BridgeScope {
    Resident(Box<Resident>),
    Anonymous,
    CodexWork { resident: Option<Box<Resident>> },
}

impl BridgeScope {
    fn label(&self) -> &'static str {
        match self {
            Self::Resident(_) => "resident",
            Self::Anonymous | Self::CodexWork { .. } => "work",
        }
    }
    fn resident(&self) -> Option<&Resident> {
        match self {
            Self::Resident(resident) => Some(resident),
            Self::CodexWork { resident } => resident.as_deref(),
            Self::Anonymous => None,
        }
    }
    fn tools(&self, jobs: &Jobs) -> Vec<Value> {
        let specs = match self {
            Self::Resident(_) => agent_tools::daemon_tools(jobs, true),
            Self::Anonymous => agent_tools::daemon_tools(jobs, false),
            Self::CodexWork { resident } => {
                let mut specs = crate::work_tools::tools_for(jobs, resident.is_some());
                specs.push(if resident.is_some() {
                    agent_tools::campfire_tool()
                } else {
                    agent_tools::guest_campfire_tool()
                });
                specs
            }
        };
        specs
            .iter()
            .filter(|s| crate::access::Access::for_run(self.resident()).offers(s.name))
            .map(agent_tools::ToolSpec::to_mcp)
            .collect()
    }
    fn allows(&self, tool: &str) -> bool {
        match self {
            Self::CodexWork { .. } => crate::work_tools::is_tool(tool) || tool == "boxen_campfire",
            Self::Anonymous => {
                crate::work_tools::is_tool(tool)
                    || agent_tools::is_observation_tool(tool)
                    || tool == "boxen_campfire"
            }
            Self::Resident(_) => true,
        }
    }
}

pub struct Bridge {
    pub token: String,
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    bound_run: Arc<Mutex<Option<Arc<Run>>>>,
}
impl Bridge {
    pub fn start(jobs: Arc<Jobs>, run: Arc<Run>, resident: Resident) -> Result<Self> {
        let record = run.snapshot().record;
        if record.resident.as_ref().map(|r| r.id.as_str()) != Some(resident.id.as_str())
            || record.owner != resident.owner
            || record.resident.as_ref().is_none_or(|r| r.access != resident.access)
        {
            return Err("resident bridge scope does not match the accepted activation".into());
        }
        Self::start_scoped(jobs, run, BridgeScope::Resident(Box::new(resident)))
    }
    pub fn start_work(jobs: Arc<Jobs>, run: Arc<Run>) -> Result<Self> {
        Self::start_scoped(jobs, run, BridgeScope::Anonymous)
    }
    pub fn start_codex_work(jobs: Arc<Jobs>, run: Arc<Run>) -> Result<Self> {
        let resident = run.snapshot().record.resident.map(Box::new);
        Self::start_scoped(jobs, run, BridgeScope::CodexWork { resident })
    }
    fn start_scoped(jobs: Arc<Jobs>, run: Arc<Run>, scope: BridgeScope) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let token = state::random_hex()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let secret = token.clone();
        let bound_run = Arc::new(Mutex::new(Some(run.clone())));
        let current = bound_run.clone();
        let label = scope.label();
        run.diagnostic(
            Level::Info,
            "resident_bridge.started",
            || json!({"address":address.to_string(),"scope":label}),
            || Value::Null,
        );
        let thread = std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                if stopping.load(Ordering::Acquire) {
                    break;
                }
                let result = serve(&mut stream, &secret, &jobs, &run, &current, &scope);
                if let Err(error) = result {
                    run.diagnostic(
                        Level::Warn,
                        "resident_bridge.request_failed",
                        || json!({"error":error.to_string()}),
                        || Value::Null,
                    );
                }
            }
            run.diagnostic(
                Level::Info,
                "resident_bridge.stopped",
                || json!({}),
                || Value::Null,
            );
        });
        Ok(Self {
            token,
            address,
            stop,
            thread: Some(thread),
            bound_run,
        })
    }
    pub(crate) fn bind_work(&self, run: Option<Arc<Run>>) {
        *self.bound_run.lock().unwrap() = run;
    }
    pub fn acp_config(&self) -> Value {
        json!({
            "name": "boxen",
            "type": "http",
            "url": format!("http://{}/mcp", self.address),
            "headers": [{"name":"Authorization","value":format!("Bearer {}", self.token)}],
        })
    }
    pub fn claude_config(&self) -> Value {
        json!({"type":"http","url":format!("http://{}/mcp",self.address),
            "headers":{"Authorization":format!("Bearer {}",self.token)}})
    }
    pub fn config(&self) -> Value {
        json!({"url":format!("http://{}/mcp",self.address),"bearer_token_env_var":TOKEN_ENV,"enabled":true,"required":true,"startup_timeout_sec":15,"tool_timeout_sec":60,
            "default_tools_approval_mode":"approve"})
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn reply(stream: &mut TcpStream, status: &str, value: Option<Value>) -> Result<()> {
    let body = value
        .map(|v| serde_json::to_vec(&v))
        .transpose()?
        .unwrap_or_default();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    stream.flush()?;
    Ok(())
}
fn reject(
    reader: &mut BufReader<&mut TcpStream>,
    status: &str,
    length: Option<usize>,
    deadline: Instant,
) -> Result<()> {
    reply(reader.get_mut(), status, None)?;
    // Deliver the response before waiting for a body (including clients waiting
    // for a response before sending it). Closing with unread socket data can
    // otherwise replace the HTTP rejection with a TCP reset on some platforms.
    reader.get_mut().shutdown(Shutdown::Write)?;
    let mut left = length.unwrap_or(1024 * 1024).min(1024 * 1024);
    let mut buffer = [0; 8192];
    while left > 0 {
        reader
            .get_mut()
            .set_read_timeout(Some(remaining(deadline)?))?;
        let size = left.min(buffer.len());
        let n = reader.read(&mut buffer[..size])?;
        if n == 0 {
            break;
        }
        left -= n;
    }
    Ok(())
}
fn serve(
    stream: &mut TcpStream,
    token: &str,
    jobs: &Arc<Jobs>,
    run: &Arc<Run>,
    bound_run: &Mutex<Option<Arc<Run>>>,
    scope: &BridgeScope,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut reader = BufReader::new(&mut *stream);
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        reader
            .get_mut()
            .set_read_timeout(Some(remaining(deadline)?))?;
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Err("bridge request headers ended early".into());
        }
        let mut consumed = 0;
        for byte in available {
            header.push(*byte);
            consumed += 1;
            if header.len() > 16384 {
                return Err("bridge headers exceed their bound".into());
            }
            if header.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        reader.consume(consumed);
    }
    let header = String::from_utf8(header)?;
    let mut lines = header.split("\r\n");
    let request_line = lines.next().ok_or("bridge request line unavailable")?;
    let mut authorized = false;
    let mut length = None;
    let mut host_ok = false;
    for line in lines.filter(|line| !line.is_empty()) {
        if let Some((name, value)) = line.split_once(':') {
            match name.to_ascii_lowercase().as_str() {
                "authorization" => authorized = value.trim() == format!("Bearer {token}"),
                "host" => host_ok = value.trim() == stream_address(&reader)?,
                "content-length" => {
                    if length.is_some() {
                        return Err("bridge content length repeated".into());
                    }
                    length = Some(value.trim().parse::<usize>()?);
                }
                "transfer-encoding" => {
                    return Err("bridge accepts bounded content-length requests".into());
                }
                "origin" => {
                    return Err(
                        "bridge is an authenticated runtime endpoint, not a browser origin".into(),
                    );
                }
                _ => {}
            }
        }
    }
    let rejection = if !authorized || !host_ok {
        Some("401 Unauthorized")
    } else if request_line != "POST /mcp HTTP/1.1" {
        Some("405 Method Not Allowed")
    } else {
        None
    };
    if let Some(status) = rejection {
        run.diagnostic(
            Level::Warn,
            "resident_bridge.request_rejected",
            || json!({"status":status}),
            || Value::Null,
        );
        return reject(&mut reader, status, length, deadline);
    }
    let size = length.ok_or("bridge content length unavailable")?;
    if size > 1024 * 1024 {
        return Err("bridge request exceeds 1 MiB".into());
    }
    let mut bytes = vec![0; size];
    let mut offset = 0;
    while offset < size {
        reader
            .get_mut()
            .set_read_timeout(Some(remaining(deadline)?))?;
        let n = reader.read(&mut bytes[offset..])?;
        if n == 0 {
            return Err("bridge request body ended early".into());
        }
        offset += n;
    }
    drop(reader);
    let request: Value = serde_json::from_slice(&bytes)?;
    let Some(id) = request.get("id") else {
        return reply(stream, "202 Accepted", None);
    };
    let result = match request["method"].as_str().unwrap_or("") {
        "initialize" => Ok(
            json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"boxen-resident","version":env!("CARGO_PKG_VERSION")}}),
        ),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": scope.tools(jobs)})),
        "tools/call" => {
            let bound = bound_run.lock().unwrap().clone();
            match bound {
                Some(bound) => call(jobs, &bound, scope, id, &request["params"]),
                None => Err("No active prompt currently owns new Boxen tool calls".into()),
            }
        }
        _ => Err("bridge method is unavailable".into()),
    };
    let response = match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(error) => {
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":error.to_string()}})
        }
    };
    reply(stream, "200 OK", Some(response))
}
fn stream_address(reader: &BufReader<&mut TcpStream>) -> Result<String> {
    Ok(reader.get_ref().local_addr()?.to_string())
}
fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|v| !v.is_zero())
        .ok_or_else(|| "bridge request deadline elapsed".into())
}

fn call(
    jobs: &Arc<Jobs>,
    run: &Arc<Run>,
    scope: &BridgeScope,
    id: &Value,
    params: &Value,
) -> Result<Value> {
    let snapshot = run.snapshot();
    if terminal(&snapshot.status) {
        return Err("The run has ended; its bridge no longer accepts tool effects".into());
    }
    let call_id = format!("mcp:{id}");
    if call_id.len() > 512 {
        return Err("bridge call ID exceeds its bound".into());
    }
    if let Some(old) = run
        .retained_events("resident_bridge_call")?
        .into_iter()
        .find(|e| e.data["call_id"] == call_id)
    {
        if old.data["params"] != *params {
            return Err("bridge call ID already identifies another input".into());
        }
        return match run
            .retained_events("resident_bridge_result")?
            .into_iter()
            .find(|e| e.data["call_id"] == call_id)
        {
            Some(result) => Ok(result.data["result"].clone()),
            None => Ok(
                json!({"isError":true,"content":[{"type":"text","text":"The earlier tool outcome is unknown. This retry did not repeat its effects."}]}),
            ),
        };
    }
    let tool = params["name"]
        .as_str()
        .ok_or("bridge tool name unavailable")?;
    run.append(
        "resident_bridge_call",
        json!({"call_id":call_id,"params":params}),
    )?;
    let args = params["arguments"].clone();
    let result = if !scope.allows(tool) {
        Err("This run-scoped bridge does not expose that tool".into())
    } else {
        agent_tools::dispatch(jobs, run, scope.resident(), &call_id, tool, args)
    };
    let success = result.is_ok();
    let output = match result {
        Ok(v) => v,
        Err(e) => json!({"error":e.to_string()}),
    };
    let result = json!({"isError":!success,"content":[{"type":"text","text":output.to_string()}]});
    run.append(
        "resident_bridge_result",
        json!({"call_id":call_id,"tool":tool,"result":result}),
    )?;
    run.diagnostic(
        if success { Level::Info } else { Level::Warn },
        "resident_bridge.tool_completed",
        || json!({"call_id":call_id,"tool":tool,"success":success}),
        || output,
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymous_bridge_allows_observations_and_codex_work_excludes_resident_threads() {
        let dir = std::env::temp_dir().join(format!(
            "boxen-bridge-scope-{}",
            state::random_hex().unwrap()
        ));
        let jobs = Jobs::open(dir.clone(), "codex".into(), "0".repeat(64)).unwrap();

        let anon = BridgeScope::Anonymous;
        let anon_names: Vec<_> = anon
            .tools(&jobs)
            .into_iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        assert!(anon_names.iter().any(|n| n == "boxen_observations"));
        assert!(anon_names.iter().any(|n| n == "boxen_adapter"));
        assert!(anon_names.iter().any(|n| n == "boxen_work"));
        assert!(anon_names.iter().any(|n| n == "boxen_threads"));
        assert!(!anon_names.iter().any(|n| n == "boxen_continuity"));
        assert!(anon.allows("boxen_observations"));
        assert!(anon.allows("boxen_adapter"));
        assert!(!anon.allows("boxen_continuity"));

        let resident = jobs
            .create_resident(
                &"0".repeat(64),
                serde_json::from_value(json!({
                    "id":"1".repeat(64),
                    "name":"Fixture resident",
                    "cwd":std::env::temp_dir(),
                }))
                .unwrap(),
            )
            .unwrap();
        let codex_resident_work = BridgeScope::CodexWork {
            resident: Some(Box::new(resident)),
        };
        let crw_names: Vec<_> = codex_resident_work
            .tools(&jobs)
            .into_iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        assert!(crw_names.iter().any(|n| n == "boxen_work"));
        assert!(!crw_names.iter().any(|n| n == "boxen_threads"));
        assert!(!crw_names.iter().any(|n| n == "boxen_observations"));
        assert!(!codex_resident_work.allows("boxen_observations"));
        assert!(codex_resident_work.allows("boxen_campfire"));
        assert!(crw_names.iter().any(|n| n == "boxen_campfire"));

        let codex_anon_work = BridgeScope::CodexWork { resident: None };
        let caw_names: Vec<_> = codex_anon_work
            .tools(&jobs)
            .into_iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        assert!(caw_names.iter().any(|n| n == "boxen_threads"));

        assert!(codex_anon_work.allows("boxen_campfire"));
        assert!(caw_names.iter().any(|n| n == "boxen_campfire"));

        std::fs::remove_dir_all(dir).unwrap();
    }
}
