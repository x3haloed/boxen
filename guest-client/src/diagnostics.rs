use boxen_guest_transport::{diagnostic_error, now_seconds};
use serde_json::{Value, json};
use std::{
    error::Error,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const LOG_LIMIT: u64 = 512 * 1024;

pub struct Diagnostics {
    path: PathBuf,
    retry_at: Option<Instant>,
}

impl Diagnostics {
    pub fn new(channel: &Path) -> Self {
        Self {
            path: channel.join("sync.log"),
            retry_at: None,
        }
    }

    pub fn event(&mut self, event: &'static str, fields: Value) {
        if self.retry_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let mut line = json!({"at_unix": now_seconds(), "event": event, "fields": fields})
            .to_string()
            .into_bytes();
        line.push(b'\n');
        match self.append(&line) {
            Ok(()) => self.retry_at = None,
            Err(error) => {
                eprintln!(
                    "Guest Chat diagnostic log unavailable ({:?}).",
                    error.kind()
                );
                self.retry_at = Some(Instant::now() + Duration::from_secs(30));
            }
        }
    }

    pub fn failure(&mut self, stage: &'static str, error: &(dyn Error + 'static)) {
        // Application and parser errors may contain local paths or string values.
        // Only transport-owned redacted descriptions and numeric OS codes cross here.
        let detail = diagnostic_error(error);
        let io = error.downcast_ref::<io::Error>();
        self.event(
            "sync_error",
            json!({
                "stage": stage,
                "transport": detail,
                "io_kind": io.map(|error| format!("{:?}", error.kind())),
                "os_code": io.and_then(io::Error::raw_os_error),
            }),
        );
    }

    fn append(&self, line: &[u8]) -> io::Result<()> {
        if fs::metadata(&self.path)
            .is_ok_and(|metadata| metadata.len() + line.len() as u64 > LOG_LIMIT)
        {
            let previous = self.path.with_extension("log.1");
            match fs::remove_file(&previous) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            fs::rename(&self.path, previous)?;
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&self.path)?.write_all(line)
    }
}
