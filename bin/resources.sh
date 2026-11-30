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

# _cgroup_mounts <v1-controller|v2>: "<root>\t<mount point>" of every mount of that hierarchy in
# mountinfo (`<id> <parent> <dev> <root> <mount point> <opts> [tags] - <fstype> <src> <super opts>`),
# octal escapes (`\040`) decoded, a mount covered by a later one on the same point skipped. A
# container often mounts a SUBTREE, so root is not always `/`, and a v1 controller sits wherever it
# is mounted (`cpu,cpuacct`, not always a `cpu` alias).
_cgroup_mounts() {
  [[ -r $CGROUP_MOUNTINFO ]] || return 0
  awk -v want="$1" '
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
    {
      # mountinfo lists mounts in mount order: a later mount on the same mount point covers the
      # earlier one, whatever its type, so only the last line per mount point is visible.
      top[$5] = NR; point[NR] = $5; line[NR] = ""
      for (sep = 7; sep <= NF && $sep != "-"; sep++) ;
      fstype = $(sep + 1)
      if (want == "v2") { if (fstype != "cgroup2") next }
      else {
        if (fstype != "cgroup") next
        n = split($(sep + 3), opts, ","); hit = 0
        for (i = 1; i <= n; i++) if (opts[i] == want) hit = 1
        if (!hit) next
      }
      line[NR] = unescape($4) "\t" unescape($5)
    }
    END { for (r = 1; r <= NR; r++) if (line[r] != "" && top[point[r]] == r) print line[r] }' "$CGROUP_MOUNTINFO"
}

# _visible_dirs <mount root> <mount point> <membership>: the directory of the membership and of each
# ancestor the mount shows, deepest first. Both paths are from the cgroup namespace root: `/tenant/job`
# under `/tenant` mounted at /sys/fs/cgroup is /sys/fs/cgroup/job. A root of `/..` shows an ANCESTOR of
# the namespace root: a process inside it has no name we can know there, but the mount point's limit
# still bounds it; a membership climbing past the root (`/../../x` under `/..`) is outside the mount.
_visible_dirs() {
  local root=${1%/} mnt=${2%/} member=${3%/} root_up=0 member_up=0 rel
  while [[ $root == /.. || $root == /../* ]]; do root=${root#/..}; root_up=$((root_up + 1)); done
  while [[ $member == /.. || $member == /../* ]]; do member=${member#/..}; member_up=$((member_up + 1)); done
  if (( member_up > root_up )); then return 0; fi
  if (( member_up < root_up )); then
    if [[ -z $root ]]; then echo "$mnt"; fi
    return 0
  fi
  [[ $member == "$root" || $member == "$root"/* ]] || return 0
  rel=${member#"$root"}
  while :; do
    echo "$mnt$rel"
    if [[ -z $rel ]]; then break; fi
    rel=${rel%/*}
  done
}

# _cgroup_dirs <v1-controller|v2>: every directory whose limits bound this process in that hierarchy.
_cgroup_dirs() {
  local member root mnt
  member=$(_membership "$1")
  [[ -n $member ]] || return 0
  while IFS=$'\t' read -r root mnt; do
    _visible_dirs "$root" "$mnt" "$member"
  done < <(_cgroup_mounts "$1")
}

memory_budget_kib() {
  local kib limit dir
  kib=$(awk '/^MemTotal:/ { print $2 }' "$PROC_MEMINFO")
  while read -r dir; do
    for f in "$dir/memory.max" "$dir/memory.limit_in_bytes"; do
      [[ -r $f ]] || continue
      limit=$(< "$f")
      if [[ $limit =~ ^[0-9]+$ ]] && (( limit / 1024 < kib )); then kib=$((limit / 1024)); fi
    done
  done < <(_cgroup_dirs v2; _cgroup_dirs memory)
  echo "$kib"
}

cpu_budget() {
  local cpus quota period dir f
  cpus=$(nproc)
  while read -r dir; do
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
  done < <(_cgroup_dirs v2; _cgroup_dirs cpu)
  echo "$cpus"
}

plan_jobs() {
  local gib_per_job=$1 cpus kib
  cpus=$(cpu_budget)
  kib=$(memory_budget_kib)
  awk -v c="$cpus" -v k="$kib" -v g="$gib_per_job" 'BEGIN {
    m = int(k / 1048576 / g); j = (m < c) ? m : c; if (j < 1) j = 1; print j }'
}
