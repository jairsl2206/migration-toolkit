#!/bin/zsh
# migrar.sh — Migrate files from OneDrive to iCloud Drive
#
# Usage: ./migrar.sh [--dry-run] [--resume]
#   --dry-run   Show what would be copied without doing it
#   --resume    Continue from where a previous run left off
#
# Design:
#   - Copies files one by one from OneDrive to iCloud
#   - Does NOT delete originals from OneDrive
#   - Small files first (to test mechanism, then proceed to larger)
#   - Monitors free disk space, pauses if below threshold
#   - Logs progress; can be interrupted and resumed

set -euo pipefail

# ─── Configuration ──────────────────────────────────────────

FPUTIL="${FPUTIL:-$HOME/migration/fputil/fputil}"
SRC="$HOME/Library/CloudStorage/OneDrive-InstitutoPolitecnicoNacional"
DST="$HOME/Library/Mobile Documents/com~apple~CloudDocs/Migracion_OneDrive"
LOG="$HOME/migration/migracion.log"
FILELIST="$HOME/migration/filelist.txt"
SKIPFILE="$HOME/migration/skip.txt"
DRY_RUN=false
MIN_FREE_GB=1
MAX_RETRIES=3
CP_TIMEOUT=120

# ─── Argument parsing ───────────────────────────────────────

for arg in "$@"; do
    case "$arg" in
        --dry-run) DRY_RUN=true ;;
        --resume)  : ;;  # --resume is the default behavior
        --help|-h)
            echo "Usage: migrar.sh [--dry-run] [--resume]"
            echo "  --dry-run   Preview only, no copies"
            echo "  --resume    Continue from last run (default)"
            exit 0
            ;;
    esac
done

mkdir -p "$(dirname "$LOG")"
mkdir -p "$DST"

# ─── Helpers ────────────────────────────────────────────────

log()    { echo "[$(date '+%H:%M:%S')] $*" | tee -a "$LOG"; }
err()    { echo "[$(date '+%H:%M:%S')] ERROR: $*" | tee -a "$LOG" >&2; }
warn()   { echo "[$(date '+%H:%M:%S')] WARN:  $*" | tee -a "$LOG" >&2; }

free_gb() {
    df -g "$HOME" | tail -1 | awk '{print $4}'
}

cp_with_timeout() {
    local src="$1" dst="$2" timeout="$3"
    cp "$src" "$dst" 2>/dev/null &
    local cpid=$!
    ( sleep "$timeout"; kill $cpid 2>/dev/null ) &
    local kpid=$!
    wait $cpid 2>/dev/null
    local rc=$?
    kill $kpid 2>/dev/null
    wait $kpid 2>/dev/null
    if (( rc > 128 )); then
        return 1
    fi
    return $rc
}

check_space() {
    local free
    free=$(free_gb)
    if [[ "$free" -lt "$MIN_FREE_GB" ]]; then
        warn "Low disk space: ${free}GB free (threshold: ${MIN_FREE_GB}GB)"
        warn "Please free space (Finder → right-click 'Remove Download' on iCloud files)"
        warn "Waiting 60s before re-checking..."
        sleep 60
        return 1
    fi
    return 0
}

was_copied() {
    # Check if a path was already successfully copied
    grep -qF "OK $1" "$LOG" 2>/dev/null
}

# ─── Build file list ────────────────────────────────────────

build_filelist() {
    log "Building file list from OneDrive (this may take a while)..."
    log "Source: $SRC"
    log "Dest:   $DST"

    # Find all regular files, excluding problematic patterns
    find "$SRC" -type f \
        ! -path '*/node_modules/*' \
        ! -path '*/site-packages/*' \
        ! -path '*/__pycache__/*' \
        ! -path '*/virtual/*' \
        ! -path '*/venv/*' \
        ! -path '*/.venv/*' \
        ! -path '*/env/*' \
        ! -name '.DS_Store' \
        > "$FILELIST" 2>/dev/null

    local total
    total=$(wc -l < "$FILELIST" | tr -d ' ')
    log "Found $total files to process"
    log "Sorting skipped — processing unsorted to start immediately"
}

# ─── Copy one file ─────────────────────────────────────────

copy_file() {
    local src="$1"
    local rel="${src#$SRC/}"
    local dst="$DST/$rel"
    local dstdir
    dstdir=$(dirname "$dst")

    # Skip already copied
    if was_copied "$rel"; then
        return 2  # skipped
    fi

    # Create destination directory
    mkdir -p "$dstdir"

    if $DRY_RUN; then
        echo "DRYRUN: $rel"
        return 0
    fi

    # Retry loop
    local attempt=0
    while [[ $attempt -lt $MAX_RETRIES ]]; do
        attempt=$((attempt + 1))

        # Copy with timeout (OneDrive File Provider can hang)
        if cp_with_timeout "$src" "$dst" $CP_TIMEOUT; then
            # Verify sizes
            local src_sz dst_sz
            src_sz=$(stat -f%z "$src" 2>/dev/null || echo "-1")
            dst_sz=$(stat -f%z "$dst" 2>/dev/null || echo "-2")

            if [[ "$src_sz" == "$dst_sz" ]]; then
                log "OK $rel (${src_sz}B)"
                return 0
            else
                err "Size mismatch: $rel (src=${src_sz} dst=${dst_sz})"
                rm -f "$dst"  # Clean up failed copy
            fi
        fi

        if [[ $attempt -lt $MAX_RETRIES ]]; then
            warn "Retry ${attempt}/${MAX_RETRIES} in 5s: $rel"
            sleep 5
        fi
    done

    err "FAILED after $MAX_RETRIES attempts: $rel"
    return 1
}

# ─── Main ───────────────────────────────────────────────────

main() {
    log "============================================="
    log "Migration started"
    log "Source: $SRC"
    log "Dest:   $DST"
    log "Dry run: $DRY_RUN"
    log "============================================="

    # Build file list if not existing
    if [[ ! -f "$FILELIST" ]]; then
        build_filelist
    else
        log "Using existing file list: $FILELIST"
    fi

    # Apply user-defined skip patterns (one substring per line in skip.txt)
    if [[ -s "$SKIPFILE" ]]; then
        local before after
        before=$(wc -l < "$FILELIST" | tr -d ' ')
        grep -vFf "$SKIPFILE" "$FILELIST" > "${FILELIST}.tmp" || true
        mv "${FILELIST}.tmp" "$FILELIST"
        after=$(wc -l < "$FILELIST" | tr -d ' ')
        log "Skip patterns applied ($SKIPFILE): excluded $((before - after)) files"
    fi

    # Process files
    local total
    total=$(wc -l < "$FILELIST" | tr -d ' ')
    local count=0
    local ok=0
    local fail=0
    local skipped=0

    while IFS= read -r src; do
        [[ -z "$src" ]] && continue
        count=$((count + 1))

        # Space check every 10 files
        if (( count % 10 == 0 )); then
            while ! check_space; do
                log "Waiting for free space..."
            done
        fi

        # Progress indicator
        local rel="${src#$SRC/}"
        if (( count % 50 == 0 )); then
            log "Progress: $count/$total (OK=$ok FAIL=$fail SKIP=$skipped)"
        fi

    # Copy (protect from set -e so return 2 doesn't kill the script)
    set +e
    copy_file "$src"
    local rc=$?
    set -e
    case $rc in
        0) ok=$((ok + 1)) ;;
        1) fail=$((fail + 1)) ;;
        2) skipped=$((skipped + 1)) ;;
    esac
    done < "$FILELIST"

    log "============================================="
    log "Migration complete!"
    log "Total: $total | Copied: $ok | Failed: $fail | Skipped: $skipped"
    log "Log: $LOG"
    log "============================================="
}

main
