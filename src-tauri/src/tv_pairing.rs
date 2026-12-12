use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

pub const REQUEST_TTL: Duration = Duration::from_secs(90);

#[derive(Debug, PartialEq, Eq)]
pub enum PairError {
    Pending,
    NeedsApproval,
    Blocked,
    Expired,
    Storage(String),
}

impl PairError {
    pub fn message(&self) -> &str {
        match self {
            Self::Pending => "电视正在处理另一条配对申请。",
            Self::NeedsApproval => "授权已失效或尚未配对，请在电视上重新确认。",
            Self::Blocked => "电视已永久拒绝这次安装，可在电视的「设置 → 网络 → 手机遥控」中解除拒绝。",
            Self::Expired => "配对申请已失效，请重新申请。",
            Self::Storage(error) => error,
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Decision {
    Allow,
    Deny,
    Block,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Prompt {
    pub id: Uuid,
    pub name: String,
    pub code: String,
    pub short_id: String,
}

pub struct PairRequest {
    pub id: Uuid,
    pub install: String,
    pub name: String,
    pub credential: [u8; 32],
    pub comparison: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PairStatus {
    Waiting,
    Approved,
    Denied,
    Blocked,
    Expired,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneRecord {
    pub id: String,
    pub name: String,
    pub changed_at: u64,
    pub last_connected_at: Option<u64>,
    pub blocked: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct StoredPhone {
    name: String,
    changed_at: u64,
    last_connected_at: Option<u64>,
    // None represents a permanent block of this installation.
    credential: Option<[u8; 32]>,
}

#[derive(Deserialize, Serialize)]
struct StoredPairings {
    version: u32,
    phones: BTreeMap<String, StoredPhone>,
}

struct Attempt {
    prompt: Prompt,
    install: String,
    credential: [u8; 32],
    status: PairStatus,
    expires: Instant,
}

pub struct Pairings {
    file: PathBuf,
    phones: BTreeMap<String, StoredPhone>,
    attempt: Option<Attempt>,
}

pub fn load_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match File::open(path) {
        Ok(file) => serde_json::from_reader(BufReader::new(file))
            .map(Some)
            .map_err(|err| err.to_string()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

pub fn save_json<T: Serialize>(path: &Path, data: &T) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| "remote data lives in an application directory".to_owned())?;
    fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|err| err.to_string())?;
    serde_json::to_writer(&mut file, data).map_err(|err| err.to_string())?;
    file.flush()
        .and_then(|_| file.as_file().sync_all())
        .map_err(|err| err.to_string())?;
    file.persist(path).map_err(|err| err.to_string())?;
    Ok(())
}

pub fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Pairings {
    pub fn load(file: PathBuf) -> Result<Self, PairError> {
        let stored: Option<StoredPairings> = load_json(&file).map_err(PairError::Storage)?;
        let phones = match stored {
            Some(stored) if stored.version == 1 => stored.phones,
            Some(_) => return Err(PairError::Storage("无法读取此版本的手机授权记录。".into())),
            None => BTreeMap::new(),
        };
        Ok(Self {
            file,
            phones,
            attempt: None,
        })
    }

    pub fn records(&self) -> Vec<PhoneRecord> {
        self.phones
            .iter()
            .map(|(id, phone)| PhoneRecord {
                id: id.clone(),
                name: phone.name.clone(),
                changed_at: phone.changed_at,
                last_connected_at: phone.last_connected_at,
                blocked: phone.credential.is_none(),
            })
            .collect()
    }

    pub fn pending(&self, now: Instant) -> Option<Prompt> {
        self.attempt
            .as_ref()
            .filter(|a| now < a.expires && a.status == PairStatus::Waiting)
            .map(|a| a.prompt.clone())
    }

    pub fn can_request(&self, install: &str, now: Instant) -> Result<(), PairError> {
        if self
            .phones
            .get(install)
            .is_some_and(|phone| phone.credential.is_none())
        {
            return Err(PairError::Blocked);
        }
        if self.pending(now).is_some() {
            return Err(PairError::Pending);
        }
        Ok(())
    }

    pub fn request(&mut self, request: PairRequest, now: Instant) -> Result<Prompt, PairError> {
        self.can_request(&request.install, now)?;
        let prompt = Prompt {
            id: request.id,
            name: request.name,
            code: request.comparison,
            short_id: request.install.chars().take(6).collect(),
        };
        self.attempt = Some(Attempt {
            prompt: prompt.clone(),
            install: request.install,
            credential: request.credential,
            status: PairStatus::Waiting,
            expires: now + REQUEST_TTL,
        });
        Ok(prompt)
    }

    pub fn decide(&mut self, id: Uuid, decision: Decision, now: Instant) -> Result<(), PairError> {
        let attempt = self
            .attempt
            .as_mut()
            .filter(|a| a.prompt.id == id && now < a.expires && a.status == PairStatus::Waiting)
            .ok_or(PairError::Expired)?;
        let status = match decision {
            Decision::Deny => PairStatus::Denied,
            Decision::Allow | Decision::Block => {
                let mut phones = self.phones.clone();
                phones.insert(
                    attempt.install.clone(),
                    StoredPhone {
                        name: attempt.prompt.name.clone(),
                        changed_at: unix_seconds(),
                        last_connected_at: None,
                        credential: match decision {
                            Decision::Allow => Some(attempt.credential),
                            _ => None,
                        },
                    },
                );
                save_json(
                    &self.file,
                    &StoredPairings {
                        version: 1,
                        phones: phones.clone(),
                    },
                )
                .map_err(PairError::Storage)?;
                self.phones = phones;
                match decision {
                    Decision::Allow => PairStatus::Approved,
                    _ => PairStatus::Blocked,
                }
            }
        };
        attempt.status = status;
        Ok(())
    }

    pub fn status(
        &self,
        id: Uuid,
        install: &str,
        credential: &[u8; 32],
        now: Instant,
    ) -> PairStatus {
        self.attempt
            .as_ref()
            .filter(|a| {
                a.prompt.id == id
                    && now < a.expires
                    && a.install == install
                    && bool::from(a.credential.ct_eq(credential))
            })
            .map_or_else(
                || {
                    if self.check(install, credential).is_ok() {
                        PairStatus::Approved
                    } else {
                        PairStatus::Expired
                    }
                },
                |a| a.status,
            )
    }

    pub fn cancel(
        &mut self,
        id: Uuid,
        install: &str,
        credential: &[u8; 32],
        now: Instant,
    ) -> Result<(), PairError> {
        if self.status(id, install, credential, now) != PairStatus::Waiting {
            return Ok(());
        }
        self.decide(id, Decision::Deny, now)
    }

    pub fn check(&self, install: &str, credential: &[u8; 32]) -> Result<&str, PairError> {
        match self.phones.get(install) {
            Some(record) => match record.credential {
                Some(expected) if expected.ct_eq(credential).into() => Ok(&record.name),
                None => Err(PairError::Blocked),
                _ => Err(PairError::NeedsApproval),
            },
            None => Err(PairError::NeedsApproval),
        }
    }

    pub fn connected(&mut self, install: &str) -> Result<(), PairError> {
        let mut phones = self.phones.clone();
        if let Some(phone) = phones.get_mut(install) {
            phone.last_connected_at = Some(unix_seconds());
            self.save(phones)?;
        }
        Ok(())
    }

    pub fn remove(&mut self, install: &str, blocked: bool) -> Result<(), PairError> {
        if self
            .phones
            .get(install)
            .is_some_and(|phone| phone.credential.is_none() == blocked)
        {
            let mut phones = self.phones.clone();
            phones.remove(install);
            self.save(phones)?;
            if self
                .attempt
                .as_ref()
                .is_some_and(|attempt| attempt.install == install)
            {
                self.attempt = None;
            }
        }
        Ok(())
    }

    fn save(&mut self, phones: BTreeMap<String, StoredPhone>) -> Result<(), PairError> {
        let stored = StoredPairings { version: 1, phones };
        save_json(&self.file, &stored).map_err(PairError::Storage)?;
        self.phones = stored.phones;
        Ok(())
    }
}
