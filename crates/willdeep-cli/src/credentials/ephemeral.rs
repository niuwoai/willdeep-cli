//! Non-macOS builds can accept a single use, never a silent disk fallback.
use super::{Scope, Secret};
use anyhow::{Result, bail};

pub(super) fn configured(_: &Scope) -> Result<bool> {
    Ok(false)
}

pub(super) fn lookup(_: &Scope) -> Result<Option<Secret>> {
    Ok(None)
}

pub(super) fn save(_: &Scope, _: &Secret) -> Result<()> {
    bail!("persistent credential storage is unavailable on this platform")
}

pub(super) fn add(scope: &Scope, secret: &Secret) -> Result<()> {
    save(scope, secret)
}

pub(super) fn delete(_: &Scope) -> Result<()> {
    bail!("persistent credential storage is unavailable on this platform")
}
