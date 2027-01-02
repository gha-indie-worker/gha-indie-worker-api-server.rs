use super::*;

#[test]
fn resolves_service_project_session_subdomain() {
    let route = RouterConfig::default()
        .resolve(
            "API.ZED-PKG.PR-481.LOCAL.INDIEBUILD.DEV",
            "/v1/packages?limit=20",
        )
        .unwrap();

    assert_eq!(
        route,
        RouteTarget {
            project: "zed-pkg".into(),
            session: "pr-481".into(),
            service: "api".into(),
            upstream_path: "/v1/packages?limit=20".into(),
        }
    );
}

#[test]
fn strips_ingress_port_before_subdomain_resolution() {
    let route = RouterConfig::default()
        .resolve(
            "admin-api.zed-pkg.pr-481.local.indiebuild.dev:8443",
            "/healthz",
        )
        .unwrap();
    assert_eq!(route.service, "admin-api");
}

#[test]
fn falls_back_to_subpath_routing_on_loopback() {
    let route = RouterConfig::default()
        .resolve(
            "127.0.0.1:8080",
            "/p/zed-pkg/pr-481/admin-web/settings/profile",
        )
        .unwrap();
    assert_eq!(route.project, "zed-pkg");
    assert_eq!(route.session, "pr-481");
    assert_eq!(route.service, "admin-web");
    assert_eq!(route.upstream_path, "/settings/profile");
}

#[test]
fn supports_bracketed_ipv6_loopback_for_path_fallback() {
    let route = RouterConfig::default()
        .resolve("[::1]:8080", "/p/zed-pkg/pr-481/api/healthz")
        .unwrap();
    assert_eq!(route.service, "api");
}

#[test]
fn arbitrary_hosts_cannot_use_path_fallback() {
    assert_eq!(
        RouterConfig::default().resolve("attacker.example", "/p/zed-pkg/pr-481/api/healthz",),
        Err(RoutingError::UnsupportedHost)
    );
}

#[test]
fn configured_gateway_can_use_path_fallback() {
    let mut config = RouterConfig::default();
    config
        .path_fallback_hosts
        .push("gateway.indiebuild.dev".into());
    let route = config
        .resolve(
            "gateway.indiebuild.dev:443",
            "/p/zed-pkg/pr-481/api/healthz",
        )
        .unwrap();
    assert_eq!(route.project, "zed-pkg");
}

#[test]
fn names_ignore_case_in_both_modes_but_the_path_keeps_it() {
    let config = RouterConfig::default();
    let by_path = config
        .resolve("localhost", "/p/ZED-PKG/Pr-481/API/Some/File?Q=A")
        .unwrap();
    let by_host = config
        .resolve("API.ZED-PKG.Pr-481.local.indiebuild.dev", "/Some/File?Q=A")
        .unwrap();
    assert_eq!(by_path, by_host);
    assert_eq!(by_path.project, "zed-pkg");
    assert_eq!(by_path.upstream_path, "/Some/File?Q=A");
}

#[test]
fn listed_gateway_below_the_routing_suffix_uses_path_routing() {
    let path = "/p/zed-pkg/pr-481/api/healthz";
    for gateway in [
        "gateway.local.indiebuild.dev",
        "edge.gateway.local.indiebuild.dev",
        "a.b.c.local.indiebuild.dev",
    ] {
        let mut config = RouterConfig::default();
        assert_ne!(
            config.resolve(gateway, path).map(|route| route.project),
            Ok("zed-pkg".to_owned()),
            "{gateway} is not listed yet"
        );
        config.path_fallback_hosts.push(gateway.into());
        let route = config.resolve(gateway, path).unwrap();
        assert_eq!(route.project, "zed-pkg", "{gateway}");
        assert_eq!(route.upstream_path, "/healthz", "{gateway}");
    }
}

#[test]
fn preserves_query_when_path_route_targets_service_root() {
    let route = RouterConfig::default()
        .resolve("localhost", "/p/zed-pkg/pr-481/api?limit=20&cursor=abc")
        .unwrap();
    assert_eq!(route.upstream_path, "/?limit=20&cursor=abc");
}

#[test]
fn rejects_ambiguous_or_invalid_labels() {
    assert_eq!(
        RouterConfig::default().resolve("api.bad_project.pr-1.local.indiebuild.dev", "/",),
        Err(RoutingError::InvalidHost)
    );
}

#[test]
fn rejects_dns_labels_over_sixty_three_bytes() {
    let too_long = "a".repeat(64);
    let host = format!("api.{too_long}.pr-1.local.indiebuild.dev");
    assert_eq!(
        RouterConfig::default().resolve(&host, "/"),
        Err(RoutingError::InvalidHost)
    );
}

#[test]
fn rejects_malformed_ports() {
    assert_eq!(
        RouterConfig::default().resolve("localhost:not-a-port", "/p/a/b/c"),
        Err(RoutingError::InvalidHost)
    );
}

#[test]
fn rejects_path_normalization_ambiguity() {
    for target in [
        "/p/zed-pkg/pr-1/api/../admin",
        "/p/zed-pkg/pr-1/api/%2e%2e/admin",
        "/p/zed-pkg/pr-1/api/%252e%252e/admin",
        "/p/zed-pkg/pr-1/api/%25252E/admin",
        "/p/zed-pkg/pr-1/api/a%2fb",
        "/p/zed-pkg/pr-1/api/a\\b",
    ] {
        assert_eq!(
            RouterConfig::default().resolve("localhost", target),
            Err(RoutingError::InvalidPath),
            "target={target}"
        );
    }
    assert_eq!(
        RouterConfig::default()
            .resolve_subdomain("api.zed-pkg.pr-1.local.indiebuild.dev", "/a/../admin"),
        Err(RoutingError::InvalidPath),
        "the public entry points must agree"
    );
}

#[test]
fn rejects_invalid_router_configuration() {
    let config = RouterConfig {
        domain_suffix: "".into(),
        path_prefix: "/p".into(),
        path_fallback_hosts: vec!["localhost".into()],
    };
    assert_eq!(
        config.resolve("localhost", "/p/a/b/c"),
        Err(RoutingError::InvalidConfig)
    );
}

#[test]
fn upstream_path_never_starts_with_two_slashes() {
    let config = RouterConfig::default();
    for (host, target) in [
        ("localhost", "/p/zed-pkg/pr-1/api//admin"),
        ("localhost", "/p/zed-pkg/pr-1/api//"),
        (
            "api.zed-pkg.pr-1.local.indiebuild.dev",
            "//evil.example/admin",
        ),
    ] {
        assert_eq!(
            config.resolve(host, target),
            Err(RoutingError::InvalidPath),
            "{host} {target}"
        );
    }
    let route = config
        .resolve("localhost", "/p/zed-pkg/pr-1/api/a//b?next=//c")
        .unwrap();
    assert_eq!(route.upstream_path, "/a//b?next=//c");
}

#[test]
fn incomplete_routes_name_the_missing_part() {
    let config = RouterConfig::default();
    for (host, target, expected) in [
        ("localhost", "/p/a", RoutingError::MissingSession),
        ("localhost", "/p/a/b", RoutingError::MissingService),
        ("localhost", "/p/a/b/", RoutingError::MissingService),
        ("b.local.indiebuild.dev", "/", RoutingError::MissingProject),
        (
            "a.b.local.indiebuild.dev",
            "/",
            RoutingError::MissingService,
        ),
        ("localhost:1:2", "/p/a/b/c", RoutingError::InvalidHost),
        ("localhost:0", "/p/a/b/c", RoutingError::InvalidHost),
        (":80", "/p/a/b/c", RoutingError::InvalidHost),
    ] {
        assert_eq!(
            config.resolve(host, target),
            Err(expected),
            "{host} {target}"
        );
    }
}
