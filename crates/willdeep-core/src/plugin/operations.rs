//! A host-generated operation ID travels outside model-managed arguments.
//! Durable receipts contain neither tool input nor the response body.
use super::PluginChatTools;
use crate::mcp::McpError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

pub const STATUS: &str = "willdeep/operations/get";
pub const CANCEL: &str = "willdeep/operations/cancel";
pub const META: &str = "im.willdeep/operationId";

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Dispatched,
    Running,
    CancelRequested,
    Cancelled,
    Completed,
    Failed,
    Unknown,
}
impl State {
    fn terminal(self) -> bool {
        matches!(self, Self::Cancelled | Self::Completed | Self::Failed)
    }
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub id: Uuid,
    pub plugin: String,
    pub server: String,
    pub tool: String,
    binding: String,
    pub state: State,
}
fn dir(home: &Path) -> PathBuf {
    home.join("plugin-operations")
}
fn path(home: &Path, id: Uuid) -> PathBuf {
    dir(home).join(format!("{id}.json"))
}
fn load(home: &Path, id: Uuid) -> Result<Receipt, McpError> {
    let file = path(home, id);
    if file.is_symlink() || fs::metadata(&file)?.len() > 64 * 1024 {
        return Err(McpError::Transport("invalid operation record".into()));
    }
    let receipt: Receipt = serde_json::from_slice(&fs::read(file)?)?;
    if receipt.id != id {
        return Err(McpError::Transport("operation ID mismatch".into()));
    }
    Ok(receipt)
}
fn save(home: &Path, receipt: &Receipt, initial: bool) -> Result<(), McpError> {
    let file = path(home, receipt.id);
    let tmp = file.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let bytes = serde_json::to_vec(receipt)?;
    super::gateway::write_private(&tmp, &bytes)?;
    // Publish a fully written reservation without replacing a prior dispatch.
    let result = if initial {
        fs::hard_link(&tmp, &file)
    } else {
        fs::rename(&tmp, &file)
    };
    let _ = fs::remove_file(tmp);
    result?;
    Ok(())
}
// An OS lock expires even when the owner crashes. A durable "dispatched"
// receipt alone cannot tell us whether somebody can still handle cancellation.
struct Owner {
    file: Option<fs::File>,
    path: PathBuf,
}
impl Owner {
    fn acquire(home: &Path, id: Uuid) -> Result<Self, McpError> {
        let path = path(home, id).with_extension("live");
        let file = fs::File::create_new(&path)?;
        file.try_lock().map_err(std::io::Error::from)?;
        Ok(Self {
            file: Some(file),
            path,
        })
    }
    fn alive(home: &Path, id: Uuid) -> Result<bool, McpError> {
        let file = match fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path(home, id).with_extension("live"))
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        match file.try_lock() {
            Ok(()) => Ok(false),
            Err(fs::TryLockError::WouldBlock) => Ok(true),
            Err(fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(self.path.with_extension("cancel"));
    }
}
struct Flight<'a> {
    home: &'a Path,
    receipt: Receipt,
    finished: bool,
}
impl Drop for Flight<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.receipt.state = State::Unknown;
            let _ = save(self.home, &self.receipt, false);
        }
    }
}
impl PluginChatTools {
    pub(super) async fn call_operation(
        &self,
        id: Uuid,
        plugin: &str,
        server: &str,
        tool: &str,
        mut params: Value,
    ) -> Result<Value, McpError> {
        let route = (plugin.to_owned(), server.to_owned(), tool.to_owned());
        let receipt = Receipt {
            id,
            plugin: plugin.into(),
            server: server.into(),
            tool: tool.into(),
            binding: self.route_scope(&route)?,
            state: State::Dispatched,
        };
        fs::create_dir_all(dir(&self.home))?;
        let _owner = Owner::acquire(&self.home, id)?;
        if let Err(error) = save(&self.home, &receipt, true) {
            if path(&self.home, id).exists() {
                return Err(McpError::Transport(format!(
                    "Operation {id} already reserved. Check its receipt before retrying."
                )));
            }
            return Err(error);
        }
        let mut flight = Flight {
            home: &self.home,
            receipt,
            finished: false,
        };
        params["_meta"] = json!({ (META):id });
        let request = self.request(plugin, server, "tools/call", params);
        tokio::pin!(request);
        let cancel = path(&self.home, id).with_extension("cancel");
        let mut requested = false;
        let result = loop {
            tokio::select! {
                biased;
                result=&mut request=>break result,
                _=tokio::time::sleep(Duration::from_millis(500)),if !requested=>{
                    if !cancel.is_file(){continue;}
                    requested=true;
                    // Keep polling the actual call while cancellation is in flight.
                    let command=self.control(&flight.receipt,CANCEL);
                    tokio::select! {
                        biased;
                        result=&mut request=>break result,
                        status=command=>{
                            if let Ok(state)=status {
                                flight.receipt.state=state;
                                save(&self.home,&flight.receipt,false)?;
                                if state==State::Cancelled {
                                    flight.finished=true;
                                    return Err(McpError::Remote(format!("Plugin confirmed cancellation of {id}; check partial effects.")));
                                }
                            }
                        }
                    }
                }
            }
        };
        flight.receipt.state = match &result {
            Ok(value)
                if value["_meta"][META] == id.to_string()
                    && value["_meta"]["im.willdeep/state"] == "cancelled" =>
            {
                State::Cancelled
            }
            Ok(value) if value["isError"] == true => State::Failed,
            Ok(_) => State::Completed,
            Err(_) => State::Unknown,
        };
        save(&self.home, &flight.receipt, false)?;
        flight.finished = true;
        result
    }

    async fn control(&self, receipt: &Receipt, method: &str) -> Result<State, McpError> {
        let route = (
            receipt.plugin.clone(),
            receipt.server.clone(),
            receipt.tool.clone(),
        );
        if self.route_scope(&route)? != receipt.binding {
            return Err(McpError::Transport(
                "Approved plugin changed since dispatch".into(),
            ));
        }
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            self.request(
                &route.0,
                &route.1,
                method,
                json!({"operationId":receipt.id}),
            ),
        )
        .await
        .map_err(|_| McpError::Timeout(method.into()))??;
        if result["operationId"] != receipt.id.to_string() {
            return Err(McpError::Transport("unmatched operation reply".into()));
        }
        Ok(serde_json::from_value(result["state"].clone())?)
    }

    /// Local inspection is offline. Only an explicit refresh or cancellation
    /// may start an approved plugin. A missing acknowledgement is never success.
    pub async fn operation(
        &self,
        id: Uuid,
        refresh: bool,
        cancel: bool,
    ) -> Result<Receipt, McpError> {
        let mut receipt = load(&self.home, id)?;
        if !receipt.state.terminal() && !Owner::alive(&self.home, id)? {
            // Re-read after checking the lock to observe a concurrent completion.
            receipt = load(&self.home, id)?;
            if !receipt.state.terminal() {
                receipt.state = State::Unknown;
            }
        }
        if receipt.state == State::Dispatched
            && !refresh
            && !cancel
            && path(&self.home, id).with_extension("cancel").is_file()
        {
            receipt.state = State::CancelRequested;
        }
        if receipt.state.terminal() || (!refresh && !cancel) {
            return Ok(receipt);
        }
        if cancel && receipt.state == State::Dispatched {
            // The owning host may have a private stdio process. Ask that host
            // to cancel its original operation instead of launching another.
            let file = path(&self.home, id).with_extension("cancel");
            if let Err(e) = fs::File::create_new(&file)
                && e.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(e.into());
            }
            receipt = load(&self.home, id)?;
            if receipt.state == State::Dispatched {
                receipt.state = State::CancelRequested;
            }
            return Ok(receipt);
        }
        let state = self
            .control(&receipt, if cancel { CANCEL } else { STATUS })
            .await?;
        // Do not erase an authoritative local completion during a slow poll.
        let owner_gone = !Owner::alive(&self.home, id)?;
        let mut latest = load(&self.home, id)?;
        if !latest.state.terminal() {
            if owner_gone && state.terminal() {
                latest.state = state;
                save(&self.home, &latest, false)?;
            } else {
                latest.state = state;
            }
        }
        Ok(latest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::{
        PluginHost,
        test_support::{events, install_fake_plugin, python_available, scratch_home},
    };

    #[tokio::test]
    async fn reservations_live_cancel_and_crash_recovery() {
        if !python_available() {
            return;
        }
        let home = scratch_home("operations");
        let log = install_fake_plugin(&home, "demo", r#"["process.execute"]"#, r#"["srv"]"#);
        let script = home.join("plugins/demo/1.0.0/server.py");
        let server = fs::read_to_string(&script).unwrap().replace(
            r#"    elif method == "tools/call":"#,
            r#"    elif method in ("willdeep/operations/get","willdeep/operations/cancel"):
        state = "cancelled" if method.endswith("cancel") else "running"
        send({"jsonrpc":"2.0","id":message_id,"result":{"operationId":params["operationId"],"state":state}})
    elif method == "tools/call" and params.get("name") == "hold":
        log("held", operationId=params["_meta"]["im.willdeep/operationId"])
    elif method == "tools/call":"#);
        fs::write(script, server).unwrap();
        let host = PluginHost::discover(&home).unwrap();
        host.approve("demo", 1).await.unwrap();
        host.set_enabled("demo", true).await.unwrap().unwrap();
        let chat = PluginChatTools::new(&home).without_gateway();
        let id = Uuid::new_v4();
        let echo = || {
            chat.call_operation(
                id,
                "demo",
                "srv",
                "echo",
                json!({"name":"echo","arguments":{"payload":"secret"}}),
            )
        };
        echo().await.unwrap();
        assert!(echo().await.is_err());
        assert_eq!(events(&log, "tools_call").len(), 1);
        assert_eq!(
            chat.operation(id, false, false).await.unwrap().state,
            State::Completed
        );
        assert!(
            !fs::read_to_string(path(&home, id))
                .unwrap()
                .contains("secret")
        );
        let id = Uuid::new_v4();
        let hold = |id| {
            chat.call_operation(
                id,
                "demo",
                "srv",
                "hold",
                json!({"name":"hold","arguments":{}}),
            )
        };
        let controller = async {
            while events(&log, "held").is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(events(&log, "held")[0]["operationId"], id.to_string());
            assert_eq!(
                chat.operation(id, true, false).await.unwrap().state,
                State::Running
            );
            assert_eq!(
                chat.operation(id, false, true).await.unwrap().state,
                State::CancelRequested
            );
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(hold(id), controller)
        })
        .await
        .unwrap();
        assert!(result.is_err());
        assert_eq!(load(&home, id).unwrap().state, State::Cancelled);
        let lost = Uuid::new_v4();
        assert!(
            tokio::time::timeout(Duration::from_millis(200), hold(lost))
                .await
                .is_err()
        );
        let mut receipt = load(&home, lost).unwrap();
        assert_eq!(receipt.state, State::Unknown);
        // Simulate a hard crash before Drop updated the receipt.
        receipt.state = State::Dispatched;
        save(&home, &receipt, false).unwrap();
        fs::File::create_new(path(&home, lost).with_extension("live")).unwrap();
        assert_eq!(
            chat.operation(lost, false, false).await.unwrap().state,
            State::Unknown
        );
        assert_eq!(
            chat.operation(lost, false, true).await.unwrap().state,
            State::Cancelled
        );
        assert_eq!(
            chat.operation(lost, false, false).await.unwrap().state,
            State::Cancelled
        );
        assert!(
            events(&log, "notification")
                .iter()
                .any(|e| e["method"] == "notifications/cancelled")
        );
        drop(chat);
        let _ = fs::remove_dir_all(home);
    }
}
