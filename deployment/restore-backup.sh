#!/bin/bash
# Replaces the live database with a backup.
set -euo pipefail
umask 007

BACKUP=${1:?usage: grab-anything-restore <backup.db or backup.db.gz>}
DATA=/srv/grab-anything/data
DB=$DATA/grocery_list.db

[[ $EUID -eq 0 ]] || { echo "Run as root"; exit 1; }
[[ -f $BACKUP ]] || { echo "No such file: $BACKUP"; exit 1; }
exec 9>>/srv/grab-anything/releases/.lock
flock -n 9 || { echo "A deploy is running"; exit 1; }

# On a new server this file is ours, and the deploy user has to be able to open it. That user owns the
# directory, so do not write through a link left there.
chown -h --reference=/srv/grab-anything/releases /srv/grab-anything/releases/.lock

work=$(mktemp -d "$DATA/.restore.XXXXXX")
stopped= installed= saved=
# Losing the SSH connection must not skip this: ignored, a write to it just fails.
trap '' HUP PIPE
finish() {
    set +e
    # A second Ctrl-C must not cut the recovery short.
    trap '' INT TERM
    if [[ -n $stopped ]]; then
        if [[ -n $installed && -f $saved ]]; then
            systemctl stop grab-anything
            install_db "$saved" && echo "Put the previous database back"
        elif [[ -n $installed ]]; then
            echo "The backup is still in place. The files it replaced: ${saved:-none}"
        fi
        start_and_wait && echo "The backend is running" || echo "The backend is DOWN"
    fi
    rm -rf "$work"
}
trap finish EXIT
if [[ $BACKUP == *.gz ]]; then gunzip -c "$BACKUP" > "$work/new.db"; else cat "$BACKUP" > "$work/new.db"; fi
[[ $(sqlite3 "$work/new.db" 'PRAGMA integrity_check') == ok ]] || { echo "The backup is corrupt"; exit 1; }

# Above any number a device can have seen, so each one refetches its lists instead of skipping changes.
sqlite3 -bail "$work/new.db" "UPDATE lists SET compaction_floor = MAX(compaction_floor, $(date +%s%3N))"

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

stopped=1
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

installed=1
install_db "$work/new.db"
if start_and_wait; then
    stopped=
    echo "Restored $(sqlite3 "$DB" 'SELECT COUNT(*) FROM lists') lists from $BACKUP"
    exit 0
fi

echo "The backend did not start with the restored database"
exit 1
