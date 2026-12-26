//! Host-only credential grants. Neither a secret nor a token redeemable for it
//! is ever returned to an agent, inserted into the shell environment, or
//! written to the ordinary interaction journal.
use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(not(test))]
#[path = "credentials/vault.rs"]
mod store;
#[cfg(test)]
#[path = "credentials/mock.rs"]
mod store;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod vault;

pub(crate) const CAN_REMEMBER: bool = true;
pub(crate) const MAX_SECRET_BYTES: usize = 4096;
const MAX_PENDING: usize = 64;
const LIFETIME: Duration = Duration::from_secs(120);

/// Not Clone, Display, Serialize or Deref. Explicit access is reserved for
/// the trusted service adapter at the point of use.
pub(crate) struct Secret(Zeroizing<String>);

impl Secret {
    pub(crate) fn new(value: String) -> Result<Self> {
        let value = Zeroizing::new(value);
        ensure!(
            !value.is_empty()
                && value.len() <= MAX_SECRET_BYTES
                && value.bytes().all(|b| b.is_ascii_graphic()),
            "invalid credential"
        );
        Ok(Self(value))
    }

    pub(crate) fn expose(&self) -> &str {
        self.0.as_str()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([redacted])")
    }
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub(crate) struct Pending {
    pub id: Uuid,
    pub service: String,
    pub origin: String,
    pub purpose: String,
    #[serde(default)]
    pub can_remember: bool,
}

/// Only explicit local gateway profiles may use HTTP on a numeric loopback.
pub(crate) fn gateway_origin_allowed(service: &str, url: &reqwest::Url) -> bool {
    matches!(service, "magpie-gateway" | "ollama-gateway")
        && url.scheme() == "http"
        && url.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        })
}

/// The origin must come from the trusted adapter's resolved endpoint,
/// never from a tool argument. Do not silently discard a URL's path or userinfo.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Scope {
    home: PathBuf,
    service: String,
    origin: String,
}

impl Scope {
    fn new(home: &Path, service: &str, origin: &str) -> Result<Self> {
        ensure!(
            !service.is_empty()
                && service.len() <= 96
                && service
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "invalid credential service"
        );
        ensure!(
            origin.len() <= 512
                && reqwest::Url::parse(origin).is_ok_and(|url| {
                    (url.scheme() == "https" || gateway_origin_allowed(service, &url))
                        && url.origin().ascii_serialization() == origin
                }),
            "invalid credential origin"
        );
        Ok(Self {
            home: home.to_owned(),
            service: service.to_owned(),
            origin: origin.to_owned(),
        })
    }
}

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| anyhow!("credential store unavailable"))?
}

pub(crate) async fn configured(home: &Path, service: &str, origin: &str) -> Result<bool> {
    let scope = Scope::new(home, service, origin)?;
    blocking(move || store::configured(&scope)).await
}

pub(crate) async fn lookup(home: &Path, service: &str, origin: &str) -> Result<Option<Secret>> {
    let scope = Scope::new(home, service, origin)?;
    blocking(move || store::lookup(&scope)).await
}

/// Synchronous worker and compressor constructors cannot await. Keep this
/// path read-only and allow Tokio to hand off its worker during OS access.
pub(crate) fn lookup_binding(home: &Path, service: &str, origin: &str) -> Result<Option<Secret>> {
    let scope = Scope::new(home, service, origin)?;
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(|| store::lookup(&scope))
    } else {
        store::lookup(&scope)
    }
}

pub(crate) async fn save(home: &Path, service: &str, origin: &str, value: String) -> Result<()> {
    let secret = Secret::new(value)?;
    let scope = Scope::new(home, service, origin)?;
    blocking(move || store::save(&scope, &secret)).await
}

pub(crate) async fn install_new(
    home: &Path,
    service: &str,
    origin: &str,
    secret: Secret,
) -> Result<()> {
    let scope = Scope::new(home, service, origin)?;
    blocking(move || {
        if !store::configured(&scope)? {
            store::add(&scope, &secret)?;
        }
        let saved = store::lookup(&scope)?;
        ensure!(
            saved.is_some_and(|value| value.expose() == secret.expose()),
            "An existing key differs. Review it in Credentials before continuing."
        );
        Ok(())
    })
    .await
}

pub(crate) async fn delete(home: &Path, service: &str, origin: &str) -> Result<()> {
    let scope = Scope::new(home, service, origin)?;
    blocking(move || store::delete(&scope)).await
}

struct Request {
    home: PathBuf,
    metadata: Pending,
    deadline: Instant,
    submitting: bool,
    send: oneshot::Sender<Secret>,
}

static REQUESTS: Mutex<Vec<Request>> = Mutex::new(Vec::new());

fn requests() -> MutexGuard<'static, Vec<Request>> {
    let mut registry = REQUESTS.lock().unwrap_or_else(|err| err.into_inner());
    let now = Instant::now();
    registry.retain(|r| r.deadline > now && !r.send.is_closed());
    registry
}

pub(crate) fn pending(home: &Path) -> Vec<Pending> {
    requests()
        .iter()
        .filter(|r| r.home == home && !r.submitting)
        .map(|r| r.metadata.clone())
        .collect()
}

pub(crate) fn has_pending(home: &Path, id: Uuid) -> bool {
    requests()
        .iter()
        .any(|r| r.home == home && r.metadata.id == id && !r.submitting)
}

fn take(home: &Path, id: Uuid) -> Result<Request> {
    let mut entries = requests();
    let index = entries
        .iter()
        .position(|r| r.home == home && r.metadata.id == id)
        .ok_or_else(|| anyhow!("credential request unavailable"))?;
    Ok(entries.remove(index))
}

pub(crate) fn cancel(home: &Path, id: Uuid) -> Result<()> {
    drop(take(home, id)?);
    Ok(())
}

/// Dropping the requesting task (e.g. Ctrl+C or a disconnected client) must
/// remove its prompt even when no submitter ever arrives.
struct Waiting(Uuid);

impl Drop for Waiting {
    fn drop(&mut self) {
        requests().retain(|r| r.metadata.id != self.0);
    }
}

pub(crate) async fn request(
    home: &Path,
    service: &str,
    origin: &str,
    purpose: &str,
) -> Result<Secret> {
    request_for(home, service, origin, purpose, LIFETIME).await
}

async fn request_for(
    home: &Path,
    service: &str,
    origin: &str,
    purpose: &str,
    lifetime: Duration,
) -> Result<Secret> {
    ensure!(
        !purpose.trim().is_empty()
            && purpose.len() <= 512
            && !purpose.chars().any(char::is_control),
        "invalid credential purpose"
    );
    let deadline = Instant::now() + lifetime;
    tokio::time::timeout_at(deadline, async {
        // Validate the destination even if the local vault is unavailable.
        // An unreadable vault must never authorize replacing an existing item.
        // Only an interactive adapter can ask for a single-use credential.
        let scope = Scope::new(home, service, origin)?;
        let can_remember = match blocking(move || store::lookup(&scope)).await {
            Ok(Some(secret)) => return Ok(secret),
            Ok(None) => CAN_REMEMBER,
            Err(_) => false,
        };
        let id = Uuid::new_v4();
        let (send, receive) = oneshot::channel();
        {
            let mut entries = requests();
            ensure!(
                entries.len() < MAX_PENDING,
                "too many pending credential requests"
            );
            ensure!(
                !entries.iter().any(|r| r.home == home
                    && r.metadata.service == service
                    && r.metadata.origin == origin),
                "a credential request is already pending for this service"
            );
            entries.push(Request {
                home: home.to_owned(),
                metadata: Pending {
                    id,
                    service: service.to_owned(),
                    origin: origin.to_owned(),
                    purpose: purpose.to_owned(),
                    can_remember,
                },
                deadline,
                submitting: false,
                send,
            });
        }
        let _waiting = Waiting(id);
        receive.await.map_err(|_| {
            if Instant::now() >= deadline {
                anyhow!("credential request timed out")
            } else {
                anyhow!("credential request cancelled")
            }
        })
    })
    .await
    .map_err(|_| anyhow!("credential request timed out"))?
}

/// A failed vault operation leaves the prompt available for a one-off
/// submission. Concurrent submissions cannot overwrite the selected account.
struct Submission(Uuid);

impl Drop for Submission {
    fn drop(&mut self) {
        if let Some(item) = requests().iter_mut().find(|r| r.metadata.id == self.0) {
            item.submitting = false;
        }
    }
}

pub(crate) async fn provide(home: &Path, id: Uuid, value: String, remember: bool) -> Result<()> {
    let secret = Secret::new(value)?;
    let scope = {
        let mut entries = requests();
        let item = entries
            .iter_mut()
            .find(|r| r.home == home && r.metadata.id == id && !r.submitting)
            .ok_or_else(|| anyhow!("credential request unavailable"))?;
        ensure!(
            !remember || item.metadata.can_remember,
            "only a single-use credential is available"
        );
        let scope = Scope::new(home, &item.metadata.service, &item.metadata.origin)?;
        item.submitting = true;
        scope
    };
    let _claim = Submission(id);
    let secret = if remember {
        blocking(move || {
            ensure!(
                requests()
                    .iter()
                    .any(|r| r.metadata.id == id && r.submitting),
                "credential request unavailable"
            );
            store::save(&scope, &secret)?;
            Ok(secret)
        })
        .await?
    } else {
        secret
    };
    take(home, id)?
        .send
        .send(secret)
        .map_err(|_| anyhow!("credential request unavailable"))
}
