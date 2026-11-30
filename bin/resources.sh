# shellcheck shell=bash
# Parallelism planned from CPU AND memory, cgroup-aware. Source it.
#
#   plan_jobs <gib-per-job>   prints min(cpus, floor(memory GiB / gib-per-job)), at least 1
#   memory_budget_kib         the smaller of MemTotal and the tightest cgroup memory limit
#   cpu_budget                the smaller of nproc and the tightest cgroup CPU quota
#
# `nproc` and /proc/meminfo describe the host; under `systemd-run -p MemoryMax=`
# or a container the real ceiling is the cgroup's, on this process's cgroup or
# any ancestor: v2 memory.max / cpu.max, v1 memory.limit_in_bytes /
# cpu.cfs_quota_us. /proc/self/cgroup names the membership (`0::<path>` for v2,
# `<n>:<controllers>:<path>` for v1) and /proc/self/mountinfo where each hierarchy is
# mounted and which subtree that mount shows. CGROUP_MOUNTINFO, CGROUP_PROC and
# PROC_MEMINFO are overridable so a test can point them at a fixture.

: "${CGROUP_MOUNTINFO:=/proc/self/mountinfo}"
: "${CGROUP_PROC:=/proc/self/cgroup}"
: "${PROC_MEMINFO:=/proc/meminfo}"

# _membership <v1-controller|v2>: the cgroup path /proc/self/cgroup names, everything after the
# second colon (a path may itself hold a colon).
_membership() {
  [[ -r $CGROUP_PROC ]] || return 0
  if [[ $1 == v2 ]]; then
    sed -n 's/^0:://p' "$CGROUP_PROC" | head -n 1
  else
    awk -v c="$1" '{
      first = index($0, ":"); rest = substr($0, first + 1); second = index(rest, ":")
      n = split(substr(rest, 1, second - 1), a, ",")
      for (i = 1; i <= n; i++) if (a[i] == c) { print substr(rest, second + 1); exit }
    }' "$CGROUP_PROC"
  fi
}

# _cgroup_dirs <v1-controller|v2> <limit file>...: NUL-terminated, every directory whose limits
# bound this process in that hierarchy, deepest first. Read from /proc/self/mountinfo
# (`<id> <parent> <dev> <root> <mount point> <opts> [tags] - <fstype> <src> <super opts>`), with
# octal escapes (`\040`, `\012`) decoded and every byte of a path kept:
# - membership and mount root are both paths from the cgroup namespace root, so `/tenant/job` under
#   `/tenant` mounted at /sys/fs/cgroup is /sys/fs/cgroup/job, and a v1 controller is found wherever
#   it is mounted (`cpu,cpuacct`, not always a `cpu` alias);
# - a root of `/..` shows an ANCESTOR of the namespace root: a process inside it has no name we can
#   know there, but the mount point's limit still bounds it; a membership climbing past the root
#   (`/../../x` under `/..`) is outside the mount;
# - a mount covered by a child mounted on the same mount point (the kernel's stack, whatever the
#   row order) is not what that path reads, nor is a directory (or one of its limit files) that a
#   mount stacked on this cgroup mount sits on or above.
_cgroup_dirs() {
  local want=$1 member
  shift
  member=$(_membership "$want")
  [[ -n $member && -r $CGROUP_MOUNTINFO ]] || return 0
  CGROUP_MEMBER=$member awk -v want="$want" -v files="$*" '
    function unescape(s,   out, i) {
      out = ""
      for (i = 1; i <= length(s); i++) {
        if (substr(s, i, 1) == "\\" && substr(s, i + 1, 3) ~ /^[0-7][0-7][0-7]$/) {
          out = out sprintf("%c", substr(s, i + 1, 1) * 64 + substr(s, i + 2, 1) * 8 + substr(s, i + 3, 1))
          i += 3
        } else out = out substr(s, i, 1)
      }
      return out
    }
    # UP: how many leading `..` segments climb above the namespace root; REST: the path below.
    function split_up(path,   seg, m, i, leading) {
      m = split(path, seg, "/"); UP = 0; REST = ""; leading = 1
      for (i = 1; i <= m; i++) {
        if (seg[i] == "") continue
        if (leading && seg[i] == "..") { UP++; continue }
        leading = 0; REST = REST "/" seg[i]
      }
    }
    function strictly_under(q, p) { return index(q, p "/") == 1 }
    # Whether mount j sits on mount i: i is on the chain of j'"'"'s parent ids. A mount stacked on
    # some other, hidden filesystem shows nothing at its point.
    function mounted_on(j, i,   p, hops) {
      for (p = parent[j]; p in row && hops++ < n; p = parent[row[p]]) if (p == id[i]) return 1
      return 0
    }
    function hides(j, i, path) {
      return strictly_under(point[j], point[i]) && (path == point[j] || strictly_under(path, point[j])) && mounted_on(j, i)
    }
    function emit(i, dir,   j, f, k) {
      k = split(files, file, " ")
      for (j = 1; j <= n; j++) {
        if (j == i) continue
        if (hides(j, i, dir)) return
        for (f = 1; f <= k; f++) if (hides(j, i, dir "/" file[f])) return
      }
      printf "%s%c", dir, 0
    }
    {
      for (sep = 7; sep <= NF && $sep != "-"; sep++) ;
      n++; id[n] = $1; parent[n] = $2; row[$1] = n; root[n] = unescape($4); point[n] = unescape($5); sub(/\/+$/, "", point[n])
      covered[$2 SUBSEP point[n]] = 1
      fstype = $(sep + 1); chosen[n] = 0
      if (want == "v2") chosen[n] = (fstype == "cgroup2")
      else if (fstype == "cgroup") {
        k = split($(sep + 3), opts, ",")
        for (i = 1; i <= k; i++) if (opts[i] == want) chosen[n] = 1
      }
    }
    END {
      split_up(ENVIRON["CGROUP_MEMBER"]); member_up = UP; member_rest = REST
      for (i = 1; i <= n; i++) {
        if (!chosen[i] || ((id[i] SUBSEP point[i]) in covered)) continue
        split_up(root[i])
        if (member_up > UP) continue
        if (member_up < UP) { if (REST == "") emit(i, point[i]); continue }
        if (member_rest != REST && index(member_rest, REST "/") != 1) continue
        rel = substr(member_rest, length(REST) + 1)
        while (1) {
          emit(i, point[i] rel)
          if (rel == "") break
          sub(/\/[^\/]*$/, "", rel)
        }
      }
    }' "$CGROUP_MOUNTINFO"
}

memory_budget_kib() {
  local kib limit dir
  kib=$(awk '/^MemTotal:/ { print $2 }' "$PROC_MEMINFO")
  while IFS= read -r -d '' dir; do
    for f in "$dir/memory.max" "$dir/memory.limit_in_bytes"; do
      [[ -r $f ]] || continue
      limit=$(< "$f")
      if [[ $limit =~ ^[0-9]+$ ]] && (( limit / 1024 < kib )); then kib=$((limit / 1024)); fi
    done
  done < <(_cgroup_dirs v2 memory.max; _cgroup_dirs memory memory.limit_in_bytes)
  echo "$kib"
}

cpu_budget() {
  local cpus quota period dir f
  cpus=$(nproc)
  while IFS= read -r -d '' dir; do
    quota='' period=''
    if [[ -r $dir/cpu.max ]]; then
      read -r quota period < "$dir/cpu.max"
    elif [[ -r $dir/cpu.cfs_quota_us ]]; then
      quota=$(< "$dir/cpu.cfs_quota_us"); period=$(< "$dir/cpu.cfs_period_us")
    fi
    if [[ $quota =~ ^[0-9]+$ && $period =~ ^[1-9][0-9]*$ ]]; then
      f=$(( (quota + period - 1) / period ))
      (( f < 1 )) && f=1
      (( f < cpus )) && cpus=$f
    fi
  done < <(_cgroup_dirs v2 cpu.max; _cgroup_dirs cpu cpu.cfs_quota_us cpu.cfs_period_us)
  echo "$cpus"
}

plan_jobs() {
  local gib_per_job=$1 cpus kib
  cpus=$(cpu_budget)
  kib=$(memory_budget_kib)
  awk -v c="$cpus" -v k="$kib" -v g="$gib_per_job" 'BEGIN {
    m = int(k / 1048576 / g); j = (m < c) ? m : c; if (j < 1) j = 1; print j }'
}
