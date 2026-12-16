//! Unit tests for credential flows use an in-memory mock store to simulate
//! lock/unavailability errors cleanly alongside `vault::tests`.
use super::{Scope, Secret};
use anyhow::{Result, ensure};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

static VALUES: LazyLock<Mutex<HashMap<Scope, Secret>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn configured(scope: &Scope) -> Result<bool> {
    ensure!(scope.service != "unavailable", "store unavailable");
    Ok(VALUES.lock().unwrap().contains_key(scope))
}

pub(super) fn lookup(scope: &Scope) -> Result<Option<Secret>> {
    ensure!(scope.service != "unavailable", "store unavailable");
    VALUES
        .lock()
        .unwrap()
        .get(scope)
        .map(|secret| Secret::new(secret.expose().to_owned()))
        .transpose()
}

pub(super) fn save(scope: &Scope, secret: &Secret) -> Result<()> {
    ensure!(scope.service != "locked", "credential store locked");
    VALUES
        .lock()
        .unwrap()
        .insert(scope.clone(), Secret::new(secret.expose().to_owned())?);
    Ok(())
}

pub(super) fn add(scope: &Scope, secret: &Secret) -> Result<()> {
    ensure!(scope.service != "locked", "credential store locked");
    let mut values = VALUES.lock().unwrap();
    ensure!(!values.contains_key(scope), "credential exists");
    values.insert(scope.clone(), Secret::new(secret.expose().to_owned())?);
    Ok(())
}

pub(super) fn delete(scope: &Scope) -> Result<()> {
    VALUES.lock().unwrap().remove(scope);
    Ok(())
}
