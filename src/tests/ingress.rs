use super::*;
use std::cell::{Cell, RefCell};
use std::net::{IpAddr, Ipv4Addr};

#[derive(Default)]
struct FakeRuntime {
    deny: Cell<bool>,
    ensured: RefCell<Vec<ProjectSession>>,
}

impl ProjectRuntime for FakeRuntime {
    type Error = &'static str;

    fn admit_route(&self, _route: &RouteTarget) -> Result<(), Self::Error> {
        if self.deny.get() {
            Err("denied")
        } else {
            Ok(())
        }
    }

    fn ensure_project(&self, key: &ProjectSession) -> Result<ProjectIngress, Self::Error> {
        self.ensured.borrow_mut().push(key.clone());
        Ok(ProjectIngress {
            endpoint: LocalUpstream::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 39123)),
            generation: 7,
            unix_socket_root: None,
        })
    }
}

#[test]
fn project_is_admitted_and_ensured_before_proxy_plan_is_returned() {
    let runtime = FakeRuntime::default();
    let plan = plan_request(
        &RouterConfig::default(),
        &runtime,
        "api.zed-pkg.pr-481.local.indiebuild.dev",
        "/v1/packages",
    )
    .unwrap();

    assert_eq!(
        runtime.ensured.into_inner(),
        vec![ProjectSession {
            project: "zed-pkg".into(),
            session: "pr-481".into(),
        }]
    );
    assert_eq!(plan.service, "api");
    assert_eq!(plan.generation, 7);
    assert_eq!(plan.upstream_path, "/v1/packages");
    assert!(plan
        .routing_headers
        .contains(&("x-ores-generation".into(), "7".into())));
}

#[test]
fn client_cannot_send_headers_that_only_the_ingress_may_set() {
    for name in [
        "x-ores-project",
        "x-ores-generation",
        "x-ores-role",
        "X-Ores-Admin",
        "x-forwarded-for",
        "X-Forwarded-User",
        "cf-access-jwt-assertion",
        "x-real-ip",
        "true-client-ip",
        "cf-connecting-ip",
        "cf-connecting-ipv6",
        "Host",
    ] {
        assert!(is_reserved_request_header(name), "{name}");
    }
    for name in [
        "accept",
        "authorization",
        "cookie",
        "x-request-id",
        "x-oresome",
    ] {
        assert!(!is_reserved_request_header(name), "{name}");
    }
}

#[test]
fn denied_route_has_no_lazy_start_side_effect() {
    let runtime = FakeRuntime::default();
    runtime.deny.set(true);
    let result = plan_request(
        &RouterConfig::default(),
        &runtime,
        "api.zed-pkg.pr-481.local.indiebuild.dev",
        "/",
    );
    assert!(matches!(result, Err(IngressError::Admission("denied"))));
    assert!(runtime.ensured.into_inner().is_empty());
}

struct RemoteRuntime;

impl ProjectRuntime for RemoteRuntime {
    type Error = ();

    fn admit_route(&self, _route: &RouteTarget) -> Result<(), Self::Error> {
        Ok(())
    }

    fn ensure_project(&self, _key: &ProjectSession) -> Result<ProjectIngress, Self::Error> {
        Ok(ProjectIngress {
            endpoint: LocalUpstream::Tcp("8.8.8.8:443".parse().unwrap()),
            generation: 1,
            unix_socket_root: None,
        })
    }
}

#[test]
fn runtime_cannot_turn_ingress_into_ssrf_proxy() {
    let result = plan_request(
        &RouterConfig::default(),
        &RemoteRuntime,
        "api.zed-pkg.pr-481.local.indiebuild.dev",
        "/",
    );
    assert!(matches!(
        result,
        Err(IngressError::InvalidUpstream(InvalidUpstream::NonLocalTcp))
    ));
}

#[test]
fn safe_absolute_unix_socket_must_be_below_runtime_root() {
    let ingress = ProjectIngress {
        endpoint: LocalUpstream::Unix(PathBuf::from(
            "/tmp/ores-compose/sessions/pr-481/control.sock",
        )),
        generation: 3,
        unix_socket_root: Some(PathBuf::from("/tmp/ores-compose/sessions")),
    };
    assert_eq!(ingress.validate(), Ok(()));
}

#[test]
fn unix_socket_outside_runtime_root_is_rejected() {
    let ingress = ProjectIngress {
        endpoint: LocalUpstream::Unix(PathBuf::from("/var/run/docker.sock")),
        generation: 1,
        unix_socket_root: Some(PathBuf::from("/tmp/ores-compose/sessions")),
    };
    assert_eq!(
        ingress.validate(),
        Err(InvalidUpstream::UnixOutsideRuntimeRoot)
    );
}

#[test]
fn unix_socket_without_runtime_root_is_rejected() {
    let ingress = ProjectIngress {
        endpoint: LocalUpstream::Unix(PathBuf::from(
            "/tmp/ores-compose/sessions/pr-481/control.sock",
        )),
        generation: 1,
        unix_socket_root: None,
    };
    assert_eq!(
        ingress.validate(),
        Err(InvalidUpstream::MissingUnixSocketRoot)
    );
}

#[test]
fn unix_socket_with_parent_traversal_is_rejected() {
    let ingress = ProjectIngress {
        endpoint: LocalUpstream::Unix(PathBuf::from("/tmp/ores-compose/../admin.sock")),
        generation: 1,
        unix_socket_root: Some(PathBuf::from("/tmp/ores-compose")),
    };
    assert_eq!(ingress.validate(), Err(InvalidUpstream::UnsafeUnixPath));
}

struct ZeroGenerationRuntime;

impl ProjectRuntime for ZeroGenerationRuntime {
    type Error = ();

    fn admit_route(&self, _route: &RouteTarget) -> Result<(), Self::Error> {
        Ok(())
    }

    fn ensure_project(&self, _key: &ProjectSession) -> Result<ProjectIngress, Self::Error> {
        Ok(ProjectIngress {
            endpoint: LocalUpstream::Tcp("127.0.0.1:39123".parse().unwrap()),
            generation: 0,
            unix_socket_root: None,
        })
    }
}

#[test]
fn zero_generation_is_never_proxyable() {
    let result = plan_request(
        &RouterConfig::default(),
        &ZeroGenerationRuntime,
        "api.zed-pkg.pr-481.local.indiebuild.dev",
        "/",
    );
    assert!(matches!(
        result,
        Err(IngressError::InvalidUpstream(
            InvalidUpstream::InvalidGeneration
        ))
    ));
}
