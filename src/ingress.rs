#![forbid(unsafe_code)]

use crate::routing::{RouteTarget, RouterConfig, RoutingError};
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};

const RESERVED_REQUEST_HEADERS: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "forwarded",
    "x-real-ip",
    "true-client-ip",
    "cf-connecting-ip",
    "cf-connecting-ipv6",
];

/// Whole families that only the ingress or Cloudflare may set. Matching the prefix
/// also covers names that nobody has listed yet, such as `x-ores-role`.
const RESERVED_REQUEST_HEADER_PREFIXES: &[&str] = &["x-forwarded-", "x-ores-", "cf-access-"];

/// Whether the HTTP adapter must drop this header from the incoming request
/// before it adds the trusted routing and forwarding headers. It must also drop
/// the headers that the request names in `Connection`. WebSocket Connection and
/// Upgrade headers may then be reconstructed explicitly.
pub fn is_reserved_request_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    RESERVED_REQUEST_HEADERS.contains(&name.as_str())
        || RESERVED_REQUEST_HEADER_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectSession {
    pub project: String,
    pub session: String,
}

impl From<&RouteTarget> for ProjectSession {
    fn from(route: &RouteTarget) -> Self {
        Self {
            project: route.project.clone(),
            session: route.session.clone(),
        }
    }
}

/// A target reachable only from the laptop-side ingress process. Runtime
/// implementations may allocate a loopback TCP port or a Unix-domain socket,
/// but may not redirect the ingress proxy to arbitrary network destinations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalUpstream {
    Tcp(SocketAddr),
    Unix(PathBuf),
}

impl LocalUpstream {
    pub fn validate(&self, unix_socket_root: Option<&Path>) -> Result<(), InvalidUpstream> {
        match self {
            Self::Tcp(addr) if addr.ip().is_loopback() && addr.port() != 0 => Ok(()),
            Self::Tcp(_) => Err(InvalidUpstream::NonLocalTcp),
            Self::Unix(path) => validate_unix_endpoint(path, unix_socket_root),
        }
    }
}

fn safe_absolute_path(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
}

fn validate_unix_endpoint(
    path: &Path,
    unix_socket_root: Option<&Path>,
) -> Result<(), InvalidUpstream> {
    if !safe_absolute_path(path) {
        return Err(InvalidUpstream::UnsafeUnixPath);
    }
    let root = unix_socket_root.ok_or(InvalidUpstream::MissingUnixSocketRoot)?;
    if !safe_absolute_path(root) {
        return Err(InvalidUpstream::UnsafeUnixSocketRoot);
    }
    if path == root || !path.starts_with(root) {
        return Err(InvalidUpstream::UnixOutsideRuntimeRoot);
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InvalidUpstream {
    NonLocalTcp,
    UnsafeUnixPath,
    MissingUnixSocketRoot,
    UnsafeUnixSocketRoot,
    UnixOutsideRuntimeRoot,
    InvalidGeneration,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectIngress {
    pub endpoint: LocalUpstream,
    /// Monotonic supervisor/session generation. Zero is never a valid live
    /// generation and is rejected before a proxy plan is produced.
    pub generation: u64,
    /// Required for Unix endpoints: their path must lie below it. TCP endpoints
    /// ignore it. Only the path is compared. Before an adapter dials the socket,
    /// it must resolve links, because one below this root can point elsewhere.
    pub unix_socket_root: Option<PathBuf>,
}

impl ProjectIngress {
    /// Validate all trust-boundary properties of a supervisor-produced ingress
    /// record in one place so every future transport adapter can reuse the same
    /// checks before dialing it.
    pub fn validate(&self) -> Result<(), InvalidUpstream> {
        if self.generation == 0 {
            return Err(InvalidUpstream::InvalidGeneration);
        }
        self.endpoint.validate(self.unix_socket_root.as_deref())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProxyPlan {
    pub project: String,
    pub session: String,
    pub service: String,
    pub generation: u64,
    pub upstream: LocalUpstream,
    pub upstream_path: String,
    /// Trusted headers to add, after removing every incoming header for which
    /// [`is_reserved_request_header`] is true.
    pub routing_headers: Vec<(String, String)>,
}

pub trait ProjectRuntime {
    type Error;

    /// Admit a logical route before any lazy-start side effect occurs. A real
    /// runtime should check project membership, service existence, session
    /// ownership, quotas/concurrency, and whether this request may create a
    /// session. Unknown user-controlled project names must fail closed here.
    fn admit_route(&self, route: &RouteTarget) -> Result<(), Self::Error>;

    /// Ensure the admitted ores-compose project/session is running and return
    /// that session's local Rust load-balancer endpoint. Implementations should
    /// coalesce concurrent starts for the same key and bound total startups.
    /// The returned generation must be the current fenced generation.
    fn ensure_project(&self, key: &ProjectSession) -> Result<ProjectIngress, Self::Error>;
}

#[derive(Debug)]
pub enum IngressError<E> {
    Routing(RoutingError),
    Admission(E),
    Runtime(E),
    InvalidUpstream(InvalidUpstream),
}

pub fn plan_request<R: ProjectRuntime>(
    router: &RouterConfig,
    runtime: &R,
    host: &str,
    path_and_query: &str,
) -> Result<ProxyPlan, IngressError<R::Error>> {
    let route = router
        .resolve(host, path_and_query)
        .map_err(IngressError::Routing)?;

    runtime
        .admit_route(&route)
        .map_err(IngressError::Admission)?;

    let session = ProjectSession::from(&route);
    let ingress = runtime
        .ensure_project(&session)
        .map_err(IngressError::Runtime)?;
    ingress.validate().map_err(IngressError::InvalidUpstream)?;

    Ok(ProxyPlan {
        project: route.project.clone(),
        session: route.session.clone(),
        service: route.service.clone(),
        generation: ingress.generation,
        upstream: ingress.endpoint,
        upstream_path: route.upstream_path,
        routing_headers: vec![
            ("x-ores-project".into(), route.project),
            ("x-ores-session".into(), route.session),
            ("x-ores-service".into(), route.service),
            ("x-ores-generation".into(), ingress.generation.to_string()),
        ],
    })
}

#[cfg(test)]
#[path = "tests/ingress.rs"]
mod tests;
