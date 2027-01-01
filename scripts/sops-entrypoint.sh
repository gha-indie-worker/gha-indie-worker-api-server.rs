#!/bin/sh
# Decrypt ores-sops ciphertext at RUN time, then exec the real command.
#
# Ciphertext is mounted read-only at $SOPS_SECRETS_FILE (default
# /run/secrets/app.env); it is never copied into the image. The age key arrives
# at runtime through SOPS_AGE_KEY_FILE (preferred) or SOPS_AGE_KEY. Plaintext
# exists only in this process environment before exec.
#
# Kubernetes and Cloud Run pass secrets as plain environment variables and give
# neither a file nor a key, so that starts normally. Only one of the two is a
# mistake, and the server must not start without the secrets it was meant to
# have. SOPS_REQUIRE_KEY=1 makes both mandatory.
set -eu

: "${SOPS_SECRETS_FILE:=/run/secrets/app.env}"

refuse() {
  echo "sops-entrypoint: $1; refusing to start" >&2
  exit 1
}

have_file=0
have_key=0
[ ! -f "$SOPS_SECRETS_FILE" ] || have_file=1
[ -z "${SOPS_AGE_KEY:-}${SOPS_AGE_KEY_FILE:-}" ] || have_key=1

case "$have_file$have_key" in
  11) ;;
  10) refuse "$SOPS_SECRETS_FILE is mounted, but neither SOPS_AGE_KEY_FILE nor SOPS_AGE_KEY is set" ;;
  01) refuse "an age key is set, but $SOPS_SECRETS_FILE is not mounted" ;;
  00)
    [ "${SOPS_REQUIRE_KEY:-0}" != "1" ] ||
      refuse "SOPS_REQUIRE_KEY=1, but $SOPS_SECRETS_FILE and the age key are missing"
    echo "sops-entrypoint: no secrets file and no age key; using the environment as it is" >&2
    exec "$@"
    ;;
esac

command -v sops >/dev/null 2>&1 || { echo "sops-entrypoint: sops binary not in image" >&2; exit 1; }

secrets=$(sops --decrypt --input-type dotenv --output-type dotenv "$SOPS_SECRETS_FILE") || {
  echo "sops-entrypoint: failed to decrypt $SOPS_SECRETS_FILE" >&2
  exit 1
}

# Parse with read + export; values never run as code. Split on the first '=' only so URLs,
# base64 values and JWTs stay intact. Orchestrator-set variables win.
# (including OTEL_* set by the Deployment / this image's ENV).
while IFS='=' read -r key value; do
  case "$key" in
    '' | '#'* | sops_*) continue ;;
    *[!A-Za-z0-9_]* | [0-9]*) echo "sops-entrypoint: skipping invalid variable name" >&2; continue ;;
  esac
  if ! printenv "$key" >/dev/null 2>&1; then
    export "$key=$value"
  fi
done <<EOF_SECRETS
$secrets
EOF_SECRETS
unset secrets

# Application becomes PID 1 so docker stop / Kubernetes SIGTERM reach it.
exec "$@"
