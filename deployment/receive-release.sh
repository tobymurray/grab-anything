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
stopped= switched=
# Losing the SSH connection must not skip this: ignored, a write to it just fails.
trap '' HUP PIPE
finish() {
    set +e
    # A second Ctrl-C must not cut the recovery short.
    trap '' INT TERM
    rm -rf "$staging"
    [[ -n $stopped ]] || return
    if [[ -n $switched ]]; then
        echo "Release $version did not come up; rolling back"
        sudo systemctl stop grab-anything
        # The new release may have migrated the schema, so the old binary gets the old database.
        if [[ -n $previous && -n $backup ]]; then
            chmod 660 "$backup" && rm -f "$DB"-{journal,wal,shm} && mv "$backup" "$DB"
        fi
        [[ -z $previous ]] || point_current_at "$previous"
    fi
    sudo systemctl start grab-anything
    [[ $(readlink "$ROOT/current") == "$release" ]] || rm -rf "$release"
    if curl -fs --max-time 2 --retry 10 --retry-connrefused --retry-delay 1 "$VERSIONS_URL" > /dev/null; then
        echo "Back on ${previous:-nothing}"
    else
        echo "The backend is DOWN"
    fi
}
trap finish EXIT
timeout 120 tar -xzf - --no-same-owner -C "$staging"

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

# As in restore-backup.sh, for when this copy goes back. A database from before this column still deploys.
stamp() {
    local columns
    columns=$(sqlite3 "$1" "SELECT group_concat(name) FROM pragma_table_info('lists')") || return 1
    [[ ,$columns, == *,compaction_floor,* ]] || return 0
    sqlite3 -bail "$1" "UPDATE lists SET compaction_floor = MAX(compaction_floor, $(date +%s%3N))"
}

previous=$(readlink "$ROOT/current" || true)
# A unique directory per deploy, so redeploying a commit never overwrites the running release.
release=$ROOT/releases/$(date -u +%Y%m%dT%H%M%S)-${version:0:12}
mv -T "$staging" "$release"

echo "Stopping the backend and backing up the database"
backup=
stopped=1
sudo systemctl stop grab-anything
if [[ -f $DB ]]; then
    backup=$BACKUPS/$(basename "$release").db
    if ! sqlite3 "$DB" ".backup '$backup'" || ! stamp "$backup"; then
        echo "Backup failed; keeping the current release"
        rm -f "$backup"
        exit 1
    fi
fi

switched=1
point_current_at "$release"
sudo systemctl start grab-anything || true

for _ in $(seq 30); do
    if curl -fs --max-time 2 "$VERSIONS_URL" | grep -q "\"$version\""; then
        stopped=
        echo "Running $version"
        # Names start with a UTC timestamp, so a plain sort is oldest first.
        find "$ROOT/releases" -mindepth 1 -maxdepth 1 -type d -name '2*' | sort | head -n -$KEEP | xargs -r rm -rf
        find "$BACKUPS" -name '2*.db' | sort | head -n -$KEEP | xargs -r rm -f
        exit 0
    fi
    sleep 1
done

exit 1
