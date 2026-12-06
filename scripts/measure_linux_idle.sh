#!/usr/bin/env bash
set -euo pipefail

# Measures recursive process-tree RSS, PSS, private memory (via /proc/<pid>/smaps_rollup),
# and true interval-based aggregate CPU% (via /proc/<pid>/stat utime+stime deltas)
# for a running ora-tray process on Linux.
#
# Historical Phase 2 baseline measurements (retained as reference):
# - Cold startup idle: PSS 52.50 MB | RSS 105.91 MB
# - Post-dismiss idle: PSS 165.82 MB | RSS 316.58 MB

DURATION=60
INTERVAL=2
ROOT_PID=""
LABEL="ora-tray-measurement"

usage() {
  cat <<'EOF'
Usage: scripts/measure_linux_idle.sh [--pid PID] [--duration SEC] [--interval SEC] [--label TEXT]

Options:
  --pid PID        Root ora-tray PID (auto-detected if omitted and unique)
  --duration SEC   Measurement window in seconds (default: 60)
  --interval SEC   Sampling interval in seconds (default: 2)
  --label TEXT     Human-readable label for the measurement state
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --pid)
      ROOT_PID="${2:?missing value for --pid}"
      shift 2
      ;;
    --duration)
      DURATION="${2:?missing value for --duration}"
      shift 2
      ;;
    --interval)
      INTERVAL="${2:?missing value for --interval}"
      shift 2
      ;;
    --label)
      LABEL="${2:?missing value for --label}"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [[ -z "$ROOT_PID" ]]; then
  mapfile -t FOUND_PIDS < <(pgrep -u "${USER:-$(id -un)}" -x "ora-tray" || true)
  if [[ ${#FOUND_PIDS[@]} -eq 0 ]]; then
    echo "Error: no running ora-tray process found for current user; pass --pid explicitly." >&2
    exit 1
  elif [[ ${#FOUND_PIDS[@]} -gt 1 ]]; then
    echo "Error: multiple ora-tray processes found (${FOUND_PIDS[*]}); pass --pid explicitly." >&2
    exit 1
  fi
  ROOT_PID="${FOUND_PIDS[0]}"
fi

if [[ ! -d "/proc/${ROOT_PID}" ]]; then
  echo "Error: root PID ${ROOT_PID} is not running." >&2
  exit 1
fi

CLK_TCK="$(getconf CLK_TCK)"
CPU_CORES="$(nproc 2>/dev/null || echo 1)"

# Prints one line per PID in the process tree rooted at $1:
# pid|ppid|comm|starttime|cpu_ticks
collect_tree_stats() {
  local root="$1"
  # A process may exit between glob expansion and opening its stat file.
  # cat skips disappearing files; awk still receives the remaining process tree.
  cat /proc/[0-9]*/stat 2>/dev/null | awk -v root="$root" '
    {
      line = $0
      lpar = index(line, "(")
      # Find last ") " to safely isolate comm even if comm contains spaces or ")"
      rpar = 0
      tmp = line
      offset = 0
      while (match(tmp, /\) /)) {
        rpar = offset + RSTART
        offset += RSTART + RLENGTH - 1
        tmp = substr(line, offset + 1)
      }
      if (lpar == 0 || rpar == 0) next

      pid = substr(line, 1, lpar - 2) + 0
      comm = substr(line, lpar + 1, rpar - lpar - 1)
      rest = substr(line, rpar + 2)
      n = split(rest, f, " ")
      if (n < 20) next

      ppid = f[2] + 0
      utime = f[12] + 0
      stime = f[13] + 0
      starttime = f[20]
      ticks = utime + stime

      ppid_of[pid] = ppid
      info[pid] = pid "|" ppid "|" comm "|" starttime "|" ticks
      children[ppid] = children[ppid] " " pid
    }
    END {
      if (!(root in info)) exit
      q[1] = root
      head = 1
      tail = 1
      seen[root] = 1
      while (head <= tail) {
        cur = q[head++]
        print info[cur]
        n = split(children[cur], ch, " ")
        for (i = 1; i <= n; i++) {
          if (ch[i] != "" && !(ch[i] in seen) && (ch[i] in info)) {
            seen[ch[i]] = 1
            q[++tail] = ch[i]
          }
        }
      }
    }
  ' || true
}

# Prints "rss_kb pss_kb private_kb" for PID $1 from /proc/<pid>/smaps_rollup
read_smaps_kb() {
  local pid="$1"
  local smaps="/proc/${pid}/smaps_rollup"
  [[ -r "$smaps" ]] || return 1
  awk '
    /^Rss:/           { rss = $2 + 0 }
    /^Pss:/           { pss = $2 + 0 }
    /^Private_Clean:/ { priv_clean = $2 + 0 }
    /^Private_Dirty:/ { priv_dirty = $2 + 0 }
    END { printf "%d %d %d\n", rss, pss, priv_clean + priv_dirty }
  ' "$smaps" 2>/dev/null
}

declare -A PREV_TICKS
declare -A ACCUM_TICKS
declare -A LATEST_COMM
declare -A LATEST_RSS_KB
declare -A LATEST_PSS_KB
declare -A LATEST_PRIV_KB

SAMPLE_COUNT=0
SUM_RSS_KB=0
SUM_PSS_KB=0
SUM_PRIV_KB=0
PEAK_RSS_KB=0
PEAK_PSS_KB=0
PEAK_PRIV_KB=0

START_NS="$(date +%s%N)"
END_TARGET_NS=$(( START_NS + DURATION * 1000000000 ))

sample_once() {
  local snap_rss=0
  local snap_pss=0
  local snap_priv=0
  local line pid _ppid comm starttime ticks proc_key prev delta rss pss priv

  if [[ ! -d "/proc/${ROOT_PID}" ]]; then
    echo "Error: root PID ${ROOT_PID} exited during measurement window." >&2
    exit 1
  fi

  local -A CURRENT_MEM_PIDS=()
  local root_sampled=0
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    IFS='|' read -r pid _ppid comm starttime ticks <<< "$line"
    proc_key="${pid}:${starttime}"
    LATEST_COMM["$proc_key"]="$comm"

    if [[ -n "${PREV_TICKS[$proc_key]+x}" ]]; then
      prev="${PREV_TICKS[$proc_key]}"
      if (( ticks >= prev )); then
        delta=$(( ticks - prev ))
        ACCUM_TICKS["$proc_key"]=$(( ${ACCUM_TICKS[$proc_key]:-0} + delta ))
      fi
    else
      ACCUM_TICKS["$proc_key"]=${ACCUM_TICKS["$proc_key"]:-0}
    fi
    PREV_TICKS["$proc_key"]="$ticks"

    if read -r rss pss priv < <(read_smaps_kb "$pid"); then
      LATEST_RSS_KB["$proc_key"]="$rss"
      LATEST_PSS_KB["$proc_key"]="$pss"
      LATEST_PRIV_KB["$proc_key"]="$priv"
      snap_rss=$(( snap_rss + rss ))
      snap_pss=$(( snap_pss + pss ))
      snap_priv=$(( snap_priv + priv ))
      CURRENT_MEM_PIDS["$proc_key"]=1
      if [[ "$pid" == "$ROOT_PID" ]]; then root_sampled=1; fi
    fi
  done < <(collect_tree_stats "$ROOT_PID")

  if (( ! root_sampled )); then
    echo "Error: could not sample root process memory; refusing to report incomplete totals." >&2
    exit 1
  fi
  LATEST_TREE_KEYS=("${!CURRENT_MEM_PIDS[@]}")

  SAMPLE_COUNT=$(( SAMPLE_COUNT + 1 ))
  SUM_RSS_KB=$(( SUM_RSS_KB + snap_rss ))
  SUM_PSS_KB=$(( SUM_PSS_KB + snap_pss ))
  SUM_PRIV_KB=$(( SUM_PRIV_KB + snap_priv ))
  if (( snap_rss > PEAK_RSS_KB )); then
    PEAK_RSS_KB=$snap_rss
  fi
  if (( snap_pss > PEAK_PSS_KB )); then
    PEAK_PSS_KB=$snap_pss
  fi
  if (( snap_priv > PEAK_PRIV_KB )); then
    PEAK_PRIV_KB=$snap_priv
  fi
}

sample_once

while true; do
  NOW_NS="$(date +%s%N)"
  if (( NOW_NS >= END_TARGET_NS )); then
    break
  fi
  REMAINING_MS=$(( (END_TARGET_NS - NOW_NS + 999999) / 1000000 ))
  SLEEP_MS=$(( INTERVAL * 1000 ))
  if (( REMAINING_MS < SLEEP_MS )); then
    SLEEP_MS=$REMAINING_MS
  fi
  SLEEP_SEC="$(awk -v ms="$SLEEP_MS" 'BEGIN { printf "%.3f", ms / 1000.0 }')"
  sleep "$SLEEP_SEC"
  sample_once
done

END_NS="$(date +%s%N)"
ELAPSED_SEC="$(awk -v s="$START_NS" -v e="$END_NS" 'BEGIN { printf "%.3f", (e - s) / 1000000000.0 }')"

# Compute final process-tree aggregates from the final snapshot keys
FINAL_RSS_KB=0
FINAL_PSS_KB=0
FINAL_PRIV_KB=0
TOTAL_DELTA_TICKS=0

for proc_key in "${!ACCUM_TICKS[@]}"; do
  TOTAL_DELTA_TICKS=$(( TOTAL_DELTA_TICKS + ${ACCUM_TICKS[$proc_key]:-0} ))
done

for proc_key in "${LATEST_TREE_KEYS[@]}"; do
  FINAL_RSS_KB=$(( FINAL_RSS_KB + ${LATEST_RSS_KB[$proc_key]:-0} ))
  FINAL_PSS_KB=$(( FINAL_PSS_KB + ${LATEST_PSS_KB[$proc_key]:-0} ))
  FINAL_PRIV_KB=$(( FINAL_PRIV_KB + ${LATEST_PRIV_KB[$proc_key]:-0} ))
done

kb_to_mib() {
  awk -v kb="$1" 'BEGIN { printf "%.2f", kb / 1024.0 }'
}

kb_to_mb() {
  awk -v kb="$1" 'BEGIN { printf "%.2f", (kb * 1024.0) / 1000000.0 }'
}

ticks_to_cpu_pct() {
  awk -v ticks="$1" -v clk="$CLK_TCK" -v sec="$ELAPSED_SEC" 'BEGIN {
    if (sec <= 0 || clk <= 0) printf "0.00";
    else printf "%.2f", (ticks / (clk * sec)) * 100.0;
  }'
}

echo "=== Ora Linux Resource Measurement: ${LABEL} ==="
echo "Root PID:        ${ROOT_PID}"
echo "Elapsed Window:  ${ELAPSED_SEC} s (${SAMPLE_COUNT} samples, interval=${INTERVAL}s, CLK_TCK=${CLK_TCK}, CPUs=${CPU_CORES})"
echo ""
printf "%-8s %-24s %10s %10s %10s %12s\n" "PID" "Process" "RSS(MiB)" "PSS(MiB)" "Priv(MiB)" "CPU%(1-core)"
printf "%-8s %-24s %10s %10s %10s %12s\n" "--------" "------------------------" "----------" "----------" "----------" "------------"

# Sort keys numerically by PID
mapfile -t SORTED_KEYS < <(printf '%s\n' "${LATEST_TREE_KEYS[@]}" | sort -t: -k1,1n)
for proc_key in "${SORTED_KEYS[@]}"; do
  pid="${proc_key%%:*}"
  comm="${LATEST_COMM[$proc_key]:-unknown}"
  rss_mib="$(kb_to_mib "${LATEST_RSS_KB[$proc_key]:-0}")"
  pss_mib="$(kb_to_mib "${LATEST_PSS_KB[$proc_key]:-0}")"
  priv_mib="$(kb_to_mib "${LATEST_PRIV_KB[$proc_key]:-0}")"
  cpu_pct="$(ticks_to_cpu_pct "${ACCUM_TICKS[$proc_key]:-0}")"
  printf "%-8s %-24s %10s %10s %10s %11s%%\n" "$pid" "$comm" "$rss_mib" "$pss_mib" "$priv_mib" "$cpu_pct"
done

FINAL_RSS_MIB="$(kb_to_mib "$FINAL_RSS_KB")"
FINAL_PSS_MIB="$(kb_to_mib "$FINAL_PSS_KB")"
FINAL_PRIV_MIB="$(kb_to_mib "$FINAL_PRIV_KB")"
FINAL_RSS_MB="$(kb_to_mb "$FINAL_RSS_KB")"
FINAL_PSS_MB="$(kb_to_mb "$FINAL_PSS_KB")"
FINAL_PRIV_MB="$(kb_to_mb "$FINAL_PRIV_KB")"
AVG_RSS_MIB="$(kb_to_mib $(( SUM_RSS_KB / SAMPLE_COUNT )))"
AVG_PSS_MIB="$(kb_to_mib $(( SUM_PSS_KB / SAMPLE_COUNT )))"
AVG_PRIV_MIB="$(kb_to_mib $(( SUM_PRIV_KB / SAMPLE_COUNT )))"
PEAK_RSS_MIB="$(kb_to_mib "$PEAK_RSS_KB")"
PEAK_PSS_MIB="$(kb_to_mib "$PEAK_PSS_KB")"
PEAK_PRIV_MIB="$(kb_to_mib "$PEAK_PRIV_KB")"
PEAK_RSS_MB="$(kb_to_mb "$PEAK_RSS_KB")"
PEAK_PSS_MB="$(kb_to_mb "$PEAK_PSS_KB")"
PEAK_PRIV_MB="$(kb_to_mb "$PEAK_PRIV_KB")"
TOTAL_CPU_PCT="$(ticks_to_cpu_pct "$TOTAL_DELTA_TICKS")"

echo ""
printf "Final Aggregate: RSS=%s MiB (%s MB, %d KiB) | PSS=%s MiB (%s MB, %d KiB) | Private=%s MiB (%s MB, %d KiB)\n" \
  "$FINAL_RSS_MIB" "$FINAL_RSS_MB" "$FINAL_RSS_KB" \
  "$FINAL_PSS_MIB" "$FINAL_PSS_MB" "$FINAL_PSS_KB" \
  "$FINAL_PRIV_MIB" "$FINAL_PRIV_MB" "$FINAL_PRIV_KB"
printf "Mean  Aggregate: RSS=%s MiB | PSS=%s MiB | Private=%s MiB\n" \
  "$AVG_RSS_MIB" "$AVG_PSS_MIB" "$AVG_PRIV_MIB"
printf "Peak  Aggregate: RSS=%s MiB (%s MB, %d KiB) | PSS=%s MiB (%s MB, %d KiB) | Private=%s MiB (%s MB, %d KiB)\n" \
  "$PEAK_RSS_MIB" "$PEAK_RSS_MB" "$PEAK_RSS_KB" \
  "$PEAK_PSS_MIB" "$PEAK_PSS_MB" "$PEAK_PSS_KB" \
  "$PEAK_PRIV_MIB" "$PEAK_PRIV_MB" "$PEAK_PRIV_KB"
printf "Interval CPU %%:  %s%% (aggregate delta ticks=%d across entire tree over %ss)\n" \
  "$TOTAL_CPU_PCT" "$TOTAL_DELTA_TICKS" "$ELAPSED_SEC"

if (( FINAL_PSS_KB < 195312 && PEAK_PSS_KB < 195312 )); then
  echo "PSS target: PASS (final=${FINAL_PSS_MB} MB / ${FINAL_PSS_MIB} MiB, peak=${PEAK_PSS_MB} MB / ${PEAK_PSS_MIB} MiB; threshold <200 MB)"
else
  echo "PSS target: FAIL (final=${FINAL_PSS_MB} MB / ${FINAL_PSS_MIB} MiB, peak=${PEAK_PSS_MB} MB / ${PEAK_PSS_MIB} MiB; threshold <200 MB)"
fi

if (( FINAL_RSS_KB < 195312 && PEAK_RSS_KB < 195312 )); then
  echo "RSS under 200 MB: PASS (final=${FINAL_RSS_MB} MB / ${FINAL_RSS_MIB} MiB, peak=${PEAK_RSS_MB} MB / ${PEAK_RSS_MIB} MiB; threshold <200 MB)"
else
  echo "RSS under 200 MB: FAIL (final=${FINAL_RSS_MB} MB / ${FINAL_RSS_MIB} MiB, peak=${PEAK_RSS_MB} MB / ${PEAK_RSS_MIB} MiB; threshold <200 MB)"
fi
