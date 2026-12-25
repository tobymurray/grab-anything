#!/bin/bash
# Installs a release tarball read from stdin, and rolls back if it does not come up.
#
# This is the forced command for the CI deploy key (see setup-server.sh), so it is the only
# thing that key can do. The tarball holds VERSION (a commit SHA), backend and frontend/.
set -euo pipefail
umask 022

ROOT=/srv/grab-anything
DB=$ROOT/data/grocery_list.db
BACKUPS=$ROOT/data/backups
VERSIONS_URL=http://127.0.0.1:5000/api/versions
KEEP=5

exec 9>"$ROOT/releases/.lock"
flock -n 9 || { echo "Another deploy is running"; exit 1; }

staging=$(mktemp -d "$ROOT/releases/.incoming.XXXXXX")
trap 'rm -rf "$staging"' EXIT
tar -xzf - --no-same-owner -C "$staging"

version=$(cat "$staging/VERSION")
[[ $version =~ ^[0-9a-f]{40}$ ]] || { echo "VERSION is not a commit SHA"; exit 1; }
[[ -f $staging/backend && -f $staging/frontend/index.html ]] || { echo "Incomplete release"; exit 1; }
[[ -z $(find "$staging" -type l) ]] || { echo "Release contains symlinks"; exit 1; }
chmod -R u=rwX,go=rX "$staging"
chmod 755 "$staging/backend"

point_current_at() {
    ln -sfn "$1" "$ROOT/current.new"
    mv -T "$ROOT/current.new" "$ROOT/current"
}

previous=$(readlink "$ROOT/current" || true)
# A unique directory per deploy, so redeploying a commit never overwrites the running release.
release=$ROOT/releases/$(date -u +%Y%m%dT%H%M%S)-${version:0:12}
mv -T "$staging" "$release"

echo "Stopping the backend and backing up the database"
sudo systemctl stop grab-anything
backup=
if [[ -f $DB ]]; then
    backup=$BACKUPS/$(basename "$release").db
    if ! sqlite3 "$DB" ".backup '$backup'"; then
        echo "Backup failed; keeping the current release"
        sudo systemctl start grab-anything
        rm -rf "$release"
        exit 1
    fi
fi

point_current_at "$release"
sudo systemctl start grab-anything || true

for _ in $(seq 30); do
    if curl -fs --max-time 2 "$VERSIONS_URL" | grep -q "\"$version\""; then
        echo "Running $version"
        # Names start with a UTC timestamp, so a plain sort is oldest first.
        find "$ROOT/releases" -mindepth 1 -maxdepth 1 -type d -name '2*' | sort | head -n -$KEEP | xargs -r rm -rf
        find "$BACKUPS" -name '2*.db' | sort | head -n -$KEEP | xargs -r rm -f
        exit 0
    fi
    sleep 1
done

echo "Release $version did not come up; rolling back"
sudo systemctl stop grab-anything || true
if [[ -n $previous ]]; then
    # The new release may have migrated the schema, so the old binary gets the old database.
    if [[ -n $backup ]]; then
        rm -f "$DB-wal" "$DB-shm"
        cat "$backup" > "$DB"
    fi
    point_current_at "$previous"
    sudo systemctl start grab-anything
    rm -rf "$release"
    echo "Rolled back to $previous"
fi
exit 1
