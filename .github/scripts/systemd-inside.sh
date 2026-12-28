#!/usr/bin/env bash
# The checks behind systemd.sh, run as root in its container (it changes
# /etc/hosts, the CA store and the installed package: never run it on a real
# host). deploy/install.sh runs unmodified: github.com is a local HTTPS server
# offering the built .deb as release 9.0.0, next to the real latest release.
set -euo pipefail
[ -f /.dockerenv ] || { echo "systemd-inside: only inside the systemd.sh container" >&2; exit 1; }

REPO=developerz-ai/mcp-ssh
INSTALL_URL="https://raw.githubusercontent.com/$REPO/main/deploy/install.sh"
ARCH="$(dpkg --print-architecture)"
BASE=http://127.0.0.1:1337
STATE=/var/lib/mcp-ssh
# The newest release with an older database schema (v5): rolling back to it needs
# the snapshot the upgrade took.
OLDEST=2.0.0
export MCP_SSH_USER=smoke MCP_SSH_PASS=smoke-pass
cd /root # not /, where a relative path in the service's settings starts

step() { echo "systemd: $*"; }
fail() {
  echo "systemd: FAILED: $*" >&2
  journalctl --no-pager -o cat -n 60 -u mcp-ssh -u mcp-ssh-upgrade >&2
  exit 1
}

# --- the package and the service ---

version() { dpkg-query -W -f='${db:Status-Status} ${Version}' mcp-ssh; }
prop() { systemctl show -p "$1" --value mcp-ssh; }

healthy() { # seconds
  curl -fsS --retry "$1" --retry-connrefused --retry-delay 1 "$BASE/healthz" 2>/dev/null | grep -qx ok
}

# Everything an operator owns, with modes and owners: an upgrade changes none.
settings() {
  find /etc/mcp-ssh /etc/systemd/system/mcp-ssh.service.d /etc/sudoers.d \
    -printf '%p %m %u:%g ' \( -type f -exec sha256sum {} \; -o -printf '\n' \) | sort
}

expect_running() { # version, path of its binary
  [ "$(version)" = "installed $1" ] || fail "expected $1, have $(version)"
  healthy 10 || fail "$1 does not answer /healthz"
  cmp -s "/proc/$(prop MainPID)/exe" "$2" || fail "the running binary is not the one from $1"
}

expect_settings_kept() {
  [ "$(settings)" = "$settings_before" ] \
    || fail "settings changed: $(diff <(echo "$settings_before") <(settings))"
}

login() { TOKEN="$(MCP_SSH_URL="$BASE" /src/bin/mcp-token)" || fail "could not log in"; }

expect_login_kept() {
  # shellcheck disable=SC2016 # the server's shell does the arithmetic
  agent_bash check 'echo kept-$((40+2))' | grep -q kept-42 || fail "the login from before was lost"
}

apply_log_count() {
  journalctl --sync
  journalctl -u mcp-ssh-upgrade --no-pager -o json | wc -l
}

expect_refusal() { # words the installer must say, installer arguments...
  local words=$1 before out applies
  before="$(version 2>/dev/null) $(prop MainPID)" || true
  applies="$(apply_log_count)"
  shift
  if out="$(installer "$@" 2>&1)"; then fail "installer $* succeeded: $out"; fi
  [ "$(apply_log_count)" = "$applies" ] || fail "installer $* started the apply unit"
  grep -qF "$words" <<<"$out" || fail "installer $* said: $out"
  [ "$(version 2>/dev/null) $(prop MainPID)" = "$before" ] || fail "installer $* changed something"
}

# The restore steps exactly as docs/deploy.md has them, for this test's database.
restore_steps() {
  sed -n "/^sudo bash .*'EOF'\$/,/^EOF\$/p" /src/docs/deploy.md \
    | sed "s|^export MCP_SSH_DB=.*|export MCP_SSH_DB=$STATE/moved.db|"
}

installer() { curl -fsSL "$INSTALL_URL" | bash -s -- "$@"; }

# Types each answer once its prompt shows: apt eats whatever is typed ahead.
interactive_install() { # installer arguments...
  : >/tmp/install.log
  {
    answer 'Username: ' "$MCP_SSH_USER"
    answer 'Password: ' "$MCP_SSH_PASS"
    answer 'Confirm password: ' "$MCP_SSH_PASS"
    answer 'as which user?' ''
    answer 'Public hostname' ssh.example.com
  } | script -qefc "bash /src/deploy/install.sh $*" /tmp/install.log >/dev/null
}

answer() { # prompt, answer
  for _ in $(seq 300); do
    if grep -qF "$1" /tmp/install.log; then echo "$2"; return; fi
    sleep 0.2
  done
}

# --- MCP ---

mcp() {
  curl -fsS -X POST "$BASE/mcp" -H "Authorization: Bearer $TOKEN" \
    -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' "$@"
}

agent_bash() { # title, command
  local sid
  sid="$(mcp -D - -o /dev/null \
    -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"systemd","version":"0"}}}' \
    | tr -d '\r' | sed -n 's/^mcp-session-id: *//Ip')"
  mcp -H "mcp-session-id: $sid" -o /dev/null -d '{"jsonrpc":"2.0","method":"notifications/initialized"}'
  jq -cn --arg title "$1" --arg cmd "$2" \
    '{jsonrpc:"2.0",id:2,method:"tools/call",params:{name:"bash",arguments:{$title,$cmd,timeout:60}}}' \
    | mcp -H "mcp-session-id: $sid" -d @-
}

# --- a local github.com ---

add_release() { # tag, .deb
  local dir="/srv/www/$REPO/releases/download/$1" name
  name="$(basename "$2")"
  mkdir -p "$dir" "/srv/www/repos/$REPO/releases/tags"
  cp "$2" "$dir/"
  [ -f "$dir/SHA256SUMS" ] || (cd "$dir" && sha256sum "$name" >SHA256SUMS)
  printf '{"assets":[{"browser_download_url":"https://github.com/%s"},{"browser_download_url":"https://github.com/%s"}]}\n' \
    "$REPO/releases/download/$1/$name" "$REPO/releases/download/$1/SHA256SUMS" \
    >"/srv/www/repos/$REPO/releases/tags/$1"
}

repack() { # version: /tmp/pkg as a .deb of that version, its path on stdout
  sed -i "s/^Version: .*/Version: $1-1/" /tmp/pkg/DEBIAN/control
  dpkg-deb --root-owner-group -b /tmp/pkg "/tmp/mcp-ssh_$1-1_$ARCH.deb" >/dev/null
  echo "/tmp/mcp-ssh_$1-1_$ARCH.deb"
}

for _ in $(seq 30); do
  systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded' && break
  sleep 1
done

step "fetching the published releases"
latest="$(curl -fsS -o /dev/null -w '%{redirect_url}' "https://github.com/$REPO/releases/latest")"
latest="${latest##*/v}"
for v in "$OLDEST" "$latest"; do
  mkdir -p "/srv/www/$REPO/releases/download/v$v"
  curl -fsSL -o "/srv/www/$REPO/releases/download/v$v/SHA256SUMS" \
    "https://github.com/$REPO/releases/download/v$v/SHA256SUMS"
  curl -fsSL -o "/tmp/mcp-ssh_$v-1_$ARCH.deb" \
    "https://github.com/$REPO/releases/download/v$v/mcp-ssh_$v-1_$ARCH.deb"
  add_release "v$v" "/tmp/mcp-ssh_$v-1_$ARCH.deb"
  dpkg-deb -x "/tmp/mcp-ssh_$v-1_$ARCH.deb" "/tmp/$v"
done

dpkg-deb -R /src/new.deb /tmp/pkg
cp /tmp/pkg/usr/bin/mcp-ssh /tmp/new-binary
add_release v9.0.0 "$(repack 9.0.0)"
cp "/srv/www/repos/$REPO/releases/tags/v9.0.0" "/srv/www/repos/$REPO/releases/latest"
add_release v9.0.1 "$(repack 9.0.1)"
echo tampered >>"/srv/www/$REPO/releases/download/v9.0.1/mcp-ssh_9.0.1-1_$ARCH.deb"
mkdir -p "/srv/www/$REPO/main/deploy"
cp /src/deploy/install.sh "/srv/www/$REPO/main/deploy/"

openssl req -x509 -newkey rsa:2048 -nodes -days 2 -keyout /srv/key.pem \
  -out /usr/local/share/ca-certificates/local-github.crt -subj /CN=github.com \
  -addext 'subjectAltName=DNS:github.com,DNS:api.github.com,DNS:raw.githubusercontent.com' 2>/dev/null
update-ca-certificates >/dev/null 2>&1
echo '127.0.0.1 github.com api.github.com raw.githubusercontent.com' >>/etc/hosts
systemd-run -q --unit=local-github -p WorkingDirectory=/srv/www openssl s_server -quiet -WWW \
  -accept 443 -key /srv/key.pem -cert /usr/local/share/ca-certificates/local-github.crt
curl -fs --retry 10 --retry-connrefused --retry-delay 1 -o /dev/null "$INSTALL_URL"

step "--upgrade refuses a host without mcp-ssh"
expect_refusal "not installed here" --upgrade

step "fresh install of the built .deb, answering the installer's prompts"
interactive_install || fail "install: $(cat /tmp/install.log)"
grep -q 'mcp-ssh is up' /tmp/install.log || fail "the installer did not report the service up"
expect_running 9.0.0-1 /tmp/new-binary
[ "$(prop Type) $(prop User) $(prop NRestarts)" = "notify mcp-ssh 0" ] || fail "unit: $(systemctl show mcp-ssh)"
/src/.github/scripts/smoke.sh "$BASE"

step "the watchdog: pings keep the server up, a hung server is restarted"
mkdir -p /run/systemd/system/mcp-ssh.service.d
printf '[Service]\nWatchdogSec=4\nRestartSec=1\n' >/run/systemd/system/mcp-ssh.service.d/fast.conf
systemctl daemon-reload
systemctl restart mcp-ssh
pid="$(prop MainPID)"
sleep 10
[ "$(prop MainPID)" = "$pid" ] || fail "restarted although it pings"
kill -STOP "$pid"
for _ in $(seq 20); do [ "$(prop NRestarts)" = 0 ] || break; sleep 1; done
{ [ "$(prop NRestarts)" = 1 ] && healthy 10; } || fail "a hung server was not restarted"

step "a SIGTERM from a job does not take the server away"
kill -TERM "$(prop MainPID)"
for _ in $(seq 20); do [ "$(prop NRestarts)" = 1 ] || break; sleep 1; done
{ [ "$(prop NRestarts)" = 2 ] && healthy 10; } || fail "a terminated server stayed down"

step "an install fails, with the reason, when another server answers on its port"
systemctl disable -q --now mcp-ssh
apt-get purge -qq mcp-ssh >/dev/null
rm -rf /etc/mcp-ssh "$STATE" /{etc,run}/systemd/system/mcp-ssh.service.d
systemctl daemon-reload
systemd-run -q --unit=squatter --setenv=MCP_SSH_USER=x --setenv=MCP_SSH_PASS=x \
  --setenv=MCP_SSH_DB=/tmp/squatter.db --setenv=MCP_SSH_JOB_DIR=/tmp/squatter \
  "/tmp/$latest/usr/bin/mcp-ssh" serve
healthy 10 || fail "the other server does not answer"
if interactive_install --version "$OLDEST"; then fail "reported another server as ours: $(cat /tmp/install.log)"; fi
grep -q 'does not answer /healthz' /tmp/install.log || fail "install: $(cat /tmp/install.log)"
grep -q 'Address already in use' /tmp/install.log || fail "the installer hid the reason: $(cat /tmp/install.log)"
systemctl stop squatter

step "installing the published $OLDEST and customising it"
interactive_install --version "$OLDEST" || fail "install: $(cat /tmp/install.log)"
echo 'MCP_SSH_PORT=1400' >>/etc/mcp-ssh/mcp-ssh.env
printf '[Service]\nEnvironment=RUST_LOG=info\n' >/etc/systemd/system/mcp-ssh.service.d/20-operator.conf
systemctl daemon-reload
systemctl restart mcp-ssh
BASE=http://127.0.0.1:1400
expect_running "$OLDEST-1" "/tmp/$OLDEST/usr/bin/mcp-ssh"
login
settings_before="$(settings)"

step "a download that does not match SHA256SUMS is refused"
expect_refusal "checksum mismatch" --upgrade --version 9.0.1

step "an upgrade that does not come up fails and shows why: no room for the snapshot"
mkdir "$STATE/mcp-ssh.db.v5.bak" # stands in for a full disk
if out="$(installer --upgrade 2>&1)"; then fail "reported a dead server as upgraded: $out"; fi
grep -qF 'does not answer /healthz' <<<"$out" || fail "installer said: $out"
grep -qF 'no snapshot of it could be written' <<<"$out" || fail "installer hid the reason: $out"

step "the same upgrade again, once there is room"
rmdir "$STATE/mcp-ssh.db.v5.bak"
# systemd keeps retrying the start, so it may bring the server up before the installer
# looks, which then has nothing to do. Either way the new version runs.
out="$(installer --upgrade 2>&1)" || fail "upgrade: $out"
expect_running 9.0.0-1 /tmp/new-binary
expect_settings_kept
expect_login_kept

step "--upgrade with nothing new does not restart the server"
pid="$(prop MainPID)"
installer --upgrade | grep -q 'Nothing to do' || fail "re-ran an upgrade to the same version"
[ "$(prop MainPID)" = "$pid" ] || fail "restarted for nothing"

step "rolling back to $OLDEST: refused until its database is restored"
expect_refusal "can't open the database" --upgrade --version "$OLDEST"
systemctl stop mcp-ssh
expect_refusal "can't open the database" --upgrade --version "$OLDEST"
# The same with the database elsewhere, named in each place the server looks.
mv "$STATE/mcp-ssh.db" "$STATE/moved.db"
dropin=/run/systemd/system/mcp-ssh.service.d/db.conf
mkdir -p "${dropin%/*}"
fixtures=/etc/mcp-ssh/rollback-fixtures
install -d -o mcp-ssh -g mcp-ssh "$fixtures"
printf "db_path = '%s'\n" "$STATE/moved.db" >"$fixtures/moved.toml"
printf '"db_path" = "%s"\n' "$STATE/moved.db" >"$fixtures/quoted.toml"
printf 'MCP_SSH_DB=/nowhere\n' >"$fixtures/first.env"
printf '# Final assignment wins\nMCP_SSH_DB="%s"\n' "$STATE/moved.db" >"$fixtures/moved.env"
for setting in "Environment=MCP_SSH_CONFIG=$fixtures/moved.toml" \
  "Environment=MCP_SSH_CONFIG=$fixtures/quoted.toml" \
  "Environment=MCP_SSH_DB=/nowhere\nEnvironmentFile=$fixtures/first.env\nEnvironmentFile=-$fixtures/absent.env\nEnvironmentFile=$fixtures/moved.env" \
  "Environment=MCP_SSH_DB=${STATE#/}/moved.db" \
  "WorkingDirectory=$STATE\nEnvironment=MCP_SSH_DB=moved.db" \
  "Environment=MCP_SSH_DB=$STATE/moved.db"; do
  printf '[Service]\n%b\n' "$setting" >"$dropin"
  systemctl daemon-reload
  expect_refusal "can't open the database" --upgrade --version "$OLDEST"
done

step "quoted paths select the actual running database"
for spelling in apostrophe escape environment; do
  case "$spelling" in
    apostrophe)
      custom="$STATE/operator's.db"
      printf 'db_path = "%s"\n' "$custom" >"$fixtures/custom.toml"
      ;;
    escape)
      custom="$STATE/escaped space.db"
      printf 'db_path = "%s/escaped\\u0020space.db"\n' "$STATE" >"$fixtures/custom.toml"
      ;;
    environment) custom="$STATE/environment space.db" ;;
  esac
  if [ "$spelling" = environment ]; then
    printf '[Service]\nEnvironment="MCP_SSH_DB=%s"\n' "$custom" >"$dropin"
  else
    install -m 600 -o mcp-ssh -g mcp-ssh /etc/mcp-ssh/config.toml "$fixtures/auth.toml"
    printf '\n' >>"$fixtures/auth.toml"
    cat "$fixtures/custom.toml" >>"$fixtures/auth.toml"
    printf '[Service]\nEnvironment=MCP_SSH_CONFIG=%s/auth.toml\n' "$fixtures" >"$dropin"
  fi
  mv "$STATE/moved.db" "$custom"
  systemctl daemon-reload
  systemctl start mcp-ssh
  healthy 10 || fail "$spelling fixture did not start"
  expect_refusal "can't open the database" --upgrade --version "$OLDEST"
  if [ "$spelling" = environment ]; then
    # A compatible file named by reloaded settings is not the live database.
    cp -p "$STATE/mcp-ssh.db.v5.bak" "$STATE/stale.db"
    printf '[Service]\nEnvironment=MCP_SSH_DB=%s/stale.db\n' "$STATE" >"$dropin"
    systemctl daemon-reload
    expect_refusal 'cannot establish database compatibility' --upgrade --version "$OLDEST"
    rm "$STATE/stale.db"
  fi
  systemctl stop mcp-ssh
  mv "$custom" "$STATE/moved.db"
done

step "missing database, corrupt snapshot source and unexpected probe failure are inconclusive"
rm -r "$fixtures"
printf '[Service]\nEnvironment=MCP_SSH_DB=%s/unproven.db\n' "$STATE" >"$dropin"
systemctl daemon-reload
expect_refusal 'cannot establish database compatibility' --upgrade --version "$OLDEST"
printf 'not SQLite\n' >"$STATE/unproven.db"
expect_refusal 'cannot establish database compatibility' --upgrade --version "$OLDEST"
rm "$STATE/unproven.db"
# A valid SQLite database with an older schema makes sessions fail without the newer-schema verdict.
runuser -u mcp-ssh -- python3 -I -c 'import sqlite3, sys; sqlite3.connect(sys.argv[1]).execute("CREATE TABLE fixture (id)")' "$STATE/unproven.db"
expect_refusal 'cannot establish database compatibility' --upgrade --version "$OLDEST"
rm "$STATE/unproven.db"

step "a schema change only in the WAL blocks rollback without changing the live WAL"
cp -p "$STATE/mcp-ssh.db.v5.bak" "$STATE/wal-only.db"
printf '[Service]\nEnvironment=MCP_SSH_DB=%s/wal-only.db\n' "$STATE" >"$dropin"
systemctl daemon-reload
coproc WAL_WRITER { runuser -u mcp-ssh -- python3 -I -c '
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    db.execute("PRAGMA journal_mode=WAL")
    db.execute("PRAGMA wal_autocheckpoint=0")
    db.execute("PRAGMA user_version=999")
    print("ready", flush=True)
    sys.stdin.readline()
' "$STATE/wal-only.db"; }
writer=$WAL_WRITER_PID
read -r -t 10 ready <&"${WAL_WRITER[0]}" && [ "$ready" = ready ] || fail 'WAL writer not ready'
# The main SQLite header still carries the compatible schema number (big-endian at byte 60).
python3 -I -c 'import sys; f = open(sys.argv[1], "rb"); f.seek(60); assert int.from_bytes(f.read(4), "big") == 5' "$STATE/wal-only.db"
wal_before="$(sha256sum "$STATE/wal-only.db"{,-wal})"
expect_refusal "can't open the database" --upgrade --version "$OLDEST"
[ "$(sha256sum "$STATE/wal-only.db"{,-wal})" = "$wal_before" ] || fail 'the source database or WAL changed'
printf '\n' >&"${WAL_WRITER[1]}"
wait "$writer"
rm -f "$STATE/wal-only.db"{,-wal,-shm}

printf '[Service]\nEnvironment=MCP_SSH_DB=%s/moved.db\n' "$STATE" >"$dropin"
systemctl daemon-reload

step "the restore steps of docs/deploy.md stop at a copy that is not there"
systemctl start mcp-ssh # still with its database elsewhere
pid="$(prop MainPID)"
if out="$(bash <<<"$(restore_steps)" 2>&1)"; then fail "went on: $out"; fi
grep -q 'No such file' <<<"$out" || fail "restore said: $out"
[ "$(prop MainPID) $(prop UnitFileState)" = "$pid enabled" ] || fail "stopped the server without a copy"
[ -f "$STATE/moved.db-wal" ] || fail "removed the live WAL"

step "rolling back to $OLDEST with those steps: no login from the snapshot survives"
steps="$(restore_steps | sed "s|^copy=.*|copy=$STATE/mcp-ssh.db.v5.bak|; s|^# curl |curl |; s|X\.Y\.Z|$OLDEST|")"
out="$(bash <<<"$steps" 2>&1)" || fail "restore: $out"
[[ "$out" == *"stopped and disabled"*"revoked "[1-9]* ]] \
  || fail "the logins were not ended between the install and the start: $out"
[ ! -e "$STATE/mcp-ssh.db" ] || fail "touched the default path"
[ -z "$(find "$STATE" ! -user mcp-ssh)" ] || fail "left files the server can't write: $(ls -la "$STATE")"
expect_running "$OLDEST-1" "/tmp/$OLDEST/usr/bin/mcp-ssh"
[ "$(prop Type) $(prop WatchdogUSec)" = "simple 0" ] || fail "the rollback kept the new unit"
expect_settings_kept
[ "$(mcp -o /dev/null -w '%{http_code}' -d '{}' 2>/dev/null || true)" = 401 ] || fail "a login from the snapshot still works"
login

step "upgrading to the latest release, $latest"
installer --upgrade --version "$latest" | grep -qF "mcp-ssh $latest-1 is up" || fail "upgrade"

step "upgrading from inside, through the bash tool"
out="$(agent_bash upgrade "curl -fsSL $INSTALL_URL | sudo bash -s -- --upgrade")"
grep -q 'mcp-ssh-upgrade.service' <<<"$out" || fail "the agent was told: $out"
reported() { journalctl -u mcp-ssh-upgrade -o cat | grep -qF "mcp-ssh 9.0.0-1 is up (was $latest-1)"; }
for _ in $(seq 90); do
  if reported; then break; fi
  sleep 1
done
reported || fail "mcp-ssh-upgrade.service never reported the new version up"
expect_running 9.0.0-1 /tmp/new-binary
expect_settings_kept
expect_login_kept
jobs="$(MCP_SSH_DB="$STATE/moved.db" mcp-ssh jobs --all)"
grep -qE '^upgrade-[0-9-]+ +exited +0 ' <<<"$jobs" \
  || fail "the job that ran the upgrade is not on record as done: $jobs"

step "a stopped and disabled service stays so"
systemctl disable -q --now mcp-ssh
installer --upgrade --version "$latest" | grep -q 'stopped and disabled' || fail "upgrade of a stopped service"
[ "$(version)" = "installed $latest-1" ] || fail "not replaced: $(version)"
[ "$(prop ActiveState) $(prop UnitFileState)" = "inactive disabled" ] || fail "started a disabled service"

[ -z "$(find /var/cache -maxdepth 1 -name 'mcp-ssh-install.*')" ] || fail "left files in /var/cache"
step ok
