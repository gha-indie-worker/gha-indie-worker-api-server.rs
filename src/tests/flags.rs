use super::*;

#[test]
fn unknown_options_fail_closed_without_echoing_values() {
    let error = resolve_from(
        &[
            "server".to_owned(),
            "--definitely-unknown=do-not-echo".to_owned(),
        ],
        std::iter::empty(),
    )
    .expect_err("unknown option");
    assert!(error.contains("--definitely-unknown"));
    assert!(!error.contains("do-not-echo"));
}

#[test]
fn public_bind_flag_overrides_environment() {
    let resolved = resolve_from(
        &[
            "server".to_owned(),
            "--gha-indie-worker-api-bind=127.0.0.1:9090".to_owned(),
        ],
        [(
            "GHA_INDIE_WORKER_API_BIND".to_owned(),
            "127.0.0.1:8080".to_owned(),
        )],
    )
    .expect("public bind override");

    assert_eq!(
        resolved
            .get("GHA_INDIE_WORKER_API_BIND")
            .map(String::as_str),
        Some("127.0.0.1:9090")
    );
}

#[test]
fn nats_url_is_environment_only() {
    let credentialed = "nats://worker:synthetic-credential@nats.internal:4222";
    let resolved = resolve_from(
        &["server".to_owned()],
        [(NATS_URL_ENV.to_owned(), credentialed.to_owned())],
    )
    .expect("environment-only NATS URL");
    assert_eq!(
        resolved.get(NATS_URL_ENV).map(String::as_str),
        Some(credentialed)
    );

    let error = resolve_from(
        &[
            "server".to_owned(),
            format!("--gha-indie-worker-nats-url={credentialed}"),
        ],
        std::iter::empty(),
    )
    .expect_err("NATS URL must not be accepted through argv");
    assert!(error.contains("--gha-indie-worker-nats-url"));
    assert!(!error.contains("synthetic-credential"));
}

#[test]
fn blank_nats_url_is_not_materialized() {
    let resolved = resolve_from(
        &["server".to_owned()],
        [(NATS_URL_ENV.to_owned(), "   ".to_owned())],
    )
    .expect("blank NATS URL");

    assert!(!resolved.contains_key(NATS_URL_ENV));
}

#[test]
fn plaintext_dotenv_is_not_a_runtime_source() {
    const SOURCE: &str = include_str!("../flags.rs");
    let production = SOURCE.split("#[cfg(test)]").next().unwrap_or(SOURCE);
    assert!(!production.contains("parsed.dotenv"));
    assert!(!production.contains("dotenv_overrides"));
}

#[cfg(unix)]
#[test]
fn invalid_utf8_process_inputs_fail_closed_without_panicking() {
    use std::os::unix::ffi::OsStringExt;

    let bad = OsString::from_vec(vec![0xff]);
    assert_eq!(
        utf8_arguments([bad.clone()]).expect_err("invalid argv must fail"),
        "command-line arguments must be valid UTF-8"
    );
    assert_eq!(
        utf8_environment([(OsString::from("KEY"), bad)]).expect_err("invalid env value must fail"),
        "environment variable values must be valid UTF-8"
    );
}
