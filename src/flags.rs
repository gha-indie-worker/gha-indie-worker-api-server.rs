//! Fail-closed argv and environment resolution through flags-2-env.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;

use flags2env::BundledFlags2Env;
use tempfile::NamedTempFile;

const CONTRACT: &str = include_str!("../.cli-flags.toml");
const NATS_URL_ENV: &str = "GHA_INDIE_WORKER_NATS_URL";

pub fn resolve() -> Result<BTreeMap<String, String>, String> {
    let argv = utf8_arguments(std::env::args_os())?;
    let environment = utf8_environment(std::env::vars_os())?;
    resolve_from(&argv, environment)
}

fn utf8_arguments(arguments: impl IntoIterator<Item = OsString>) -> Result<Vec<String>, String> {
    arguments
        .into_iter()
        .map(|argument| {
            argument
                .into_string()
                .map_err(|_| "command-line arguments must be valid UTF-8".to_owned())
        })
        .collect()
}

fn utf8_environment(
    environment: impl IntoIterator<Item = (OsString, OsString)>,
) -> Result<BTreeMap<String, String>, String> {
    environment
        .into_iter()
        .map(|(name, value)| {
            let name = name
                .into_string()
                .map_err(|_| "environment variable names must be valid UTF-8".to_owned())?;
            let value = value
                .into_string()
                .map_err(|_| "environment variable values must be valid UTF-8".to_owned())?;
            Ok((name, value))
        })
        .collect()
}

fn resolve_from(
    argv: &[String],
    environment: impl IntoIterator<Item = (String, String)>,
) -> Result<BTreeMap<String, String>, String> {
    let environment = environment.into_iter().collect::<BTreeMap<_, _>>();
    let contract = NamedTempFile::new()
        .map_err(|error| format!("cannot create embedded flags-2-env contract: {error}"))?;
    contract
        .as_file()
        .write_all(CONTRACT.as_bytes())
        .map_err(|error| format!("cannot materialize embedded flags-2-env contract: {error}"))?;
    let path = contract
        .path()
        .to_str()
        .ok_or_else(|| "flags-2-env contract path is not valid UTF-8".to_owned())?;
    let parser = BundledFlags2Env::new();
    parser
        .audit_config(Some(path))
        .map_err(|error| format!("flags-2-env contract audit failed: {error}"))?;
    let parsed = parser
        .parse_structured(argv, Some(path))
        .map_err(|error| format!("flags-2-env parsing failed: {error}"))?;

    if !parsed.unknown_options.is_empty() {
        let names = parsed
            .unknown_options
            .iter()
            .map(|option| option.split('=').next().unwrap_or_default())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!("unknown command-line option(s): {names}"));
    }
    if !parsed.errors.is_empty() {
        return Err(format!(
            "invalid command-line value(s): {}",
            parsed.errors.join("; ")
        ));
    }
    if !parsed.extras.is_empty() {
        return Err(format!(
            "unexpected positional argument(s): {}",
            parsed.extras.len()
        ));
    }

    // The public flag catalog owns argv normalization, but plaintext dotenv is
    // not an application configuration source for this fleet. Start from the
    // explicit process environment and overlay only values actually supplied as
    // declared public flags.
    let raw = environment
        .clone()
        .into_iter()
        .chain(parsed.provided_flags)
        .collect::<BTreeMap<_, _>>();
    let typed = parser
        .coerce::<serde_json::Map<String, serde_json::Value>, _>(&raw, Some(path))
        .map_err(|error| format!("flags-2-env typed configuration failed: {error}"))?;
    // NATS endpoints can legally embed credentials. Keep that value outside
    // argv/flags-2-env and copy it only from the process secret boundary.
    let nats_url = environment
        .get(NATS_URL_ENV)
        .filter(|value| !value.trim().is_empty())
        .map(|value| Ok((NATS_URL_ENV.to_owned(), value.clone())));

    typed
        .into_iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(name, value)| scalar_string(&name, value).map(|value| (name, value)))
        .chain(nats_url)
        .collect()
}

fn scalar_string(name: &str, value: serde_json::Value) -> Result<String, String> {
    match value {
        serde_json::Value::String(value) => Ok(value),
        serde_json::Value::Bool(value) => Ok(value.to_string()),
        serde_json::Value::Number(value) => Ok(value.to_string()),
        serde_json::Value::Null | serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            Err(format!(
                "flags-2-env returned a non-scalar value for {name}"
            ))
        }
    }
}

#[cfg(test)]
#[path = "tests/flags.rs"]
mod tests;
