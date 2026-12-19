//! One listener. Host-only control, Web, and MCP credentials never grant
//! access to one another. Each credential selects exactly one vault.
use super::{API, Config, Mount, VERSION, atomic, home, secret};
use agent_context::{Vault, mcp::WikiServer, web};
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;
use tower::ServiceExt;

// ConnectInfo is cloned for requests, so count the socket lifetime rather
// than individual HTTP requests or MCP sessions.
static CONNECTIONS: AtomicU64 = AtomicU64::new(0);
#[derive(Clone)]
struct Connection {
    _lifetime: Arc<SocketLifetime>,
}
struct SocketLifetime;
impl Drop for SocketLifetime {
    fn drop(&mut self) {
        CONNECTIONS.fetch_sub(1, Ordering::Relaxed);
    }
}
impl
    axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, tokio::net::TcpListener>>
    for Connection
{
    fn connect_info(_: axum::serve::IncomingStream<'_, tokio::net::TcpListener>) -> Self {
        CONNECTIONS.fetch_add(1, Ordering::Relaxed);
        Self {
            _lifetime: Arc::new(SocketLifetime),
        }
    }
}

struct Session {
    root: PathBuf,
    expires: Instant,
    ticket: bool,
}
struct Server {
    authority: String,
    admin: String,
    identity: Value,
    shutdown: watch::Sender<bool>,
    sessions: Mutex<HashMap<String, Session>>,
    routers: Mutex<HashMap<PathBuf, Router>>,
    requests: AtomicU64,
}

fn routes(vault: Vault, authority: &str) -> Router {
    let opts = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_max_request_body_bytes(2 * 1024 * 1024)
        .with_allowed_hosts([authority.to_owned()])
        .with_allowed_origins([format!("http://{authority}")]);
    let server = WikiServer::new(vault.clone());
    let mcp = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        opts,
    );
    Router::new()
        .route_service("/mcp", mcp)
        .merge(web::router(vault, authority.into()))
}

fn error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error":msg}))).into_response()
}

fn access(s: &Server, cfg: &Config, token: &str, mcp: bool) -> Option<Mount> {
    let mut sessions = s.sessions.lock().unwrap();
    sessions.retain(|_, x| x.expires > Instant::now());
    cfg.mounts
        .iter()
        .find(|m| {
            if mcp {
                token == m.mcp
            } else {
                token == m.web
                    || sessions
                        .get(token)
                        .is_some_and(|x| !x.ticket && x.root == m.root)
            }
        })
        .cloned()
}

async fn dispatch(State(s): State<Arc<Server>>, req: Request) -> Response {
    let path = req.uri().path();
    let headers = req.headers();
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    if host != Some(&s.authority)
        || headers
            .get_all(header::ORIGIN)
            .iter()
            .any(|h| h.as_bytes() != format!("http://{}", s.authority).as_bytes())
        || headers
            .get("sec-fetch-site")
            .is_some_and(|h| h != "same-origin" && h != "none")
    {
        return error(StatusCode::FORBIDDEN, "invalid local origin");
    }
    if path == "/_health" && req.method() == Method::GET {
        return Json(s.identity.clone()).into_response();
    }
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    let denied = || {
        error(
            StatusCode::UNAUTHORIZED,
            "missing or invalid local credential",
        )
    };
    if path.starts_with("/_") {
        if req.method() != Method::POST {
            return denied();
        }
        if path == "/_session" {
            let mut sessions = s.sessions.lock().unwrap();
            if !sessions
                .get(token)
                .is_some_and(|t| t.ticket && t.expires > Instant::now())
            {
                return denied();
            }
            let item = sessions.remove(token).unwrap();
            let Ok(key) = secret() else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            sessions.insert(
                key.clone(),
                Session {
                    ticket: false,
                    root: item.root,
                    expires: Instant::now() + Duration::from_secs(43200),
                },
            );
            return (
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({"session":key})),
            )
                .into_response();
        }
        if token != s.admin {
            return denied();
        }
        return match path {
            "/_status" => Json(
                json!({"api":API,"running":true,"version":VERSION,"pid":std::process::id(),
                "connections":CONNECTIONS.load(Ordering::Relaxed).saturating_sub(1),"requests":s.requests.load(Ordering::Relaxed)}),
            )
            .into_response(),
            "/_stop" => {
                let _ = s.shutdown.send(true);
                Json(json!({"stopping":true})).into_response()
            }
            "/_browser" => {
                let Ok(bytes) = axum::body::to_bytes(req.into_body(), 16384).await else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                let root = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .and_then(|v| v["root"].as_str().map(PathBuf::from));
                let Some(root) = root else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                let Ok(ticket) = secret() else {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                };
                let mut sessions = s.sessions.lock().unwrap();
                sessions.retain(|_, x| x.expires > Instant::now());
                sessions.insert(
                    ticket.clone(),
                    Session {
                        root,
                        ticket: true,
                        expires: Instant::now() + Duration::from_secs(120),
                    },
                );
                Json(json!({"ticket":ticket})).into_response()
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        };
    }

    let Ok(cfg) = Config::require() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let public = matches!(path, "/" | "/app.js" | "/app.css");
    let m = if public {
        cfg.mounts[0].clone()
    } else {
        let Some(m) = access(&s, &cfg, token, path == "/mcp") else {
            return denied();
        };
        m
    };
    // A vault may be moved or replaced while the service remains up.
    let Ok(v) = Vault::open(&m.root) else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "vault unavailable");
    };
    if v.root() != m.root {
        return error(StatusCode::SERVICE_UNAVAILABLE, "vault target changed");
    }
    let app = {
        let mut routers = s.routers.lock().unwrap();
        if let Some(app) = routers.get(&m.root) {
            app.clone()
        } else {
            let app = routes(v, &s.authority);
            routers.insert(m.root, app.clone());
            app
        }
    };
    s.requests.fetch_add(1, Ordering::Relaxed);
    app.oneshot(req).await.unwrap()
}

pub async fn run(cfg: Config) -> Result<()> {
    Vault::open(cfg.default_root())?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", cfg.port))
        .await
        .context("bind shared service")?;
    let authority = listener.local_addr()?.to_string();
    let (shutdown, mut stop) = watch::channel(false);
    let identity = json!({"name":"agent-context","api":API,"instance":secret()?});
    let server = Arc::new(Server {
        authority,
        admin: cfg.admin,
        shutdown,
        identity: identity.clone(),
        sessions: Mutex::default(),
        routers: Mutex::default(),
        requests: AtomicU64::new(0),
    });
    let app = Router::new().fallback(dispatch).with_state(server);
    let file = home()?.join("run.json");
    atomic(&file, &serde_json::to_vec(&identity)?)?;
    let result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<Connection>(),
    )
    .with_graceful_shutdown(async move {
        #[cfg(unix)]
        let term = async {
            if let Ok(mut signal) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                signal.recv().await;
            }
        };
        #[cfg(not(unix))]
        let term = std::future::pending::<()>();
        tokio::select! {_ = stop.changed()=>{}, _ = tokio::signal::ctrl_c()=>{}, _ = term=>{}}
    })
    .await;
    let _ = std::fs::remove_file(file);
    result?;
    Ok(())
}
