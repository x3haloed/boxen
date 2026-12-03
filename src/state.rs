use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Serialize, Deserialize)]
struct Identity {
    private: String,
    public: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub removed: bool,
    #[serde(default)]
    pub endpoint_revision: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub knowledge: bool,
}

pub struct State {
    directory: PathBuf,
    identity: Identity,
    pub(crate) peer_addresses: Mutex<crate::peer_addresses::Cache>,
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn key(value: &str) -> Result<Vec<u8>> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err("expected a 64-character lowercase hexadecimal public key".into());
    }
    (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&value[i..i + 2], 16).map_err(Into::into))
        .collect()
}

pub fn random_hex() -> Result<String> {
    Ok(hex(&snow::Builder::new(crate::protocol::params())
        .generate_keypair()?
        .private))
}

pub(crate) fn private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    crate::logging::record(
        crate::logging::Level::Trace,
        crate::logging::Target::State,
        "file.created",
        crate::logging::Context::default(),
        || serde_json::json!({"path":path,"bytes":bytes.len()}),
        || serde_json::Value::Null,
    );
    Ok(())
}

pub(crate) fn publish_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let temporary = path.with_extension(format!("pending-{}", random_hex()?));
    write_new(&temporary, bytes)?;
    let published = fs::hard_link(&temporary, path);
    fs::remove_file(temporary)?;
    published?;
    Ok(())
}

pub(crate) fn replace_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let temporary = PathBuf::from(format!("{}.pending-{}", path.display(), random_hex()?));
    if let Err(error) = write_new(&temporary, bytes) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(())
}

pub(crate) fn append_jsonl(path: &Path, line: &str) -> Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    writeln!(file, "{line}")?;
    file.sync_data()?;
    Ok(())
}

pub(crate) fn read_jsonl_recover(
    path: &Path,
    max_line: Option<usize>,
    limit_error: &str,
    mut visit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    use std::io::{BufRead, BufReader, Read};
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut complete = 0u64;
    loop {
        let mut line = Vec::new();
        let read = match max_line {
            Some(limit) => reader
                .by_ref()
                .take(limit as u64 + 1)
                .read_until(b'\n', &mut line)?,
            None => reader.read_until(b'\n', &mut line)?,
        };
        if read == 0 {
            break;
        }
        if max_line.is_some_and(|limit| line.len() > limit) {
            return Err(limit_error.into());
        }
        if !line.ends_with(b"\n") {
            OpenOptions::new()
                .write(true)
                .open(path)?
                .set_len(complete)?;
            break;
        }
        visit(&line)?;
        complete += line.len() as u64;
    }
    Ok(())
}

pub(crate) fn read_regular_file(
    path: &Path,
    limit: u64,
    not_file_error: &str,
    too_large_error: &str,
    grew_error: &str,
) -> Result<Vec<u8>> {
    use std::io::Read;
    // Nonblocking open prevents a raced FIFO replacement from hanging the daemon.
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(not_file_error.into());
    }
    if metadata.len() > limit {
        return Err(too_large_error.into());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(grew_error.into());
    }
    Ok(bytes)
}

impl State {
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    pub fn open(directory: PathBuf) -> Result<Self> {
        private_dir(&directory)?;
        private_dir(&directory.join("peers"))?;
        let path = directory.join("identity.json");
        if !path.exists() {
            let pair = snow::Builder::new(crate::protocol::params()).generate_keypair()?;
            let identity = Identity {
                private: hex(&pair.private),
                public: hex(&pair.public),
            };
            let temporary = directory.join(format!(".identity-{}", random_hex()?));
            write_new(&temporary, &serde_json::to_vec_pretty(&identity)?)?;
            // Publish a complete identity without overwriting another initializer.
            let published = fs::hard_link(&temporary, &path);
            fs::remove_file(&temporary)?;
            if let Err(error) = published
                && error.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(error.into());
            }
        }
        let identity: Identity = serde_json::from_slice(&fs::read(path)?)?;
        key(&identity.private)?;
        key(&identity.public)?;
        Ok(Self {
            directory,
            identity,
            peer_addresses: Mutex::default(),
        })
    }
    /// A local client's authorization survives a daemon restart. Delete this file
    /// while stopped to revoke local clients; never expose its contents in logs.
    pub fn control_token(&self) -> Result<String> {
        let path = self.directory.join("control-token");
        if !path.exists() {
            match publish_new(&path, random_hex()?.as_bytes()) {
                Ok(()) => {}
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists) => {}
                Err(error) => return Err(error),
            }
        }
        let token = fs::read_to_string(path)?;
        key(&token)?;
        Ok(token)
    }
    pub fn public_key(&self) -> &str {
        &self.identity.public
    }
    pub fn private_key(&self) -> Result<Vec<u8>> {
        key(&self.identity.private)
    }
    pub fn trust(&self, public: &str, label: &str) -> Result<()> {
        crate::network::admit(self, public, label)
    }
    pub fn untrust(&self, public: &str) -> Result<()> {
        crate::network::remove(self, public)
    }
    pub fn require_trust(&self, public: &str) -> Result<()> {
        key(public)?;
        let own = self
            .directory
            .join("peers")
            .join(format!("{}.json", self.public_key()));
        if own.exists() && crate::network::member(self, self.public_key())?.removed {
            return Err("this machine has been removed from the network".into());
        }
        if crate::network::member(self, public)?.removed {
            return Err("peer is not an active network member".into());
        }
        Ok(())
    }
    pub fn peers(&self) -> Result<Vec<Peer>> {
        Ok(crate::network::members(self)?
            .into_iter()
            .filter(|p| p.key != self.public_key() && !p.removed)
            .collect())
    }
    pub fn peer_address(&self, id: &str) -> Result<Option<String>> {
        if id == self.public_key() {
            return Ok(None);
        }
        let Ok(peer) = crate::network::member(self, id) else {
            return Ok(None);
        };
        Ok((!peer.removed && !peer.address.is_empty()).then_some(peer.address))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistence_helpers_replace_recover_and_bound() {
        let root = std::env::temp_dir().join(format!("boxen-state-test-{}", random_hex().unwrap()));
        private_dir(&root).unwrap();

        let target = root.join("item.json");
        replace_file(&target, b"{\"v\":1}").unwrap();
        replace_file(&target, b"{\"v\":2}").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{\"v\":2}");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);

        let log = root.join("events.jsonl");
        append_jsonl(&log, "{\"n\":1}").unwrap();
        append_jsonl(&log, "{\"n\":2}").unwrap();
        OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(b"{\"n\":3")
            .unwrap();
        let mut seen = Vec::new();
        read_jsonl_recover(&log, Some(64), "too long", |line| {
            let v: serde_json::Value = serde_json::from_slice(line)?;
            seen.push(v["n"].as_u64().unwrap());
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, vec![1, 2]);
        assert_eq!(fs::read(&log).unwrap(), b"{\"n\":1}\n{\"n\":2}\n");

        assert!(
            read_regular_file(&target, 3, "not file", "too large", "grew")
                .unwrap_err()
                .to_string()
                .contains("too large")
        );
        assert!(
            read_regular_file(&root, 64, "not file", "too large", "grew")
                .unwrap_err()
                .to_string()
                .contains("not file")
        );
        assert_eq!(
            read_regular_file(&target, 64, "not file", "too large", "grew").unwrap(),
            b"{\"v\":2}"
        );

        fs::remove_dir_all(&root).unwrap();
    }
}
