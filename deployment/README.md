# Deployment

A push to `master` deploys once every CI job passes (`deploy` in
`.github/workflows/ci.yml`). It ships the frontend and the static backend binary that CI
built, over SSH, to `receive-release.sh` on the server, which:

1. stops the backend and backs up the database to `/srv/grab-anything/data/backups`;
2. switches `/srv/grab-anything/current` to the new release and starts it;
3. waits up to 30 s for `/api/versions` to report the new commit;
4. if it does not, restores the previous release **and** the database backup, and fails the job.

CI then checks the public address. If only that fails, the job fails but the new release stays live.
The last 5 releases and their backups are kept.

## One-time setup

**Nothing moves over from an old `~/grab-anything` install.** Its database has a format that newer
releases cannot use, so the app starts empty. The setup leaves that directory as it is, and the old
app keeps running until the first deploy or a reboot stops it. Note down what you still need from
its lists before that.

1. Create a key: `ssh-keygen -t ed25519 -N '' -C grab-anything-ci -f ci-key`
2. Copy this directory to the server and run, as root,
   `./setup-server.sh "<contents of ci-key.pub>"`. It creates the users, the service and the daily
   backup, with token checks on.
3. Point the names in `Caddyfile` at the server, install the file as `/etc/caddy/Caddyfile`, and run
   `systemctl reload caddy`; if the file has an error, that fails and Caddy keeps the old
   configuration. If Caddy serves other sites, put these blocks in the existing file instead, in
   place of any older ones for this app.
4. In the GitHub repository, create an environment `production`, limited to the `master`
   branch, with the secrets `DEPLOY_SSH_KEY` (contents of `ci-key`) and
   `DEPLOY_KNOWN_HOSTS` (output of `ssh-keyscan -t ed25519 <host>`, checked against the
   server's own `/etc/ssh/ssh_host_ed25519_key.pub`).
5. Test the key: `ssh -i ci-key grab-anything-deploy@<host> < /dev/null` must fail with an error from
   `tar`, which means that it reached the script. If it says `Permission denied`, run
   `chmod 755 /var/lib/grab-anything-deploy` on the server: some systems create home directories
   that only their owner can enter, and root owns this one.
6. Delete `ci-key`, keep `ci-key.pub`, and set the repository variable `DEPLOY_HOST` to the same
   `<host>`. Deploys are skipped until it is set; the next push to `master` is the first.

The key can only run `receive-release.sh`; it cannot open a shell. Changes to the files in
this directory are not deployed by CI. For the scripts and units, rerun `setup-server.sh` with the
same public key; for settings, edit `/etc/grab-anything.env`. After either, run
`systemctl restart grab-anything`. Install `Caddyfile` as in step 3.

## Backups

`grab-anything-backup.timer` backs up the database every day at 03:30 server time to
`/srv/grab-anything/data/backups/daily/<time>.db.gz`, checks its integrity, and keeps the
last 30. It fails while there is no database yet. **They are on the same disk as the database,
so they cover mistakes and bad deploys, not a lost server.** Any file there named
`2*.db.gz` is complete, so copying that directory elsewhere is enough.

```bash
systemctl list-timers grab-anything-backup        # last and next run
journalctl -u grab-anything-backup                # results
sudo systemctl start grab-anything-backup         # back up now
sudo ls /srv/grab-anything/data/backups/daily
sudo grab-anything-restore /srv/grab-anything/data/backups/daily/<time>.db.gz
```

A restore saves the current database as `backups/before-restore-<time>.db` first, and puts it
back if the backend does not start. If the current database cannot be read, its files are kept in
`before-restore-<time>.db.raw` instead and are not put back.

Devices then refetch each list: items added since the backup disappear from them, while newer edits
to items that are in the backup stay on the device that has them. Lists and shares created since the
backup stop syncing; devices can still edit those lists, and nothing tells them that the edits stay
unsent. **Access revoked since the backup works again, so revoke it again.** Items deleted since
then come back, and so do lists, but a device that had already dropped such a list needs a share
link to open it.

## A database from before protocol version 3

Releases with `PROTOCOL_VERSION` 3 or higher cannot use the database of an older release, and
nothing converts it. **The deploy does not notice**: the backend starts, so the job succeeds, and
then every new list and every change is refused. The log says
`table mutations has no column named updated_at`. Start with an empty database instead. All lists
and share links are gone then; browsers discard what they stored as soon as they load the new app.

To see which format a database has, as root (`0` is the old one):

```bash
sqlite3 -readonly /srv/grab-anything/data/grocery_list.db \
  "SELECT COUNT(*) FROM pragma_table_info('mutations') WHERE name = 'updated_at'"
```

To move an old one away, as root and while no deploy is running:

```bash
curl -s http://127.0.0.1:5000/api/versions        # look at "protocol"
old=/srv/grab-anything/data/old-$(date -u +%Y%m%dT%H%M%S)
systemctl stop grab-anything && mkdir -m 700 "$old" &&
  mv /srv/grab-anything/data/grocery_list.db* "$old"/ && ls -l "$old"
```

The `*` also takes the `-wal`, `-shm` and `-journal` files, which belong to the database. Then:

- **If `protocol` was 3 or higher**, run `systemctl start grab-anything`. It creates a new database.
- **If it was lower**, do not start it: the old release would create a database in the old format
  again, and so would a reboot. Deploy the new release; that starts the backend. If that deploy
  fails, the old release is running again: before the next attempt, move the database away once
  more, whatever its format.

No restore or rollback crosses this change. A backup from before it restores without an error, and
then every change is refused again. An older release cannot read the newer log, and its app does not
work in a browser that has loaded the newer one.

## Roll back by hand

Revert the commit and push. To go back at once, as root (the next push to `master` deploys again):

```bash
ls /srv/grab-anything/releases
systemctl stop grab-anything
ln -sfn /srv/grab-anything/releases/<release> /srv/grab-anything/current
systemctl start grab-anything
```

If the newer release changed the schema, replace the last two commands with a restore of the
backup taken just before that release started, which is named after it:

```bash
ln -sfn /srv/grab-anything/releases/<release> /srv/grab-anything/current
grab-anything-restore /srv/grab-anything/data/backups/<newer release>.db
```

That discards every edit made since.

If the newer release raised `DB_VERSION` (`crates/frontend/src/db_service.rs`), the older app cannot
open the storage of a browser that already loaded the newer one, and does not work there. This also
applies when a failed deploy restores the previous release.

Logs: `journalctl -u grab-anything`.
