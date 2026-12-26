#!/bin/bash
# Daily database backup, run by grab-anything-backup.timer as the app's user.
# Safe while the backend is running.
set -euo pipefail

DB=/srv/grab-anything/data/grocery_list.db
DAILY=/srv/grab-anything/data/backups/daily
KEEP=30

# sqlite3 would create a missing database and back up nothing.
[[ -s $DB ]] || { echo "No database at $DB"; exit 1; }

partial=$(mktemp -d "$DAILY/.partial.XXXXXX")
trap 'rm -rf "$partial"' EXIT
name=$(date -u +%Y%m%dT%H%M%SZ).db

sqlite3 -cmd '.timeout 10000' "$DB" ".backup '$partial/$name'"
[[ $(sqlite3 "$partial/$name" 'PRAGMA integrity_check') == ok ]] || { echo "The backup is corrupt"; exit 1; }
lists=$(sqlite3 "$partial/$name" 'SELECT COUNT(*) FROM lists')
gzip "$partial/$name"
sync "$partial/$name.gz"
# Renamed only when complete, so anything named 2*.db.gz is a good backup.
mv "$partial/$name.gz" "$DAILY/$name.gz"

find "$DAILY" -name '2*.db.gz' | sort | head -n -$KEEP | xargs -r rm -f
echo "Backed up $lists lists to $DAILY/$name.gz"
