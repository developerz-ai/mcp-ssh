# shellcheck shell=bash
# Parallelism planned from CPU AND memory, cgroup-aware. Source it.
#
#   plan_jobs <gib-per-job>   prints min(cpus, floor(memory GiB / gib-per-job)), at least 1
#   memory_budget_kib         the smaller of MemTotal and the tightest cgroup limit
#
# `nproc` and /proc/meminfo describe the host; under `systemd-run -p MemoryMax=`
# or a container the real ceiling is the cgroup's memory.max (v2) or
# memory.limit_in_bytes (v1), on this process's cgroup or any ancestor.

memory_budget_kib() {
  local kib limit dir
  kib=$(awk '/^MemTotal:/ { print $2 }' /proc/meminfo)
  if [[ -r /sys/fs/cgroup/memory/memory.limit_in_bytes ]]; then
    limit=$(< /sys/fs/cgroup/memory/memory.limit_in_bytes)
    if [[ $limit =~ ^[0-9]+$ ]] && (( limit / 1024 < kib )); then kib=$((limit / 1024)); fi
  fi
  dir=$(sed -n 's/^0:://p' /proc/self/cgroup 2>/dev/null)
  dir="/sys/fs/cgroup${dir}"
  while [[ $dir == /sys/fs/cgroup* ]]; do
    if [[ -r $dir/memory.max ]]; then
      limit=$(< "$dir/memory.max")
      if [[ $limit =~ ^[0-9]+$ ]] && (( limit / 1024 < kib )); then kib=$((limit / 1024)); fi
    fi
    [[ $dir == /sys/fs/cgroup ]] && break
    dir=${dir%/*}
  done
  echo "$kib"
}

plan_jobs() {
  local gib_per_job=$1 cpus kib
  cpus=$(nproc)
  kib=$(memory_budget_kib)
  awk -v c="$cpus" -v k="$kib" -v g="$gib_per_job" 'BEGIN {
    m = int(k / 1048576 / g); j = (m < c) ? m : c; if (j < 1) j = 1; print j }'
}
