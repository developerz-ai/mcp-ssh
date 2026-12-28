#!/usr/bin/env bash
# mcp-ssh one-shot installer.
#
#   curl -fsSL https://raw.githubusercontent.com/developerz-ai/mcp-ssh/main/deploy/install.sh | sudo bash
#   … | sudo bash -s -- --upgrade                    # unattended, keeps every setting
#   … | sudo bash -s -- --upgrade --version 2.2.0    # that release: a pin, or a rollback
#
# Downloads the .deb from GitHub releases (the latest, or --version) and verifies
# it against the release's SHA256SUMS. Then either installs it, prompts for the
# username + password, runs it as a systemd service and prints how to verify
# (re-runnable: it re-applies your settings), or, with --upgrade, replaces the
# package, restarts the service and waits for it to answer. --upgrade never
# prompts, and also works from inside mcp-ssh, whose restart kills this script.
set -euo pipefail

REPO="developerz-ai/mcp-ssh"
CONF_DIR="/etc/mcp-ssh"
CONF="$CONF_DIR/config.toml"
ENV_FILE="$CONF_DIR/mcp-ssh.env"
OVERRIDE_DIR="/etc/systemd/system/mcp-ssh.service.d"

die() { echo "error: $*" >&2; exit 1; }

UPGRADE=false
VERSION=""
while [ $# -gt 0 ]; do
  case "$1" in
    --upgrade) UPGRADE=true ;;
    --version)
      VERSION="${2:-}"
      VERSION="${VERSION#v}"
      [[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$ ]] \
        || die "--version needs a release number, like 2.2.0"
      shift
      ;;
    *) die "unknown argument '$1' (usage: install.sh [--upgrade] [--version X.Y.Z])" ;;
  esac
  shift
done

[ "$(id -u)" -eq 0 ] || die "run as root (use: curl -fsSL … | sudo bash)"

# Prompts must read from the terminal, not the curl pipe feeding our stdin.
TTY=/dev/tty
ask()      { local v; printf '%s' "$1" >"$TTY"; read -r v <"$TTY"; printf '%s' "$v"; }
ask_secret(){ local v; printf '%s' "$1" >"$TTY"; read -rs v <"$TTY"; printf '\n' >"$TTY"; printf '%s' "$v"; }

# Escape a value for a double-quoted TOML string so a quote, backslash, or
# newline in the username/password can't corrupt or alter config.toml.
toml_escape() {
  local s=$1
  s=${s//\\/\\\\}
  s=${s//\"/\\\"}
  s=${s//$'\n'/\\n}
  s=${s//$'\r'/\\r}
  printf '%s' "$s"
}

# Wait up to $1 seconds for the running server to answer /healthz. Asks the
# kernel where it listens, so any bind address or port the operator set works.
wait_healthy() {
  local deadline=$((SECONDS + $1)) pid addr
  while :; do
    pid="$(systemctl show -p MainPID --value mcp-ssh)"
    addr="$(ss -Hltnp | awk -v pid="pid=$pid," 'index($0, pid) { sub(/^\*/, "[::]", $4); print $4; exit }')"
    if [ -n "$addr" ] && curl -fsS -m 5 -o /dev/null "http://$addr/healthz" 2>/dev/null; then
      return 0
    fi
    [ "$SECONDS" -lt "$deadline" ] || return 1
    sleep 1
  done
}

# The same, just after a (re)start; shows the server's log if it does not come up.
came_up() {
  if wait_healthy 15; then return 0; fi
  echo "--- journalctl -u mcp-ssh"
  journalctl -u mcp-ssh -o cat --no-pager -n 15
  echo "---"
  return 1
}

# A variable as the service gets it: the env files win over Environment=.
service_env() { # name
  {
    systemctl show -p Environment --value mcp-ssh | tr ' ' '\n'
    systemctl show -p EnvironmentFiles --value mcp-ssh | sed 's/ (ignore_errors=.*//' \
      | xargs -rd '\n' grep -hs '' || true
  } | sed -nE "s/^[[:space:]\"']*$1=[\"']?([^\"']*[^\"'[:space:]])[\"']?[[:space:]]*\$/\\1/p" | tail -n1
}

# The real path of a file named in the service's settings, where a relative one
# starts from its working directory.
service_path() { # path
  local dir
  dir="$(systemctl show -p WorkingDirectory --value mcp-ssh)"
  dir="${dir#!}" # "!": the directory may be missing, and then it is /
  if [ "$dir" = '~' ]; then
    dir="$(getent passwd "$(systemctl show -p User --value mcp-ssh)" | cut -d: -f6)"
  fi
  (cd "${dir:-/}" 2>/dev/null || cd /; realpath -m "$1")
}

# Where the server keeps its database, resolved as the server does. The real path:
# SQLite keeps the write-ahead log beside that, not beside a symlink.
database() {
  local db conf
  db="$(service_env MCP_SSH_DB)"
  if [ -z "$db" ]; then
    conf="$(service_env MCP_SSH_CONFIG)"
    db="$(sed -nE "s/^[[:space:]]*[\"']?db_path[\"']?[[:space:]]*=[[:space:]]*[\"']([^\"']+).*/\\1/p" \
      "$(service_path "${conf:-$CONF}")" 2>/dev/null)" || true
  fi
  service_path "${db:-/var/lib/mcp-ssh/mcp-ssh.db}"
}

# Whether the operator has stopped and disabled the service: it is left that way.
parked() {
  if systemctl is-enabled -q mcp-ssh; then return 1; fi
  case "$(systemctl show -p ActiveState --value mcp-ssh)" in
    inactive | failed) ;;
    *) return 1 ;;
  esac
}

install_deb() { # <deb>
  apt-get install -q -y --allow-downgrades -o DPkg::Lock::Timeout=300 "$1" && systemctl daemon-reload
}

# The part of --upgrade that restarts the service. It runs as
# mcp-ssh-upgrade.service: the agent's shell lives in mcp-ssh.service's cgroup,
# where the restart would kill it before it could check the result.
apply_upgrade() { # <work dir> <deb> <new version> <previous version> <deb of the previous version, or "">
  # shellcheck disable=SC2064 # expand now: $1 is gone when the trap runs
  trap "rm -rf '$1'" EXIT
  if parked; then
    install_deb "$2" || die "could not install mcp-ssh $3"
    echo "mcp-ssh $3 is installed (was $4). The service was stopped and disabled, and stays so."
    return
  fi
  if ! install_deb "$2"; then
    # Its files may be in place already, and would run from the next restart on.
    [ -z "$5" ] || install_deb "$5" \
      || die "could not install mcp-ssh $3, nor put $4 back; the service was not restarted"
    die "could not install mcp-ssh $3; the service was not restarted"
  fi
  # A failed start is not the verdict yet: systemd keeps trying.
  systemctl restart mcp-ssh || true
  if came_up; then
    echo "mcp-ssh $3 is up (was $4)."
    return
  fi
  [ -n "$5" ] || die "mcp-ssh $3 (was $4) is installed but does not answer /healthz; its log is above." \
    "Fix that and run --upgrade again, or go back with --upgrade --version <release>"

  echo "mcp-ssh $3 did not come up; its log is above. Putting $4 back."
  install_deb "$5" || die "could not put mcp-ssh $4 back; $3 is installed and does not answer /healthz"
  systemctl restart mcp-ssh || true
  came_up || die "mcp-ssh $4 is installed again but does not answer /healthz either; its log is above"
  die "mcp-ssh $3 did not come up (its log is further up). mcp-ssh $4 is back and up."
}

# Replace the installed package ($INSTALLED) with $DEB, in $WORK.
upgrade() {
  local new="${DEB##*/mcp-ssh_}" wait=(--wait) failed=false pid db back="" since
  new="${new%_*}"
  # A restart ends every job, so not for nothing. A running binary that was
  # replaced on disk no longer reads as /usr/bin/mcp-ssh.
  pid="$(systemctl show -p MainPID --value mcp-ssh)"
  if [ "$new" = "$INSTALLED" ] && [ "$(readlink "/proc/$pid/exe")" = /usr/bin/mcp-ssh ] \
    && wait_healthy 0; then
    echo "mcp-ssh $new is already installed and up. Nothing to do."
    return
  fi
  # A release older than the database's schema refuses to start. Ask the new
  # binary now, before anything changes, and about a copy: releases up to 2.2.0
  # can delete a running server's write-ahead log when they close the database.
  db="$(database)"
  if [ -f "$db" ]; then
    dpkg-deb --fsys-tarfile "$DEB" | tar -xO ./usr/bin/mcp-ssh >"$WORK/mcp-ssh"
    chmod 700 "$WORK/mcp-ssh"
    cp "$db" "$WORK/probe.db"
    if [ -f "$db-wal" ]; then cp "$db-wal" "$WORK/probe.db-wal"; fi
    MCP_SSH_DB="$WORK/probe.db" "$WORK/mcp-ssh" sessions >"$WORK/probe" 2>&1 || true
    rm -f "$WORK"/probe.db*
  fi
  if grep -qsF 'newer than this binary supports' "$WORK/probe"; then
    die "mcp-ssh $new can't open the database: a later release changed its schema. Nothing" \
      "was touched. Restore the snapshot from before that change first (docs/deploy.md, Roll back)"
  fi
  # That check can miss an unusual database path, so a downgrade that does not
  # come up is undone. (An upgrade can't be: it may have changed the schema.) A
  # server that is down has nothing to lose, and may need the older release.
  if dpkg --compare-versions "$new" lt "$INSTALLED" && ! parked; then
    if ! back="$(fetch "${INSTALLED%-*}")"; then
      if wait_healthy 3; then
        die "no way back: if mcp-ssh $new did not come up, $INSTALLED could not be installed again" \
          "(why: above). Nothing was changed. To go on regardless, stop the service first"
      fi
      echo "==> mcp-ssh is down and $INSTALLED can't be fetched: going on without a way back" >&2
      back=""
    fi
  fi

  {
    echo 'set -euo pipefail'
    declare -f die wait_healthy came_up parked install_deb apply_upgrade
    # shellcheck disable=SC2016 # expanded by the unit's shell
    echo 'apply_upgrade "$@"'
  } >"$WORK/apply.sh"
  # Waiting is pointless from inside the service: the restart ends the wait.
  if grep -q '/mcp-ssh\.service' /proc/self/cgroup; then wait=(); fi
  since="@$(date +%s)"
  trap - EXIT # from here the unit removes $WORK
  systemd-run --unit=mcp-ssh-upgrade --collect --quiet "${wait[@]}" \
    --setenv=DEBIAN_FRONTEND=noninteractive \
    /bin/bash "$WORK/apply.sh" "$WORK" "$DEB" "$new" "$INSTALLED" "$back" || failed=true
  if "$failed"; then
    rm -rf "$WORK"
  elif [ "${#wait[@]}" -eq 0 ]; then
    cat <<EOF
==> Upgrading $INSTALLED → $new in mcp-ssh-upgrade.service. In a few seconds
    mcp-ssh restarts: this connection drops and every running job ends.
    Reconnect, then read the result:
      sudo journalctl -u mcp-ssh-upgrade -o cat -n 20
EOF
    return
  fi
  journalctl --sync
  journalctl -u mcp-ssh-upgrade -o cat --no-pager --since "$since"
  if "$failed"; then die "the upgrade to $new failed (log above)"; fi
}

# Download a release's .deb for this architecture into $WORK, verify it, and print
# its path. Every step has its own `|| die`: a caller's `||` turns `set -e` off.
fetch() { # <version, or "" for the latest>
  local json url sums name
  echo "==> Fetching ${1:-latest} release for $ARCH …" >&2
  json="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/${1:+tags/v}${1:-latest}")" \
    || die "could not get the ${1:-latest} release from GitHub"
  url="$(grep -oE "https://[^\"]*_${ARCH}\.deb" <<<"$json" | head -n1 || true)"
  [ -n "$url" ] || die "no .deb asset for $ARCH in the release"
  sums="$(grep -oE 'https://[^"]*/SHA256SUMS' <<<"$json" | head -n1 || true)"
  [ -n "$sums" ] || die "the release has no SHA256SUMS asset; refusing to install unverified"

  name="$(basename "$url")"
  echo "==> Downloading $name …" >&2
  curl -fSL --progress-bar "$url" -o "$WORK/$name" || die "could not download $name"
  curl -fsSL "$sums" -o "$WORK/SHA256SUMS" || die "could not download SHA256SUMS"
  echo "==> Verifying checksum …" >&2
  grep -E "  ${name//./\\.}\$" "$WORK/SHA256SUMS" >"$WORK/expected" \
    || die "$name is not listed in SHA256SUMS"
  (cd "$WORK" && sha256sum --quiet -c expected >&2) || die "checksum mismatch for $name"
  echo "$WORK/$name"
}

# What the chosen mode needs from the host, checked before anything changes.
if "$UPGRADE"; then
  INSTALLED="$(dpkg-query -W -f='${db:Status-Status} ${Version}' mcp-ssh 2>/dev/null)" || INSTALLED=""
  case "$INSTALLED" in
    "" | not-installed* | config-files*)
      die "mcp-ssh is not installed here; install it first (run this without --upgrade)" ;;
  esac
  INSTALLED="${INSTALLED#* }"
else
  { : >"$TTY"; } 2>/dev/null \
    || die "no terminal to ask for the login on; to upgrade unattended, pass --upgrade"
fi
[ -d /run/systemd/system ] || die "this needs systemd"
command -v ss >/dev/null || die "this needs 'ss': apt-get install iproute2"

echo "==> mcp-ssh installer"

# 1. Download the release .deb for this architecture and verify it.
ARCH="$(dpkg --print-architecture)"
case "$ARCH" in
  amd64|arm64) ;;
  *) die "unsupported architecture '$ARCH' (releases ship amd64 and arm64 only)" ;;
esac

# Not /tmp: from inside the service that is its PrivateTmp, which the upgrade
# unit can't see.
WORK="$(mktemp -d /var/cache/mcp-ssh-install.XXXXXX)"
trap 'rm -rf "$WORK"' EXIT
DEB="$(fetch "$VERSION")" || exit 1

if "$UPGRADE"; then
  upgrade
  exit
fi

# 2. Install (apt resolves the .deb's own dependencies).
echo "==> Installing the package …"
apt-get install -y "$DEB" >/dev/null 2>&1 || { dpkg -i "$DEB" || true; apt-get -fy install; }

# 3. Credentials.
echo "==> Set the MCP login (one username + password)"
USER_NAME="$(ask 'Username: ')"; [ -n "$USER_NAME" ] || die "username required"
while :; do
  PASS1="$(ask_secret 'Password: ')";        [ -n "$PASS1" ] || { echo "  password required" >"$TTY"; continue; }
  PASS2="$(ask_secret 'Confirm password: ')"
  [ "$PASS1" = "$PASS2" ] && break || echo "  passwords did not match — try again" >"$TTY"
done

# 4. Which OS user the agent's shell runs as (its ~/.bashrc/aliases/version
#    managers are what `bash` commands will see). Defaults to the dedicated,
#    low-privilege mcp-ssh service user; a broader account is an explicit opt-in.
DEFAULT_RUN_USER="mcp-ssh"
RUN_USER="$(ask "Run the service as which user? [$DEFAULT_RUN_USER]: ")"
RUN_USER="${RUN_USER:-$DEFAULT_RUN_USER}"
# Auto-provision only the dedicated service user; never silently create an
# arbitrary account the operator may have typed by mistake.
if ! id "$RUN_USER" >/dev/null 2>&1; then
  [ "$RUN_USER" = "mcp-ssh" ] || die "user '$RUN_USER' does not exist"
  echo "==> Creating dedicated service user '$RUN_USER' …"
  useradd --system --create-home --shell /bin/bash "$RUN_USER" \
    || die "could not create user '$RUN_USER'"
fi
RUN_GROUP="$(id -gn "$RUN_USER")"

# 5. Public hostname for the DNS-rebinding guard + OAuth issuer URL (optional;
#    loopback default). Validated: it is written into a systemd env file.
PUBLIC_HOST="$(ask 'Public hostname for TLS proxy (blank = localhost only): ')"
if [ -n "$PUBLIC_HOST" ] && ! [[ "$PUBLIC_HOST" =~ ^[A-Za-z0-9.-]+(:[0-9]+)?$ ]]; then
  die "invalid hostname '$PUBLIC_HOST' (expected host or host:port)"
fi

# 6. Write config (chmod 600, owned by the run-as user so the service reads it).
install -d -m 750 -o "$RUN_USER" -g "$RUN_GROUP" "$CONF_DIR"
umask 077
cat >"$CONF" <<EOF
user = "$(toml_escape "$USER_NAME")"
pass = "$(toml_escape "$PASS1")"
EOF
chown "$RUN_USER:$RUN_GROUP" "$CONF"
chmod 600 "$CONF"

if [ -n "$PUBLIC_HOST" ]; then
  cat >"$ENV_FILE" <<EOF
MCP_SSH_ALLOWED_HOSTS=localhost,127.0.0.1,$PUBLIC_HOST
MCP_SSH_PUBLIC_URL=https://$PUBLIC_HOST
EOF
else
  # Blank on a rerun must drop any prior allowlist, else a stale public host
  # keeps passing Host validation despite the "localhost only" choice.
  rm -f "$ENV_FILE"
fi

# 7. systemd drop-in: run as the chosen user instead of the packaged default.
install -d -m 755 "$OVERRIDE_DIR"
cat >"$OVERRIDE_DIR/override.conf" <<EOF
[Service]
User=$RUN_USER
Group=$RUN_GROUP
EOF

# 7b. Grant the run user passwordless sudo. By design the agent's `bash` tool is
#     full-power: it self-manages the host (installs updates, restarts itself,
#     manages services). The unit ships NoNewPrivileges=false so setuid sudo
#     works. This makes the auth-gated MCP shell root-capable — lock it down
#     (remove this file + set NoNewPrivileges=true) if that's not what you want.
SUDOERS="/etc/sudoers.d/mcp-ssh"
echo "==> Granting '$RUN_USER' passwordless sudo (agent self-management) …"
printf '%s ALL=(ALL) NOPASSWD:ALL\n' "$RUN_USER" >"$SUDOERS"
chmod 440 "$SUDOERS"
visudo -cf "$SUDOERS" >/dev/null || { rm -f "$SUDOERS"; die "invalid sudoers entry for '$RUN_USER'"; }

# 8. Start it. `restart`, not `enable --now`: a rerun must pick up new
#    credentials, hosts and the upgraded binary on an already-running service.
echo "==> Enabling + (re)starting the service …"
systemctl daemon-reload
systemctl enable mcp-ssh
# A failed start is reported by the check below.
systemctl restart mcp-ssh || true

# 9. Verify on loopback.
echo "==> Verifying …"
came_up || die "mcp-ssh is installed but does not answer /healthz; its log is above." \
  "Fix that, then: systemctl restart mcp-ssh"
echo "✅ mcp-ssh is up on 127.0.0.1:1337 (running as $RUN_USER)."

cat <<EOF

⚠️  The '$RUN_USER' shell has passwordless sudo — the agent can run anything as
    root. To lock it down: remove $SUDOERS, set NoNewPrivileges=true, restart.

Next steps:
  • Logs:    journalctl -u mcp-ssh -f
  • Status:  systemctl status mcp-ssh
  • Put TLS in front (Caddy/nginx) → https://your-host/mcp   (see docs/deploy.md)
  • In Claude, add the remote MCP server https://your-host/mcp and log in
    with the username/password you just set.
EOF
