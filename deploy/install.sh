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

# Use typed D-Bus properties and let systemd itself parse EnvironmentFile=.
snapshot_database() {
  env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin timeout -k 5s 90s \
    /usr/bin/python3 -I - "$WORK/probe.db" <<'PY'
import glob
import json
import os
from pathlib import Path
import pwd
import sqlite3
import stat
import subprocess
import sys

BUS = "org.freedesktop.systemd1"
KEYS = ("MCP_SSH_CONFIG", "MCP_SSH_DB")

def bus(path, interface, method, arg):
    return json.loads(subprocess.check_output([
        "busctl", "--system", "--json=short", "--timeout=5s", "call", BUS,
        path, interface, method, "s", arg
    ]))["data"][0]

unit = bus("/org/freedesktop/systemd1", BUS + ".Manager", "LoadUnit", "mcp-ssh.service")

def properties(interface):
    return {key: value["data"] for key, value in bus(
        unit, "org.freedesktop.DBus.Properties", "GetAll", BUS + "." + interface
    ).items()}

def service_state():
    p, u = properties("Service"), properties("Unit")
    pid, state = p["MainPID"], u["ActiveState"]
    if (u["LoadState"] != "loaded" or u["NeedDaemonReload"] or u["Job"][0]
            or u.get("JoinsNamespaceOf")
            or not ((state == "active" and pid > 1)
                    or (state in ("inactive", "failed") and pid == 0))):
        raise ValueError("unsupported or unstable service state")
    return p, (pid, state, u["InvocationID"])

def relevant(item):
    return item.partition("=")[0] in KEYS

def resolver_command(p):
    # Do not approximate mounts or commands that could change the database at startup.
    unsupported = (
        "RootDirectory", "RootImage", "RootEphemeral", "BindPaths", "BindReadOnlyPaths",
        "MountImages", "ExtensionImages", "ExtensionDirectories", "TemporaryFileSystem",
        "InaccessiblePaths", "DynamicUser", "PrivateUsers", "PAMName", "ExecCondition",
        "ExecStartPre", "ExecStartPost", "OpenFile", "SELinuxContext", "AppArmorProfile",
        "SmackProcessLabel", "PrivateDevices",
    )
    starts = p["ExecStart"]
    if (any(p.get(key) for key in unsupported)
            or p["ProtectHome"] not in ("no", "", "read-only")
            or any(entry[2] for entry in p.get("ExecStartEx", []))
            or len(starts) != 1 or starts[0][:2] != ["/usr/bin/mcp-ssh", ["/usr/bin/mcp-ssh", "serve"]]):
        raise ValueError("unsupported service settings")
    user = p["User"]
    account = pwd.getpwuid(int(user)) if user.isdecimal() else pwd.getpwnam(user)
    if account.pw_uid == 0:
        raise ValueError("the resolver needs an unprivileged service user")
    command = ["systemd-run", "--quiet", "--wait", "--pipe", "--collect",
               "--service-type=exec", "-p", "RuntimeMaxSec=15s", "-p", "TimeoutStartSec=15s",
               "-p", "NoNewPrivileges=yes", "-p", "User=" + user,
               "-p", "WorkingDirectory=" + (p["WorkingDirectory"] or "/"),
               "-p", "UnsetEnvironment=LD_PRELOAD LD_LIBRARY_PATH LD_AUDIT"]
    if p["Group"]:
        command += ["-p", "Group=" + p["Group"]]
    if p["SupplementaryGroups"]:
        command += ["-p", "SupplementaryGroups=" + " ".join(p["SupplementaryGroups"])]
    command += ["--setenv=" + value for value in p["Environment"] if relevant(value)]
    passed = [key for key in p["PassEnvironment"] if key in KEYS]
    if passed:
        command += ["-p", "PassEnvironment=" + " ".join(passed)]
    for path, optional in p["EnvironmentFiles"]:
        command += ["-p", "EnvironmentFile=" + ("-" if optional else "") + path]
    return command + ["/usr/bin/python3", "-I", "-"]

RESOLVE = """
import json
import os
import stat
try:
    import tomllib
except ModuleNotFoundError:
    import tomli as tomllib

def path_for(raw):
    absolute = os.path.join(os.getcwd(), raw)
    path = os.path.realpath(absolute)
    for name in (os.path.normpath(absolute), path):
        if name in ('/tmp', '/var/tmp') or name.startswith(('/tmp/', '/var/tmp/')):
            raise ValueError('private temporary paths are not supported')
    return path

for entry in unset:
    key, sep, value = entry.partition('=')
    if not sep or os.environ.get(key) == value:
        os.environ.pop(key, None)

# Like Config::load, check the config even when an env override wins.
path_for(os.getcwd())
config = os.environ.get('MCP_SSH_CONFIG', '/etc/mcp-ssh/config.toml')
path_for(config)
try:
    fd = os.open(config, os.O_RDONLY | os.O_NONBLOCK)
except FileNotFoundError:
    settings = {}
else:
    with os.fdopen(fd, 'rb') as file:
        if not stat.S_ISREG(os.fstat(file.fileno()).st_mode):
            raise ValueError('configuration is not a regular file')
        settings = tomllib.load(file)

configured = settings.get('db_path', '/var/lib/mcp-ssh/mcp-ssh.db')
raw = os.environ.get('MCP_SSH_DB', configured)
if not isinstance(configured, str) or not raw or raw.startswith('file:'):
    raise ValueError('not a database filesystem path')
path = path_for(raw)
info = os.stat(raw)
if not stat.S_ISREG(info.st_mode) or not os.path.samestat(info, os.stat(path)):
    raise ValueError('database is not an existing regular file')
print(json.dumps([path, info.st_dev, info.st_ino]))
"""

def check_identity(path, identity, pid):
    def matches(name):
        info = os.stat(name)
        return stat.S_ISREG(info.st_mode) and (info.st_dev, info.st_ino) == identity

    if not matches(path):
        raise ValueError("database path changed")
    if pid:
        for fd in glob.glob(f"/proc/{pid}/fd/*"):
            try:
                # Inode alone is not enough: a hard link can have a different WAL.
                if os.readlink(fd) == path and matches(fd):
                    return
            except FileNotFoundError:
                continue
        raise ValueError("configured database is not open in the running service")

p, state = service_state()
unset = [entry for entry in p["UnsetEnvironment"] if relevant(entry)]
path, dev, ino = json.loads(subprocess.check_output(
    resolver_command(p), input=f"unset = {unset!r}\n{RESOLVE}", text=True, timeout=40
))
check_identity(path, (dev, ino), state[0])
# A read transaction includes committed WAL frames. immutable=1 could miss them.
with sqlite3.connect(Path(path).as_uri() + "?mode=ro", uri=True, timeout=5) as database:
    database.execute("VACUUM INTO ?", (sys.argv[1],))
check_identity(path, (dev, ino), state[0])
after, after_state = service_state()
settings = ("WorkingDirectory", "Environment", "EnvironmentFiles", "PassEnvironment",
            "UnsetEnvironment")
if after_state != state or any(after[key] != p[key] for key in settings):
    raise ValueError("service changed during snapshot")
PY
}

# 0: proven compatible, 2: proven newer schema, anything else: inconclusive.
probe_schema() {
  local status
  snapshot_database || return 1
  dpkg-deb --fsys-tarfile "$DEB" | tar -xO ./usr/bin/mcp-ssh >"$WORK/mcp-ssh" || return 1
  chmod 700 "$WORK/mcp-ssh" || return 1
  : >"$WORK/empty.toml" || return 1
  if timeout -k 5s 30s env -i PATH=/usr/bin:/bin MCP_SSH_DB="$WORK/probe.db" \
    MCP_SSH_CONFIG="$WORK/empty.toml" "$WORK/mcp-ssh" sessions >"$WORK/probe" 2>&1; then
    return 0
  else
    status=$?
  fi
  [ "$status" -eq 1 ] || return 1
  grep -qE '^Error: database schema v[0-9]+ is newer than this binary supports \(v[0-9]+\)' \
    "$WORK/probe" && return 2
  return 1
}

# The part of --upgrade that restarts the service. It runs as
# mcp-ssh-upgrade.service: the agent's shell lives in mcp-ssh.service's cgroup,
# where the restart would kill it before it could check the result.
apply_upgrade() { # <work dir> <deb> <new version> <previous version>
  local restart=true
  # shellcheck disable=SC2064 # expand now: $1 is gone when the trap runs
  trap "rm -rf '$1'" EXIT
  if ! systemctl is-enabled -q mcp-ssh; then
    case "$(systemctl show -p ActiveState --value mcp-ssh)" in
      inactive | failed) restart=false ;;
    esac
  fi
  apt-get install -q -y --allow-downgrades -o DPkg::Lock::Timeout=300 "$2" \
    || die "could not install mcp-ssh $3; the service was not restarted"
  systemctl daemon-reload
  if ! "$restart"; then
    echo "mcp-ssh $3 is installed (was $4). The service was stopped and disabled, and stays so."
    return
  fi
  # A failed start is not the verdict yet: systemd keeps trying.
  systemctl restart mcp-ssh || true
  came_up || die "mcp-ssh $3 (was $4) is installed but does not answer /healthz; its log is above." \
    "Fix that and run --upgrade again, or go back with --upgrade --version <release>"
  echo "mcp-ssh $3 is up (was $4)."
}

# Replace the installed package ($INSTALLED) with $DEB, in $WORK.
upgrade() {
  local new wait=(--wait) failed=false pid since downgrade=false comparison schema=0
  new="$(dpkg-deb -f "$DEB" Version)" || die "cannot read the candidate package version"
  [ -n "$new" ] && dpkg --validate-version "$new" && dpkg --validate-version "$INSTALLED" \
    || die "cannot determine whether the package replacement is a downgrade"
  if dpkg --compare-versions "$new" lt "$INSTALLED"; then
    downgrade=true
  else
    comparison=$?
    [ "$comparison" -eq 1 ] || die "cannot compare package versions"
  fi
  # A restart ends every job, so not for nothing. A running binary that was
  # replaced on disk no longer reads as /usr/bin/mcp-ssh.
  pid="$(systemctl show -p MainPID --value mcp-ssh)"
  if [ "$new" = "$INSTALLED" ] && [ "$(readlink "/proc/$pid/exe")" = /usr/bin/mcp-ssh ] \
    && wait_healthy 0; then
    echo "mcp-ssh $new is already installed and up. Nothing to do."
    return
  fi
  # Keep the early newer-schema refusal for upgrades, without requiring a
  # successful probe: sessions does not migrate a database, unlike serve.
  probe_schema >"$WORK/preflight.log" 2>&1 || schema=$?
  rm -f "$WORK"/{probe.db,probe.db-wal,probe.db-shm,probe.db-journal,probe,preflight.log,empty.toml,mcp-ssh}
  if [ "$schema" -eq 2 ]; then
    die "mcp-ssh $new can't open the database: a later release changed its schema. Nothing" \
      "was touched. Restore the snapshot from before that change first (docs/deploy.md, Roll back)"
  fi
  if "$downgrade" && [ "$schema" -ne 0 ]; then
    die "cannot establish database compatibility for rollback to mcp-ssh $new. The package and" \
      "service are unchanged. Check the service's database settings and preflight prerequisites" \
      "(docs/deploy.md, Roll back)."
  fi

  {
    echo 'set -euo pipefail'
    declare -f die wait_healthy came_up apply_upgrade
    # shellcheck disable=SC2016 # expanded by the unit's shell
    echo 'apply_upgrade "$@"'
  } >"$WORK/apply.sh"
  # Waiting is pointless from inside the service: the restart ends the wait.
  if grep -q '/mcp-ssh\.service' /proc/self/cgroup; then wait=(); fi
  since="@$(date +%s)"
  trap - EXIT # from here the unit removes $WORK
  systemd-run --unit=mcp-ssh-upgrade --collect --quiet "${wait[@]}" \
    --setenv=DEBIAN_FRONTEND=noninteractive \
    /bin/bash "$WORK/apply.sh" "$WORK" "$DEB" "$new" "$INSTALLED" || failed=true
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
echo "==> Fetching ${VERSION:-latest} release for $ARCH …"
API="https://api.github.com/repos/$REPO/releases/${VERSION:+tags/v}${VERSION:-latest}"
RELEASE_JSON="$(curl -fsSL "$API")" || die "could not get the ${VERSION:-latest} release from GitHub"
URL="$(grep -oE "https://[^\"]*_${ARCH}\.deb" <<<"$RELEASE_JSON" | head -n1 || true)"
[ -n "$URL" ] || die "no .deb asset for $ARCH in the release"
SUMS_URL="$(grep -oE 'https://[^"]*/SHA256SUMS' <<<"$RELEASE_JSON" | head -n1 || true)"
[ -n "$SUMS_URL" ] || die "the release has no SHA256SUMS asset; refusing to install unverified"

# Not /tmp: from inside the service that is its PrivateTmp, which the upgrade
# unit can't see.
WORK="$(mktemp -d /var/cache/mcp-ssh-install.XXXXXX)"
trap 'rm -rf "$WORK"' EXIT
DEB_NAME="$(basename "$URL")"
DEB="$WORK/$DEB_NAME"
echo "==> Downloading $DEB_NAME …"
curl -fSL --progress-bar "$URL" -o "$DEB"
curl -fsSL "$SUMS_URL" -o "$WORK/SHA256SUMS"
echo "==> Verifying checksum …"
grep -E "  ${DEB_NAME//./\\.}\$" "$WORK/SHA256SUMS" >"$WORK/expected" \
  || die "$DEB_NAME is not listed in SHA256SUMS"
(cd "$WORK" && sha256sum --quiet -c expected) || die "checksum mismatch for $DEB_NAME"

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
