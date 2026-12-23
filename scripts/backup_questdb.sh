#!/bin/bash
# QuestDB Daily Backup Script
# Creates a checkpoint and backs up the QuestDB volume

set -euo pipefail

# Configuration
BACKUP_DIR="${BACKUP_DIR:-./backups}"
RETENTION_DAYS="${RETENTION_DAYS:-30}"
VOLUME_NAME="${VOLUME_NAME:-p1-meter-monitor_questdb_data}"
QUESTDB_CONTAINER="${QUESTDB_CONTAINER:-p1-questdb}"
MONITOR_CONTAINER="${MONITOR_CONTAINER:-p1-meter-monitor}"
# Set when the QuestDB volume is already mounted here (backup container); read it directly then.
SOURCE_DIR="${SOURCE_DIR:-}"

# Create backup directory with date
DATE=$(date +%Y%m%d_%H%M%S)
BACKUP_PATH="${BACKUP_DIR}/questdb_backup_${DATE}"

CHECKPOINT_CREATED=false

release_checkpoint() {
    local exit_code=$?
    if [ "$CHECKPOINT_CREATED" = true ]; then
        echo "Releasing checkpoint..."
        if docker exec "${MONITOR_CONTAINER}" p1-meter-monitor checkpoint release > /dev/null 2>&1; then
            echo "✓ Checkpoint released (via PostgreSQL protocol)"
        elif docker exec "${QUESTDB_CONTAINER}" curl -sf -G "http://localhost:9000/exec" --data-urlencode "query=CHECKPOINT RELEASE" > /dev/null 2>&1; then
            echo "✓ Checkpoint released (via HTTP API)"
        else
            echo "⚠ ERROR: Could not release checkpoint!" >&2
            echo "  QuestDB may remain in checkpoint mode. Manual intervention required." >&2
            echo "  Try manually: docker exec ${MONITOR_CONTAINER} p1-meter-monitor checkpoint release" >&2
            exit 1
        fi
        CHECKPOINT_CREATED=false
    fi
    return "$exit_code"
}

trap release_checkpoint EXIT

echo "=========================================="
echo "QuestDB Backup Started: $(date)"
echo "=========================================="

# Create backup directory
mkdir -p "${BACKUP_PATH}"

# Check if QuestDB container is running
if ! docker ps --format '{{.Names}}' | grep -q "^${QUESTDB_CONTAINER}$"; then
    echo "ERROR: QuestDB container '${QUESTDB_CONTAINER}' is not running!" >&2
    exit 1
fi

# Create checkpoint (ensures data consistency; abort backup if it fails)
echo "Creating QuestDB checkpoint..."
if docker exec "${MONITOR_CONTAINER}" p1-meter-monitor checkpoint create > /dev/null 2>&1; then
    echo "✓ Checkpoint created (via PostgreSQL protocol)"
    CHECKPOINT_CREATED=true
elif docker exec "${QUESTDB_CONTAINER}" curl -sf -G "http://localhost:9000/exec" --data-urlencode "query=CHECKPOINT CREATE" > /dev/null 2>&1; then
    echo "✓ Checkpoint created (via HTTP API)"
    CHECKPOINT_CREATED=true
else
    echo "ERROR: Could not create QuestDB checkpoint; aborting backup to avoid inconsistent snapshot." >&2
    exit 1
fi

# Backup the volume (entire root directory including db, snapshot, etc.)
echo "Backing up QuestDB root directory..."
if [ -n "${SOURCE_DIR}" ]; then
    tar czf "${BACKUP_PATH}/questdb_data.tar.gz" -C "${SOURCE_DIR}" .
else
    docker run --rm \
        -v "${VOLUME_NAME}:/source:ro" \
        -v "$(cd "${BACKUP_PATH}" && pwd):/backup" \
        alpine:latest \
        sh -c "cd /source && tar czf /backup/questdb_data.tar.gz ."
fi

# Release checkpoint explicitly before reporting completion (trap remains active on failure)
release_checkpoint

# Get backup size
BACKUP_SIZE=$(du -h "${BACKUP_PATH}/questdb_data.tar.gz" | cut -f1)
echo "✓ Backup completed: ${BACKUP_PATH}/questdb_data.tar.gz (${BACKUP_SIZE})"

# Clean up old backups (keep last N days)
if [ -d "${BACKUP_DIR}" ]; then
    echo "Cleaning up backups older than ${RETENTION_DAYS} days..."
    find "${BACKUP_DIR}" -name "questdb_backup_*" -type d -mtime "+${RETENTION_DAYS}" -exec rm -rf {} + 2>/dev/null || true
    echo "✓ Cleanup completed"
fi

echo "=========================================="
echo "Backup completed successfully: $(date)"
echo "=========================================="
