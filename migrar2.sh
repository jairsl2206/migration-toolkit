#!/bin/bash
# migrar2.sh — Parallel migration (bash 3.2+ compatible, no wait -n)
set -euo pipefail
[[ -n "${TRACE:-}" ]] && set -x

SRC="${SRC:-$HOME/Library/CloudStorage/OneDrive-InstitutoPolitecnicoNacional}"
DST="${DST:-$HOME/Library/Mobile Documents/com~apple~CloudDocs/Migracion_OneDrive}"
LOG="${LOG:-$HOME/migration/migracion.log}"
FILELIST="${FILELIST:-$HOME/migration/filelist.txt}"
SKIPFILE="${SKIPFILE:-$HOME/migration/skip.txt}"
JOBS=4
DRY_RUN=false
MAX_RETRIES=3
RETRY_DELAY=5
MIN_FREE_GB=1

LOCK="${LOG}.lock"
TMPDIR="${TMPDIR:-/tmp}/migrar2_$$"

while [[ $# -gt 0 ]]; do
    case "$1" in
        -j) JOBS="$2"; shift 2 ;;
        -s) SRC="$2";  shift 2 ;;
        -d) DST="$2";  shift 2 ;;
        -l) LOG="$2";  shift 2 ;;
        -L) FILELIST="$2"; shift 2 ;;
        -X) SKIPFILE="$2"; shift 2 ;;
        -r) MAX_RETRIES="$2"; shift 2 ;;
        --retry-delay) RETRY_DELAY="$2"; shift 2 ;;
        -g) MIN_FREE_GB="$2"; shift 2 ;;
        --dry-run) DRY_RUN=true; shift ;;
        --help|-h)
            echo "Usage: migrar2.sh [-j N] [-s SRC] [-d DST] [--dry-run]"
            exit 0 ;;
        *) echo "Unknown: $1"; exit 1 ;;
    esac
done

mkdir -p "$(dirname "$LOG")" "$DST" "$TMPDIR"
rm -rf "$LOCK"
trap 'rm -rf "$TMPDIR"' EXIT

log()  { echo "[$(date '+%H:%M:%S')] $*" | tee -a "$LOG"; }
err()  { echo "[$(date '+%H:%M:%S')] ERROR: $*" | tee -a "$LOG" >&2; }
warn() { echo "[$(date '+%H:%M:%S')] WARN:  $*" | tee -a "$LOG" >&2; }

write_log() {
    while ! mkdir "$LOCK" 2>/dev/null; do sleep 0.05; done
    echo "$*" >> "$LOG"
    rmdir "$LOCK"
}

free_gb()   { df -g "$HOME" | tail -1 | awk '{print $4}'; }
count_ok()  { grep -cE '(^OK |\] OK )'   "$LOG" 2>/dev/null || echo 0; }
count_fail(){ grep -cE '(^FAIL |\] FAIL )' "$LOG" 2>/dev/null || echo 0; }

copy_one() {
    local src="$1" rel dst
    rel="${src#$SRC/}"
    dst="$DST/$rel"
    mkdir -p "$(dirname "$dst")"

    if $DRY_RUN; then echo "DRYRUN: $rel"; return 0; fi

    local attempt
    for (( attempt=1; attempt<=MAX_RETRIES; attempt++ )); do
        if cp "$src" "$dst" 2>/dev/null; then
            local src_sz dst_sz
            src_sz=$(stat -f%z "$src" 2>/dev/null || echo -1)
            dst_sz=$(stat -f%z "$dst" 2>/dev/null || echo -2)
            if [[ "$src_sz" == "$dst_sz" && "$src_sz" != "-1" ]]; then
                write_log "OK $rel (${src_sz}B)"
                return 0
            fi
            err "Size mismatch: $rel (src=${src_sz} dst=${dst_sz})"
            rm -f "$dst"
        fi
        if (( attempt < MAX_RETRIES )); then
            warn "Retry ${attempt}/${MAX_RETRIES} in ${RETRY_DELAY}s: $rel"
            sleep "$RETRY_DELAY"
        fi
    done
    err "FAILED after $MAX_RETRIES attempts: $rel"
    write_log "FAIL $rel"
    return 1
}

# ────────────────────────────────────────────────────────────

log "============================================="
log "migrar2.sh — Parallel migration (batch mode)"
log "Source:  $SRC"
log "Dest:    $DST"
log "Batch:   $JOBS files/round"
log "Dry run: $DRY_RUN  |  Retries: $MAX_RETRIES  |  Min free: ${MIN_FREE_GB}GB"
log "============================================="

[[ -f "$FILELIST" ]] || { err "File list not found: $FILELIST"; exit 1; }

# Apply skip patterns
if [[ -s "$SKIPFILE" ]]; then
    bf=$(wc -l < "$FILELIST" | tr -d ' ')
    grep -vFf "$SKIPFILE" "$FILELIST" > "${FILELIST}.tmp" || true
    mv "${FILELIST}.tmp" "$FILELIST"
    af=$(wc -l < "$FILELIST" | tr -d ' ')
    log "Skip patterns: excluded $((bf - af)) files"
fi

# Resume: pre-filter already-copied files
if [[ -f "$LOG" ]]; then
    grep -E '(^OK |\] OK )' "$LOG" \
        | sed -E 's/^.*OK //; s/ \([0-9]+B\).*$//' \
        | sort -u > "${TMPDIR}/done.txt"
    if [[ -s "${TMPDIR}/done.txt" ]]; then
        bf=$(wc -l < "$FILELIST" | tr -d ' ')
        sed "s|^${SRC}/||" "$FILELIST" \
            | grep -vxFf "${TMPDIR}/done.txt" \
            | sed "s|^|${SRC}/|" > "${FILELIST}.filtered" || true
        mv "${FILELIST}.filtered" "$FILELIST"
        af=$(wc -l < "$FILELIST" | tr -d ' ')
        log "Resume: $((bf - af)) already done, $af remaining"
    fi
fi

TOTAL=$(wc -l < "$FILELIST" | tr -d ' ')
if (( TOTAL == 0 )); then
    log "Nothing to do — all files already copied."
    exit 0
fi

# ── Batch processing: launch N files, wait for all, repeat ──
round=0
count=0
launched=0
last_space=$(date +%s)

exec 3< "$FILELIST"

while IFS= read -r -u 3 src; do
    [[ -z "$src" ]] && continue

    copy_one "$src" < /dev/null &
    (( count++ ))
    (( launched++ ))

    # When batch is full, wait for all in this batch
    if (( count >= JOBS )); then
        wait   # bash 3.2+ — waits for ALL background jobs
        (( round++ ))

        ok=$(count_ok); fail=$(count_fail)
        log "Round $round: $launched/$TOTAL | OK=$ok FAIL=$fail"
        count=0

        # Space check after each batch
        now=$(date +%s)
        if (( now - last_space >= 60 )); then
            free=$(free_gb)
            if [[ "$free" =~ ^[0-9]+$ ]] && (( free < MIN_FREE_GB )); then
                warn "Low disk: ${free}GB (threshold: ${MIN_FREE_GB}GB)"
                warn "Waiting 120s..."
                sleep 120
            fi
            last_space=$now
        fi
    fi
done

exec 3<&-

# Drain the last partial batch
if (( count > 0 )); then
    wait
    (( round++ ))
fi

# Report
ok=$(count_ok); fail=$(count_fail)
log "============================================="
log "Migration complete!  Rounds: $round  |  OK=$ok  FAIL=$fail"
log "============================================="
