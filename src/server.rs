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
    use tokio::signal::unix::{signal, Signal, SignalKind};

    async fn received(mut signal: Signal) {
        signal.recv().await;
    }

    let terminate = signal(SignalKind::terminate())?;
    let interrupt = signal(SignalKind::interrupt())?;
    return Ok(async move {
        tokio::select! {
            () = received(terminate) => {}
            () = received(interrupt) => {}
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
#[path = "tests/server.rs"]
mod tests;
