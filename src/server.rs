#![forbid(unsafe_code)]
#![allow(clippy::needless_return)]

use crate::config::ApiConfig;
use crate::error::ApiError;
use crate::routes;
use axum::{routing::get, Json, Router};
use std::future::{Future, IntoFuture};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportKind {
    Http,
    StatefulTcp,
    DurableNats,
}

#[derive(Clone, Eq, PartialEq)]
pub struct ListenerBinding {
    pub transport: TransportKind,
    pub endpoint: String,
}

impl std::fmt::Debug for ListenerBinding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        return formatter
            .debug_struct("ListenerBinding")
            .field("transport", &self.transport)
            .field(
                "endpoint",
                &match self.transport {
                    TransportKind::DurableNats => "[redacted]",
                    TransportKind::Http | TransportKind::StatefulTcp => &self.endpoint,
                },
            )
            .finish();
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StartupPlan {
    pub listeners: Vec<ListenerBinding>,
}

pub fn startup_plan(config: &ApiConfig) -> Result<StartupPlan, ApiError> {
    let required = [(
        TransportKind::Http,
        "GHA_INDIE_WORKER_API_BIND",
        &config.bind,
    )];
    let optional = [
        config.tcp_bind.as_ref().map(|endpoint| {
            return (
                TransportKind::StatefulTcp,
                "GHA_INDIE_WORKER_API_TCP_BIND",
                endpoint,
            );
        }),
        config.nats_url.as_ref().map(|endpoint| {
            return (
                TransportKind::DurableNats,
                "GHA_INDIE_WORKER_NATS_URL",
                endpoint,
            );
        }),
    ];

    let listeners = required
        .into_iter()
        .chain(optional.into_iter().flatten())
        .map(|(transport, field, endpoint)| {
            return listener_binding(transport, field, endpoint);
        })
        .collect::<Result<Vec<_>, _>>()?;

    return Ok(StartupPlan { listeners });
}

fn listener_binding(
    transport: TransportKind,
    field: &'static str,
    endpoint: &str,
) -> Result<ListenerBinding, ApiError> {
    let endpoint = endpoint.trim();
    if endpoint.is_empty() {
        return Err(ApiError::InvalidConfiguration(field));
    }

    return Ok(ListenerBinding {
        transport,
        endpoint: endpoint.to_owned(),
    });
}

pub fn router() -> Router {
    return Router::new()
        .route("/healthz", get(|| async { Json(routes::health::body()) }))
        .route("/readyz", get(|| async { Json(routes::health::body()) }))
        .route("/v1/catalog", get(|| async { Json(routes::v1::catalog()) }));
}

/// How long open requests may take to finish after a stop signal. Docker kills
/// a container 10 seconds after the signal, so this has to be shorter.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Resolves on SIGTERM or SIGINT. The handlers are installed before this
/// returns. Without them, a server running as a container's first process
/// ignores both signals.
#[cfg(unix)]
fn stop_signal() -> Result<impl Future<Output = ()> + Send + 'static, ApiError> {
    use tokio::signal::unix::{signal, SignalKind};

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    return Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    });
}

#[cfg(not(unix))]
fn stop_signal() -> Result<impl Future<Output = ()> + Send + 'static, ApiError> {
    return Ok(async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    });
}

/// Serves until the listener fails or `stop` resolves. Each connection runs in
/// its own task, so a client that stalls or disconnects cannot stop the server.
/// After `stop`, open requests get `grace` to finish.
async fn serve_until(
    listener: tokio::net::TcpListener,
    stop: impl Future<Output = ()> + Send + 'static,
    grace: Duration,
) -> Result<(), ApiError> {
    let (stopping, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(listener, router()).with_graceful_shutdown(async move {
        stop.await;
        drop(stopping);
    });
    let deadline = async {
        let _ = stopped.await;
        tokio::time::sleep(grace).await;
    };

    tokio::select! {
        served = server.into_future() => served?,
        () = deadline => {}
    }
    return Ok(());
}

async fn serve_http(bind: &str) -> Result<(), ApiError> {
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let stop = stop_signal()?;
    println!("api Http endpoint {}", listener.local_addr()?);
    return serve_until(listener, stop, SHUTDOWN_GRACE).await;
}

pub async fn run(config: &ApiConfig) -> Result<(), ApiError> {
    let plan = startup_plan(config)?;
    for listener in &plan.listeners {
        match listener.transport {
            TransportKind::Http => {}
            TransportKind::StatefulTcp => {
                println!("api StatefulTcp configured at {}", listener.endpoint);
            }
            TransportKind::DurableNats => {
                println!("api DurableNats configured");
            }
        }
    }

    let http = plan
        .listeners
        .iter()
        .find(|listener| listener.transport == TransportKind::Http)
        .ok_or(ApiError::InvalidConfiguration("GHA_INDIE_WORKER_API_BIND"))?;

    return serve_http(&http.endpoint).await;
}

#[cfg(test)]
mod tests {
    use super::{router, serve_until, startup_plan, ListenerBinding, StartupPlan, TransportKind};
    use crate::{config::ApiConfig, error::ApiError};
    use axum::{
        body::{to_bytes, Body},
        http::{header, Method, Request, StatusCode},
    };
    use tower::ServiceExt;

    #[test]
    fn startup_plan_is_a_pure_ordered_transformation() {
        let config = ApiConfig {
            bind: " 127.0.0.1:8080 ".into(),
            tcp_bind: Some("127.0.0.1:8082".into()),
            nats_url: Some("nats://127.0.0.1:4222".into()),
        };

        let plan = startup_plan(&config).expect("valid startup plan");

        assert_eq!(
            plan,
            StartupPlan {
                listeners: vec![
                    ListenerBinding {
                        transport: TransportKind::Http,
                        endpoint: "127.0.0.1:8080".into(),
                    },
                    ListenerBinding {
                        transport: TransportKind::StatefulTcp,
                        endpoint: "127.0.0.1:8082".into(),
                    },
                    ListenerBinding {
                        transport: TransportKind::DurableNats,
                        endpoint: "nats://127.0.0.1:4222".into(),
                    },
                ],
            }
        );
        assert_eq!(config.bind, " 127.0.0.1:8080 ");
    }

    #[test]
    fn startup_plan_rejects_invalid_optional_bindings_without_partial_output() {
        let error = startup_plan(&ApiConfig {
            bind: "127.0.0.1:8080".into(),
            tcp_bind: Some("   ".into()),
            nats_url: Some("nats://127.0.0.1:4222".into()),
        })
        .expect_err("blank TCP binding must fail closed");

        assert!(matches!(
            error,
            ApiError::InvalidConfiguration("GHA_INDIE_WORKER_API_TCP_BIND")
        ));
    }

    #[test]
    fn nats_credentials_are_redacted_from_the_printable_plan() {
        let plan = startup_plan(&ApiConfig {
            bind: "127.0.0.1:8080".into(),
            tcp_bind: None,
            nats_url: Some("nats://worker:credential@nats.internal:4222".into()),
        })
        .expect("valid NATS plan");

        let debug = format!("{plan:?}");
        assert!(debug.contains("[redacted]"));
        assert!(!debug.contains("credential"));
    }

    async fn request(method: Method, path: &str) -> (StatusCode, String, Vec<u8>) {
        let response = router()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");
        let status = response.status();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let body = to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("response body")
            .to_vec();
        return (status, content_type, body);
    }

    #[tokio::test]
    async fn health_and_ready_contracts_are_json_and_consistent() {
        for path in ["/healthz", "/readyz"] {
            let (status, content_type, body) = request(Method::GET, path).await;
            assert_eq!(status, StatusCode::OK);
            assert!(content_type.starts_with("application/json"));
            let payload: serde_json::Value = serde_json::from_slice(&body).expect("health JSON");
            assert_eq!(payload["ok"], true);
            assert_eq!(payload["service"], "gha-indie-worker-api-server");
        }
    }

    #[tokio::test]
    async fn catalog_contract_exposes_worker_lease_resource() {
        let (status, content_type, body) = request(Method::GET, "/v1/catalog").await;
        assert_eq!(status, StatusCode::OK);
        assert!(content_type.starts_with("application/json"));
        let payload: serde_json::Value = serde_json::from_slice(&body).expect("catalog JSON");
        assert_eq!(payload["resource"], "WorkerLease");
    }

    #[tokio::test]
    async fn router_fails_closed_for_unknown_routes_and_wrong_methods() {
        let (missing, _, _) = request(Method::GET, "/does-not-exist").await;
        let (wrong_method, _, _) = request(Method::POST, "/healthz").await;
        assert_eq!(missing, StatusCode::NOT_FOUND);
        assert_eq!(wrong_method, StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn stalled_and_disconnected_clients_do_not_stop_the_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(async move { axum::serve(listener, router()).await });

        let mut stalled = tokio::net::TcpStream::connect(address)
            .await
            .expect("stalled client");
        stalled
            .write_all(b"GET /readyz HT")
            .await
            .expect("partial request");
        drop(
            tokio::net::TcpStream::connect(address)
                .await
                .expect("disconnecting client"),
        );

        let mut client = tokio::net::TcpStream::connect(address)
            .await
            .expect("healthy client");
        client
            .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .expect("request");
        let mut response = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.read_to_string(&mut response),
        )
        .await
        .expect("a stalled client must not block others")
        .expect("response");
        assert!(response.starts_with("HTTP/1.1 200 OK"));

        drop(stalled);
        server.abort();
    }

    #[tokio::test]
    async fn a_stop_ends_the_server_even_while_a_client_stalls() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve_until(
            listener,
            async move {
                let _ = stopped.await;
            },
            std::time::Duration::from_millis(200),
        ));

        let mut stalled = tokio::net::TcpStream::connect(address)
            .await
            .expect("stalled client");
        stalled
            .write_all(b"GET /readyz HT")
            .await
            .expect("partial request");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!server.is_finished(), "must serve until the stop");

        stop.send(()).expect("server is waiting for the stop");
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .expect("a stalled client must not block the stop")
            .expect("server task")
            .expect("clean stop");
        assert!(
            tokio::net::TcpStream::connect(address).await.is_err(),
            "the port must be free after the stop"
        );
    }
}
