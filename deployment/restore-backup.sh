#!/bin/bash
# Replaces the live database with a backup. Run as root:
#   grab-anything-restore /srv/grab-anything/data/backups/daily/<time>.db.gz
# The current database is saved first, and put back if the backend does not start.
set -euo pipefail
umask 007

BACKUP=${1:?usage: grab-anything-restore <backup.db or backup.db.gz>}
DATA=/srv/grab-anything/data
DB=$DATA/grocery_list.db

[[ $EUID -eq 0 ]] || { echo "Run as root"; exit 1; }
[[ -f $BACKUP ]] || { echo "No such file: $BACKUP"; exit 1; }
exec 9>/srv/grab-anything/releases/.lock
flock -n 9 || { echo "A deploy is running"; exit 1; }

work=$(mktemp -d "$DATA/.restore.XXXXXX")
trap 'rm -rf "$work"' EXIT
if [[ $BACKUP == *.gz ]]; then gunzip -c "$BACKUP" > "$work/new.db"; else cat "$BACKUP" > "$work/new.db"; fi
[[ $(sqlite3 "$work/new.db" 'PRAGMA integrity_check') == ok ]] || { echo "The backup is corrupt"; exit 1; }

# Devices remember how far they have read each list. Moving the numbering past anything they
# can have seen makes each of them fetch the restored list instead of skipping changes.
sqlite3 -bail "$work/new.db" "
BEGIN;
UPDATE mutations SET list_seq = list_seq + 1000000;
UPDATE lists SET compaction_floor = MAX(compaction_floor + 1000000,
    COALESCE((SELECT MAX(list_seq) FROM mutations WHERE list_id = lists.id), 0));
COMMIT;"

install_db() {
    rm -f "$DB-journal" "$DB-wal" "$DB-shm"
    chown grab-anything:grab-anything "$1"
    chmod 660 "$1"
    mv "$1" "$DB"
}

start_and_wait() {
    systemctl start grab-anything || return 1
    for _ in $(seq 30); do
        curl -fs --max-time 2 http://127.0.0.1:5000/api/versions > /dev/null && return 0
        sleep 1
    done
    return 1
}

saved=
systemctl stop grab-anything
if [[ -f $DB ]]; then
    saved=$DATA/backups/before-restore-$(date -u +%Y%m%dT%H%M%SZ).db
    if ! sqlite3 "$DB" ".backup '$saved'"; then
        # A damaged database is a reason to restore, so keep the raw files instead of giving up.
        rm -f "$saved"
        saved=$saved.raw
        mkdir "$saved"
        cp -a "$DB"* "$saved/"
    fi
    echo "Saved the current database as $saved"
fi

install_db "$work/new.db"
if start_and_wait; then
    echo "Restored $(sqlite3 "$DB" 'SELECT COUNT(*) FROM lists') lists from $BACKUP"
    exit 0
fi

echo "The backend did not start with the restored database"
if [[ -f $saved ]]; then
    systemctl stop grab-anything || true
    cp "$saved" "$work/old.db"
    install_db "$work/old.db"
    systemctl start grab-anything
    echo "Put the previous database back"
fi
exit 1
