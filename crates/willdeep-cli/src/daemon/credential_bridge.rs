//! Pending input is private, short-lived host state. It must never pass
//! through durable interactions, control API retries or the event stream.
use super::{
    DaemonPaths, ServerState, TOKEN_HEADER, authorize_internal, internal_transport, load_state,
};
use crate::credentials::{self, Pending, Secret};
use anyhow::{Result, ensure};
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{
    Json, Router,
    routing::{get, post},
};
use std::{path::Path, sync::Arc, time::Duration};
use uuid::Uuid;

const ROUTE: &str = "/v1/internal/credentials";

pub(super) fn routes() -> Router<Arc<ServerState>> {
    Router::new().route(ROUTE, get(list_handler)).route(
        "/v1/internal/credentials/{id}/{operation}",
        post(resolve_handler),
    )
}

async fn list_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<Pending>>, StatusCode> {
    authorize_internal(&state, &headers)?;
    Ok(Json(credentials::pending(&state.home)))
}

async fn resolve_handler(
    State(state): State<Arc<ServerState>>,
    AxumPath((id, op)): AxumPath<(Uuid, String)>,
    request: Request,
) -> Result<StatusCode, StatusCode> {
    authorize_internal(&state, request.headers())?;
    if !credentials::has_pending(&state.home, id) {
        return Err(StatusCode::NOT_FOUND);
    }
    let result = match op.as_str() {
        "cancel" => credentials::cancel(&state.home, id),
        "once" | "remember" => {
            let bytes = axum::body::to_bytes(request.into_body(), credentials::MAX_SECRET_BYTES)
                .await
                .map_err(|_| StatusCode::BAD_REQUEST)?;
            let value = String::from_utf8(bytes.to_vec()).map_err(|_| StatusCode::BAD_REQUEST)?;
            credentials::provide(&state.home, id, value, op == "remember").await
        }
        _ => return Err(StatusCode::NOT_FOUND),
    };
    result.map_err(|_| StatusCode::CONFLICT)?;
    Ok(StatusCode::NO_CONTENT)
}

struct Bridge {
    client: reqwest::Client,
    url: String,
    token: String,
}
impl Bridge {
    fn connect(home: &Path) -> Result<Self> {
        let state = load_state(&DaemonPaths::new(home).state)?;
        ensure!(
            state.pid != std::process::id() && state.address.ip().is_loopback(),
            "not a separate local Runtime"
        );
        let builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(400))
            .timeout(Duration::from_secs(2));
        // The public Web, mobile and MCP transports cannot resolve these prompts.
        #[cfg(unix)]
        let builder = {
            let Some(super::LocalTransportState::UnixSocket { path }) = state.local_transport
            else {
                anyhow::bail!("local Runtime socket unavailable");
            };
            builder.unix_socket(path)
        };
        Ok(Self {
            client: builder.build()?,
            url: format!("http://{}{ROUTE}", state.address),
            token: state.token,
        })
    }

    fn authenticated(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request
            .header(TOKEN_HEADER, &self.token)
            .header(internal_transport::HEADER, "1")
    }

    async fn pending(&self) -> Result<Vec<Pending>> {
        let response = self
            .authenticated(self.client.get(&self.url))
            .send()
            .await?;
        ensure!(
            response.status() == StatusCode::OK,
            "no remote credential prompts"
        );
        Ok(response.json().await?)
    }
}

pub(crate) async fn list(home: &Path) -> Result<Vec<Pending>> {
    Bridge::connect(home)?.pending().await
}

pub(crate) async fn resolve(
    home: &Path,
    id: Uuid,
    secret: Option<&Secret>,
    remember: bool,
) -> Result<()> {
    let bridge = Bridge::connect(home)?;
    ensure!(
        bridge.pending().await?.iter().any(|item| item.id == id),
        "credential request expired"
    );
    let op = match (secret, remember) {
        (None, _) => "cancel",
        (Some(_), true) => "remember",
        (Some(_), false) => "once",
    };
    let mut req = bridge
        .client
        .post(format!("{}/{id}/{op}", bridge.url))
        .timeout(Duration::from_secs(30));
    if let Some(key) = secret {
        req = req.body(key.expose().to_owned());
    }
    let response = bridge.authenticated(req).send().await?;
    ensure!(
        response.status() == StatusCode::NO_CONTENT,
        "credential submission failed"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::tests::{test_runtime_session_store, test_server_state};
    use axum::body::Body;

    #[tokio::test]
    async fn private_bridge_requires_both_headers_and_consumes_once() {
        let root =
            std::env::temp_dir().join(format!("willdeep-credential-bridge-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let state = Arc::new(test_server_state(&root, test_runtime_session_store(&root)));
        let home = root.clone();
        let task = tokio::spawn(async move {
            credentials::request(&home, "test", "https://example.test", "unit test").await
        });
        let id = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(pending) = credentials::pending(&root).first() {
                    break pending.id;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let mut headers = HeaderMap::new();
        assert!(matches!(
            list_handler(State(state.clone()), headers.clone()).await,
            Err(StatusCode::UNAUTHORIZED)
        ));
        headers.insert(TOKEN_HEADER, state.token.parse().unwrap());
        assert!(matches!(
            list_handler(State(state.clone()), headers.clone()).await,
            Err(StatusCode::NOT_FOUND)
        ));
        headers.insert(internal_transport::HEADER, "1".parse().unwrap());
        let list = list_handler(State(state.clone()), headers.clone())
            .await
            .unwrap();
        assert_eq!(list.0[0].id, id);
        let post = |headers| {
            let mut request = Request::new(Body::from("fake-unit-test-value"));
            *request.headers_mut() = headers;
            resolve_handler(
                State(state.clone()),
                AxumPath((id, "once".to_owned())),
                request,
            )
        };
        assert_eq!(post(HeaderMap::new()).await, Err(StatusCode::UNAUTHORIZED));
        assert_eq!(post(headers.clone()).await, Ok(StatusCode::NO_CONTENT));
        assert_eq!(
            task.await.unwrap().unwrap().expose(),
            "fake-unit-test-value"
        );
        assert_eq!(post(headers).await, Err(StatusCode::NOT_FOUND));
        drop(state);
        let _ = std::fs::remove_dir_all(root);
    }
}
