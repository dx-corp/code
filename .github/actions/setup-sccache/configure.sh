#!/usr/bin/env bash
# Select the sccache backend and export job-wide compiler-cache env.
# In auto mode only GCE runners can select GCS. Off-GCP hosts always
# use retained local disk (or the existing non-GCS fallback), even with WIF
# credentials. Explicit backend=gcs remains an intentional override.
# GCP runners never fall through to GitHub's Azure-hosted cache data plane.
# Off-GCP runners use SCCACHE_LOCAL_DIR or Borg's owned SCCACHE_DIR when it
# is absolute and writable (WSL: /var/cache/evalops-sccache, 40G default). GHA is only
# selected when the caller explicitly permits that fallback.
# GCE review jobs on 0.21.0 can write their own disk level while reading GCS.
# Hard-fail only if GCS or local disk was selected and sccache then reports
# a different Cache location.
set -euo pipefail

# Single bucket name; override via the action input / SCCACHE_GCS_BUCKET_NAME.
: "${GITHUB_ENV:?GITHUB_ENV is required}"
: "${GITHUB_WORKSPACE:?GITHUB_WORKSPACE is required}"
SCCACHE_GCS_BUCKET_NAME="${SCCACHE_GCS_BUCKET_NAME:-evalops-prod-ci-sccache}"
SCCACHE_BACKEND="${SCCACHE_BACKEND:-auto}"
SCCACHE_ALLOW_GHA_FALLBACK="${SCCACHE_ALLOW_GHA_FALLBACK:-true}"
SCCACHE_CURL="${SCCACHE_CURL:-curl}"
SCCACHE_BIN="${SCCACHE_BIN:-sccache}"
if ! resolved_sccache="$(command -v "${SCCACHE_BIN}")" \
  || [[ ! -f "${resolved_sccache}" || ! -x "${resolved_sccache}" ]]; then
  echo "::error::sccache executable is unavailable: ${SCCACHE_BIN}" >&2
  exit 1
fi
# Child tools can reset PATH after setup; retain the executable we verified.
SCCACHE_BIN="$(cd "$(dirname "${resolved_sccache}")" && pwd)/$(basename "${resolved_sccache}")"
SCCACHE_METADATA_EMAIL_URL="${SCCACHE_METADATA_EMAIL_URL:-http://169.254.169.254/computeMetadata/v1/instance/service-accounts/default/email}"
SCCACHE_METADATA_TOKEN_URL="${SCCACHE_METADATA_TOKEN_URL:-http://169.254.169.254/computeMetadata/v1/instance/service-accounts/default/token}"

case "${SCCACHE_ALLOW_GHA_FALLBACK}" in
  true | false) ;;
  *)
    echo "::error::setup-sccache allow-gha-fallback must be true or false (got ${SCCACHE_ALLOW_GHA_FALLBACK})" >&2
    exit 1
    ;;
esac

urlencode() {
  # RFC 3986 encode so prefix slashes become %2F in the objects.list query.
  local s="$1"
  local out="" c hex
  local i
  for ((i = 0; i < ${#s}; i++)); do
    c="${s:i:1}"
    case "${c}" in
      [a-zA-Z0-9._~-]) out+="${c}" ;;
      *)
        printf -v hex '%02X' "'${c}"
        out+="%${hex}"
        ;;
    esac
  done
  printf '%s' "${out}"
}

parse_access_token() {
  local json="$1"
  local rest
  rest="${json#*\"access_token\"}"
  if [[ "${rest}" == "${json}" ]]; then
    return 1
  fi
  rest="${rest#*:}"
  rest="${rest#*\"}"
  rest="${rest%%\"*}"
  if [[ -z "${rest}" ]]; then
    return 1
  fi
  printf '%s\n' "${rest}"
}

probe_metadata() {
  local url="$1"
  "${SCCACHE_CURL}" -sf --connect-timeout 2 --max-time 2 \
    -H "Metadata-Flavor: Google" \
    "${url}" || true
}

gce_identity="$(probe_metadata "${SCCACHE_METADATA_EMAIL_URL}")"
gce_identity="${gce_identity//$'\n'/}"

# Explicit GCS callers can use GitHub OIDC workload identity federation,
# including on a VM whose attached identity is only a reader. Auto mode uses
# it only on a GCE drone (a push to main, for the writer, so main's builds
# there fill the regional cache); off GCP, auto never pulls compiler
# artifacts out of GCP.
SCCACHE_WIF_CREDENTIALS_FILE="${SCCACHE_WIF_CREDENTIALS_FILE:-}"
SCCACHE_WIF_ACCESS_TOKEN="${SCCACHE_WIF_ACCESS_TOKEN:-}"
# google-github-actions/auth writes the federated credentials into the
# checkout (gha-creds-*.json), where they dirty a checkout that must be clean
# (scripts/ci/connectors-native-phases.py) and outlive the job on a persistent
# runner. Keep them in the job's temp directory, which the runner empties.
if [[ -n "${SCCACHE_WIF_CREDENTIALS_FILE}" && -f "${SCCACHE_WIF_CREDENTIALS_FILE}" \
  && "${SCCACHE_WIF_CREDENTIALS_FILE}" == "${GITHUB_WORKSPACE%/}/"* ]]; then
  wif_credentials_dir="${RUNNER_TEMP:?RUNNER_TEMP is required}/sccache-wif"
  mkdir -p "${wif_credentials_dir}"
  chmod 700 "${wif_credentials_dir}"
  moved_credentials="${wif_credentials_dir}/$(basename "${SCCACHE_WIF_CREDENTIALS_FILE}")"
  mv -f "${SCCACHE_WIF_CREDENTIALS_FILE}" "${moved_credentials}"
  SCCACHE_WIF_CREDENTIALS_FILE="${moved_credentials}"
fi
wif_ready=false
if [[ ( "${SCCACHE_BACKEND}" == "gcs" || ( "${SCCACHE_BACKEND}" == "auto" && -n "${gce_identity}" ) ) \
  && -n "${SCCACHE_WIF_CREDENTIALS_FILE}" && -f "${SCCACHE_WIF_CREDENTIALS_FILE}" \
  && -n "${SCCACHE_WIF_ACCESS_TOKEN}" ]]; then
  wif_ready=true
fi

# Only a push to main writes the shared cache. Pull request and merge-queue
# jobs run unreviewed code, so they read main's objects but cannot add or
# replace any.
if [[ "${GITHUB_EVENT_NAME:-}" == "push" && "${GITHUB_REF:-}" == "refs/heads/main" ]]; then
  gcs_rw_mode="READ_WRITE"
else
  gcs_rw_mode="READ_ONLY"
fi

# Persistent self-hosted hosts (the WSL box) export SCCACHE_LOCAL_DIR in the
# runner service environment. Ephemeral ARC pods do not; they keep GCS/GHA.
# Default size cap 40G; override with SCCACHE_CACHE_SIZE on the host.
SCCACHE_LOCAL_DIR="${SCCACHE_LOCAL_DIR:-}"
if [[ -z "${SCCACHE_LOCAL_DIR}" && -n "${BORG_CACHE_ROOT:-}" \
  && "${SCCACHE_DIR:-}" == "${BORG_CACHE_ROOT}/sccache" ]]; then
  # Borg already owns and probes this persistent cache. Keep explicit local
  # configuration first, and retain the existing writable/backend checks.
  SCCACHE_LOCAL_DIR="${SCCACHE_DIR}"
fi
SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE:-40G}"

local_disk_ready() {
  local dir="${SCCACHE_LOCAL_DIR}"
  if [[ -z "${dir}" ]]; then
    return 1
  fi
  if [[ "${dir}" != /* ]]; then
    echo "::warning::SCCACHE_LOCAL_DIR must be an absolute path (got ${dir}); ignoring"
    return 1
  fi
  if [[ ! -d "${dir}" ]]; then
    if ! mkdir -p "${dir}"; then
      echo "::warning::SCCACHE_LOCAL_DIR ${dir} could not be created; ignoring"
      return 1
    fi
  fi
  if [[ ! -w "${dir}" ]]; then
    echo "::warning::SCCACHE_LOCAL_DIR ${dir} is not writable; ignoring"
    return 1
  fi
  return 0
}

select_local_or_gha() {
  if local_disk_ready; then
    SCCACHE_BACKEND="local"
  elif [[ "${SCCACHE_ALLOW_GHA_FALLBACK}" == "true" && "${SCCACHE_NO_ACTIONS_CACHE_ENV:-}" != "1" ]]; then
    SCCACHE_BACKEND="gha"
  else
    SCCACHE_LOCAL_DIR="${RUNNER_TEMP:?RUNNER_TEMP is required}/sccache-no-gha-fallback"
    if ! local_disk_ready; then
      echo "::error::sccache ephemeral local fallback ${SCCACHE_LOCAL_DIR} is unavailable; refusing to use GitHub Actions cache" >&2
      exit 1
    fi
    SCCACHE_BACKEND="local"
  fi
}

case "${SCCACHE_BACKEND}" in
  auto)
    # Avoid cross-cloud compiler cache transfers even when a Borg job has
    # federated GCS credentials. GCE runners retain their regional GCS cache.
    if [[ -n "${gce_identity}" ]]; then
      SCCACHE_BACKEND="gcs"
    else
      select_local_or_gha
    fi
    ;;
  gcs | gha | local) ;;
  *)
    echo "::error::setup-sccache backend must be auto, gcs, local, or gha (got ${SCCACHE_BACKEND})" >&2
    exit 1
    ;;
esac

if [[ "${SCCACHE_BACKEND}" == "gha" && "${SCCACHE_ALLOW_GHA_FALLBACK}" != "true" ]]; then
  echo "::error::sccache GitHub Actions cache backend is disabled for this caller" >&2
  exit 1
fi

echo "sccache backend=${SCCACHE_BACKEND} gce_identity=${gce_identity:-none} wif=${wif_ready} gcs_rw_mode=${gcs_rw_mode} local_dir=${SCCACHE_LOCAL_DIR:-none}"

cache_source_root="${GITHUB_WORKSPACE}"
if [[ -n "${GITHUB_ACTION_PATH:-}" ]]; then
  action_source_root="$(cd "${GITHUB_ACTION_PATH}/../../.." && pwd)"
  if [[ -f "${action_source_root}/rust-toolchain.toml" || -f "${action_source_root}/mise.toml" ]]; then
    cache_source_root="${action_source_root}"
  fi
fi
rust_toolchain="${SCCACHE_RUST_TOOLCHAIN:-}"
if [[ "${rust_toolchain}" == *$'\n'* || "${rust_toolchain}" == *$'\r'* ]]; then
  echo "::error::explicit sccache Rust toolchain must be a single line" >&2
  exit 1
fi
if [[ -f "${cache_source_root}/rust-toolchain.toml" ]]; then
  if [[ -z "${rust_toolchain}" ]]; then
    rust_toolchain="$(
      awk -F'"' '/^channel = / { print $2; exit }' "${cache_source_root}/rust-toolchain.toml"
    )"
  fi
fi
if [[ -z "${rust_toolchain}" && -f "${cache_source_root}/mise.toml" ]]; then
  rust_toolchain="$(
    awk -F'"' '/^rust = / { print $2; exit }' "${cache_source_root}/mise.toml"
  )"
fi
if [[ -z "${rust_toolchain}" ]]; then
  echo "::error::unable to resolve rust toolchain from rust-toolchain.toml or mise.toml" >&2
  exit 1
fi

runner_os="${RUNNER_OS:?RUNNER_OS is required}"
gcs_key_prefix="sccache/${runner_os}/${rust_toolchain}/"
encoded_prefix="$(urlencode "${gcs_key_prefix}")"
# objects.list, not buckets.get: the runner GSA is roles/storage.objectUser,
# which grants storage.objects.* and not storage.buckets.get.
: "${SCCACHE_GCS_BUCKET_PROBE_URL:=https://storage.googleapis.com/storage/v1/b/${SCCACHE_GCS_BUCKET_NAME}/o?maxResults=1&prefix=${encoded_prefix}&fields=kind}"

if [[ "${SCCACHE_BACKEND}" == "gcs" ]]; then
  bucket_reason=""
  if [[ "${SCCACHE_REQUIRE_WIF:-false}" == "true" && "${wif_ready}" != true ]]; then
    bucket_reason="federated writer credentials are unavailable"
  elif [[ -z "${gce_identity}" && "${wif_ready}" != true ]]; then
    bucket_reason="no GCE metadata identity or federated credentials"
  else
    access_token=""
    if [[ "${wif_ready}" == "true" ]]; then
      access_token="${SCCACHE_WIF_ACCESS_TOKEN}"
    else
      token_json="$(probe_metadata "${SCCACHE_METADATA_TOKEN_URL}")"
      if access_token="$(parse_access_token "${token_json}")"; then
        :
      else
        access_token=""
      fi
    fi
    if [[ -z "${access_token}" ]]; then
      bucket_reason="metadata-server token is unavailable"
    else
      echo "sccache GCS probe ${SCCACHE_GCS_BUCKET_PROBE_URL}"
      probe_body="$(mktemp)"
      http_code=""
      set +e
      http_code="$("${SCCACHE_CURL}" -sS --connect-timeout 2 --max-time 5 \
        -o "${probe_body}" -w '%{http_code}' \
        -H "Authorization: Bearer ${access_token}" \
        -H "Accept: application/json" \
        "${SCCACHE_GCS_BUCKET_PROBE_URL}")"
      curl_status=$?
      set -e
      if [[ "${curl_status}" -ne 0 || -z "${http_code}" ]]; then
        http_code="000"
      fi
      rm -f "${probe_body}"
      case "${http_code}" in
        200) ;;
        404) bucket_reason="HTTP 404 (bucket missing)" ;;
        403) bucket_reason="HTTP 403 (permission denied)" ;;
        000) bucket_reason="HTTP 000 (probe transport failed)" ;;
        *) bucket_reason="HTTP ${http_code}" ;;
      esac
    fi
  fi
  if [[ -n "${bucket_reason}" ]]; then
    if [[ -n "${gce_identity}" && -z "${SCCACHE_LOCAL_DIR}" ]]; then
      SCCACHE_LOCAL_DIR="${RUNNER_TEMP}/sccache-gcp-fallback"
    fi
    select_local_or_gha
    if [[ "${SCCACHE_BACKEND}" == "local" ]]; then
      echo "::warning::sccache GCS bucket ${SCCACHE_GCS_BUCKET_NAME} probe failed: ${bucket_reason}; falling back to local disk instead of GitHub/Azure"
    else
      echo "::warning::sccache GCS bucket ${SCCACHE_GCS_BUCKET_NAME} probe failed: ${bucket_reason}; falling back to the GitHub Actions cache backend"
    fi
  elif [[ "${gcs_rw_mode}" == "READ_WRITE" && "${wif_ready}" != true ]]; then
    # A push to main without the federated writer keeps the machine identity.
    # GCE drones run as a read-only reader, so every cache write would fail
    # without a word (clippy job 149655303348): ask GCS whether this identity
    # may create objects, and read only when it may not.
    : "${SCCACHE_GCS_WRITE_PROBE_URL:=https://storage.googleapis.com/storage/v1/b/${SCCACHE_GCS_BUCKET_NAME}/iam/testPermissions?permissions=storage.objects.create}"
    set +e
    write_grant="$("${SCCACHE_CURL}" -sS --connect-timeout 2 --max-time 5 \
      -H "Authorization: Bearer ${access_token}" \
      -H "Accept: application/json" \
      "${SCCACHE_GCS_WRITE_PROBE_URL}")"
    set -e
    if [[ "${write_grant}" != *'"storage.objects.create"'* ]]; then
      gcs_rw_mode="READ_ONLY"
      echo "::warning::sccache ${gce_identity:-this identity} cannot write gs://${SCCACHE_GCS_BUCKET_NAME} and no writer credential was exchanged (give the job id-token: write and setup-sccache's wif-provider, reader-service-account and writer-service-account); reading only"
    fi
  fi
fi

if [[ "${SCCACHE_BACKEND}" == "local" ]]; then
  if ! local_disk_ready; then
    if [[ -n "${gce_identity}" ]]; then
      SCCACHE_LOCAL_DIR="${RUNNER_TEMP}/sccache-gcp-fallback"
      if ! local_disk_ready; then
        echo "::error::sccache GCP local fallback ${SCCACHE_LOCAL_DIR} is unavailable; refusing to use GitHub/Azure" >&2
        exit 1
      fi
      echo "::warning::sccache local disk cache is not configured; using ephemeral local disk instead of GitHub/Azure"
    else
      select_local_or_gha
      if [[ "${SCCACHE_BACKEND}" == "local" ]]; then
        echo "::warning::sccache persistent local disk cache is not configured; using ephemeral local disk instead of GitHub Actions cache"
      else
        echo "::warning::sccache local disk cache is not configured (set SCCACHE_LOCAL_DIR to an absolute writable path on a persistent host); falling back to the GitHub Actions cache backend"
      fi
    fi
  fi
fi

echo "sccache selected backend=${SCCACHE_BACKEND}"

# Job 156220146715 had 1,100 misses and saved none. In sccache 0.21.0
# MultiLevelStorage::check permits a writable disk with a read-only remote.
# Older versions made the entire chain read-only. Keep their GCS-only path.
gcs_disk_l0=false
if [[ "${SCCACHE_BACKEND}" == "gcs" ]] && local_disk_ready; then
  if [[ "${gcs_rw_mode}" == "READ_WRITE" ]]; then
    gcs_disk_l0=true
  elif [[ -z "${gce_identity}" ]]; then
    SCCACHE_BACKEND="local"
    echo "sccache selected backend=${SCCACHE_BACKEND}"
  elif [[ "${GITHUB_EVENT_NAME:-}" == pull_request || "${GITHUB_EVENT_NAME:-}" == merge_group ||
          ( "${GITHUB_EVENT_NAME:-}" == workflow_dispatch && "${GITHUB_WORKFLOW:-}" == pr-gates &&
            "${GITHUB_JOB:-}" =~ ^merge-gate(-tests|-clippy)?$ ) ]]; then
    # Job 156355233960 discarded 2,518 misses on the GCS-only replay path.
    # Separate replays from reviews and both from main. Never request a
    # writer credential for these jobs, even when a local level is available.
    if [[ "$("${SCCACHE_BIN}" --version)" == "sccache 0.21.0" ]]; then
      SCCACHE_LOCAL_DIR="${SCCACHE_LOCAL_DIR%/}/${GITHUB_EVENT_NAME}"
      if local_disk_ready; then
        gcs_disk_l0=true
      fi
    fi
  fi
fi

if [[ "${gcs_disk_l0}" == true ]]; then
  echo "sccache multi-level: L0 disk ${SCCACHE_LOCAL_DIR}, L1 gcs ${SCCACHE_GCS_BUCKET_NAME} (${gcs_rw_mode})"
elif [[ "${SCCACHE_BACKEND}" == "gcs" && "${gcs_rw_mode}" == "READ_ONLY" ]]; then
  echo "::notice::sccache GCS is read-only for this event; misses are not saved, and sccache reports rejected post-miss uploads as Cache write errors. Only pushes to main populate this shared cache."
fi

# Self-hosted machines run several Actions runners against one network
# namespace. Give each job its own Unix socket so concurrent sccache servers
# cannot contend for the default 127.0.0.1:4226 endpoint.
server_key="$(
  printf '%s\n' \
    "${GITHUB_RUN_ID:?GITHUB_RUN_ID is required}" \
    "${GITHUB_RUN_ATTEMPT:?GITHUB_RUN_ATTEMPT is required}" \
    "${GITHUB_JOB:?GITHUB_JOB is required}" \
    "${RUNNER_NAME:?RUNNER_NAME is required}" \
    | cksum | awk '{print $1}'
)"
SCCACHE_SERVER_UDS="${RUNNER_TEMP:?RUNNER_TEMP is required}/sccache-${server_key}.sock"
rm -f "${SCCACHE_SERVER_UDS}"

# Strip each job's own roots from Rust cache keys so jobs share objects across
# slots and job kinds. A drone slot gives every job its own checkout path and
# Cargo home (registry crates compile with their source under CARGO_HOME as the
# working directory), and sccache hashes the working directory and every
# CARGO_* variable. sccache 0.21 strips these base directories from both and
# leaves CARGO_TARGET_DIR and CARGO_BUILD_* out of the key; with 0.15 any
# difference in those paths missed every crate. A Cargo home set after this
# step is not covered; its registry crates then miss as before. A drone also
# gives each slot its own CARGO_INSTALL_ROOT, which rustc never reads but which
# made every key belong to one slot.
sccache_basedirs="${GITHUB_WORKSPACE}"
if [[ "${CARGO_HOME:-}" == /* && "${CARGO_HOME}" != *:* && "${CARGO_HOME%/}" != "${GITHUB_WORKSPACE%/}" ]]; then
  sccache_basedirs="${sccache_basedirs}:${CARGO_HOME%/}"
fi
if [[ "${CARGO_INSTALL_ROOT:-}" == /* && "${CARGO_INSTALL_ROOT}" != *:* ]]; then
  sccache_basedirs="${sccache_basedirs}:${CARGO_INSTALL_ROOT%/}"
fi

# The repository's sqlx query-data wrapper keeps the RUSTC_WRAPPER slot, the
# only one a `cargo clippy` compile reaches, and runs sccache after it
# (scripts/dev/sqlx/rustc.sh).
rustc_wrapper="${SCCACHE_BIN}"
sqlx_wrapper="${GITHUB_WORKSPACE%/}/scripts/dev/sqlx/rustc.sh"
# A job may check this repository out below the workspace (dex-maestro-smoke.yml
# uses platform/). Plain sccache there reuses a vendored protoc that names
# another slot's Cargo home, which may be gone.
[[ -x "${sqlx_wrapper}" ]] || sqlx_wrapper="${cache_source_root}/scripts/dev/sqlx/rustc.sh"
if [[ -f "${sqlx_wrapper}" && -x "${sqlx_wrapper}" ]]; then
  rustc_wrapper="${sqlx_wrapper}"
  echo "MONO_SQLX_NEXT_RUSTC_WRAPPER=${SCCACHE_BIN}" >>"${GITHUB_ENV}"
  export MONO_SQLX_NEXT_RUSTC_WRAPPER="${SCCACHE_BIN}"
fi
{
  echo "SCCACHE_IDLE_TIMEOUT=0"
  echo "RUSTC_WRAPPER=${rustc_wrapper}"
  echo "SCCACHE_BASEDIRS=${sccache_basedirs}"
  echo "SCCACHE_SERVER_UDS=${SCCACHE_SERVER_UDS}"
} >>"${GITHUB_ENV}"
export SCCACHE_IDLE_TIMEOUT=0
export RUSTC_WRAPPER="${rustc_wrapper}"
export SCCACHE_BASEDIRS="${sccache_basedirs}"
export SCCACHE_SERVER_UDS

if [[ "${SCCACHE_BACKEND}" != "gcs" ]]; then
  # sccache prefers an inherited GCS bucket over either fallback. Clear it
  # for daemon startup and for later steps that can restart the daemon.
  {
    echo "SCCACHE_GCS_BUCKET="
    echo "SCCACHE_GCS_RW_MODE="
    echo "SCCACHE_GCS_KEY_PREFIX="
    echo "SCCACHE_GCS_KEY_PATH="
  } >>"${GITHUB_ENV}"
  unset SCCACHE_GCS_BUCKET SCCACHE_GCS_RW_MODE SCCACHE_GCS_KEY_PREFIX SCCACHE_GCS_KEY_PATH
fi

if [[ "${SCCACHE_BACKEND}" == "gcs" ]]; then
  {
    echo "SCCACHE_GCS_BUCKET=${SCCACHE_GCS_BUCKET_NAME}"
    echo "SCCACHE_GCS_RW_MODE=${gcs_rw_mode}"
    echo "SCCACHE_GCS_KEY_PREFIX=${gcs_key_prefix}"
    if [[ "${wif_ready}" == true ]]; then
      # Federated (external_account) credentials from google-github-actions/auth.
      echo "SCCACHE_GCS_KEY_PATH=${SCCACHE_WIF_CREDENTIALS_FILE}"
    fi
  } >>"${GITHUB_ENV}"
  export SCCACHE_GCS_BUCKET="${SCCACHE_GCS_BUCKET_NAME}"
  export SCCACHE_GCS_RW_MODE="${gcs_rw_mode}"
  export SCCACHE_GCS_KEY_PREFIX="${gcs_key_prefix}"
  if [[ "${wif_ready}" == true ]]; then
    export SCCACHE_GCS_KEY_PATH="${SCCACHE_WIF_CREDENTIALS_FILE}"
  fi
  if [[ "${gcs_disk_l0}" == true ]]; then
    {
      echo "SCCACHE_DIR=${SCCACHE_LOCAL_DIR}"
      echo "SCCACHE_CACHE_SIZE=${SCCACHE_CACHE_SIZE}"
      echo "SCCACHE_MULTILEVEL_CHAIN=disk,gcs"
    } >>"${GITHUB_ENV}"
    export SCCACHE_DIR="${SCCACHE_LOCAL_DIR}"
    export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE}"
    export SCCACHE_MULTILEVEL_CHAIN="disk,gcs"
  else
    unset SCCACHE_MULTILEVEL_CHAIN
  fi
  # Do not set SCCACHE_GHA_ENABLED: that would select the GitHub Actions
  # cache backend. mozilla-actions/sccache-action only installs the binary.
  # Do not set SCCACHE_GCS_CREDENTIALS_URL: that is TaskCluster token fetch
  # in sccache 0.15. OpenDAL Gcs loads the GCE metadata server token when
  # no credential_path / token is set (default service account).
elif [[ "${SCCACHE_BACKEND}" == "local" ]]; then
  {
    echo "SCCACHE_DIR=${SCCACHE_LOCAL_DIR}"
    echo "SCCACHE_CACHE_SIZE=${SCCACHE_CACHE_SIZE}"
  } >>"${GITHUB_ENV}"
  export SCCACHE_DIR="${SCCACHE_LOCAL_DIR}"
  export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE}"
  # Do not set SCCACHE_GHA_ENABLED or GCS vars: local disk is SCCACHE_DIR.
else
  echo "SCCACHE_GHA_ENABLED=true" >>"${GITHUB_ENV}"
  export SCCACHE_GHA_ENABLED=true
fi

# A live sccache 0.15 server with a multi-level chain reports only
# "Cache location  Multi-level (N levels)"; its stats do not name the level
# backends. So read the chain back from sccache itself before starting the
# server: --show-stats with no server on its socket renders the configured
# levels from this environment (the one the server starts with) without
# starting a server, e.g.
#   Cache location                  Multi-level (2 levels)
#     L0 (disk)                     Local disk: "<dir>"
#     L1 (gcs)                      gcs, name: <bucket>, prefix: /<prefix>
# The bucket itself was probed above, and the server below starts only after
# sccache's own storage check reads every level (an unreadable GCS level fails
# startup).
if [[ "${gcs_disk_l0}" == true ]]; then
  readback_socket="${RUNNER_TEMP}/sccache-${server_key}-readback.sock"
  rm -f "${readback_socket}"
  if ! readback="$(SCCACHE_SERVER_UDS="${readback_socket}" "${SCCACHE_BIN}" --show-stats 2>&1)"; then
    printf '%s\n' "${readback}" >&2
    echo "::error::sccache could not read back its multi-level cache configuration" >&2
    exit 1
  fi
  level_location() {
    awk -v level="  $1 " -v want="$2" \
      'index($0, level) == 1 && index($0, want) { found = 1 } END { exit !found }' <<<"${readback}"
  }
  grep -E '^Cache location|^  L[0-9]+ \([a-z0-9]+\) +[^ 0-9]' <<<"${readback}" | grep -vE ' (hits|misses|hit rate|writes|write failures|backfills (from|to)|avg cache (write|read hit)) ' || true
  if ! grep -qF "Multi-level (2 levels)" <<<"${readback}" \
    || ! level_location "L0 (disk)" "Local disk: \"${SCCACHE_DIR}\"" \
    || ! level_location "L1 (gcs)" "gcs, name: ${SCCACHE_GCS_BUCKET_NAME}, prefix: /${gcs_key_prefix}"; then
    echo "::error::sccache configuration readback is not disk ${SCCACHE_DIR} then GCS bucket ${SCCACHE_GCS_BUCKET_NAME} prefix ${gcs_key_prefix}" >&2
    exit 1
  fi
fi

if startup_output="$("${SCCACHE_BIN}" --start-server 2>&1)"; then
  printf '%s\n' "${startup_output}"
else
  startup_status=$?
  printf '%s\n' "${startup_output}" >&2
  if [[ "${startup_output}" != *"Timed out waiting for server startup"* ]]; then
    exit "${startup_status}"
  fi
  # The startup client can time out just before its job-local daemon becomes
  # ready. Require an acknowledged daemon request before inspecting the
  # backend; --show-stats can synthesize empty stats without a server.
  echo "::warning::sccache startup client timed out; checking daemon readiness"
fi
# Each job owns a fresh daemon and has not compiled yet. ZeroStats requires an
# actual server connection and acknowledgement; it cannot report cached config
# as readiness. Keep the following backend validation independently required.
"${SCCACHE_BIN}" --zero-stats
stats="$("${SCCACHE_BIN}" --show-stats)"
printf '%s\n' "${stats}"

if [[ "${SCCACHE_BACKEND}" == "gcs" ]]; then
  if [[ "${gcs_disk_l0}" == true ]]; then
    # The live server's levels were read back above; it must be serving the
    # two-level chain (sccache 0.15 prints only the level count here).
    if ! grep -qF "Multi-level (2 levels)" <<<"${stats}"; then
      echo "::error::sccache server is not serving the multi-level disk ${SCCACHE_DIR} then GCS chain that was read back" >&2
      exit 1
    fi
  # sccache 0.15 RemoteStorage::location prints OpenDAL scheme/name/root:
  # "gcs, name: <bucket>, prefix: <root>"
  elif ! grep -qF "gcs, name: ${SCCACHE_GCS_BUCKET_NAME}" <<<"${stats}"; then
    echo "::error::sccache Cache location is not GCS bucket ${SCCACHE_GCS_BUCKET_NAME} on ARC after a successful bucket probe" >&2
    exit 1
  fi
elif [[ "${SCCACHE_BACKEND}" == "local" ]]; then
  # sccache 0.15 disk cache prints the directory in Cache location.
  if ! grep -qF "${SCCACHE_DIR}" <<<"${stats}"; then
    echo "::error::sccache Cache location is not local disk ${SCCACHE_DIR} after SCCACHE_LOCAL_DIR was accepted" >&2
    exit 1
  fi
fi
