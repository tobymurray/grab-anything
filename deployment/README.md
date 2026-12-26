# Deployment

A push to `master` deploys once every CI job passes (`deploy` in
`.github/workflows/ci.yml`). It ships the frontend and the static backend binary that CI
built, over SSH, to `receive-release.sh` on the server, which:

1. stops the backend and backs up the database to `/srv/grab-anything/data/backups`;
2. switches `/srv/grab-anything/current` to the new release and starts it;
3. waits up to 30 s for `/api/versions` to report the new commit;
4. if it does not, restores the previous release **and** the database backup, and fails the job.

The last 5 releases and their backups are kept.

## One-time setup

Setup turns token checks on. A device that has a list but no token for it then stops syncing
that list without saying so. If the server was running with `BOOTSTRAP_AUTH=off`, then after
the first deploy open each shared list on one device and send a write link from **Access** to
the others. Opening it also sends the edits that were waiting on that device.

1. Create a key: `ssh-keygen -t ed25519 -N '' -C grab-anything-ci -f ci-key`
2. Copy this directory to the server and run, as root,
   `./setup-server.sh "<contents of ci-key.pub>"`. It copies the old
   `~/grab-anything` install to `/srv/grab-anything`, runs it as its own user, and turns
   token checks on. The old install is left in place. If it names lists that no device has a
   token for, open each on a device that has it before the first deploy; no device can sync
   them afterwards.
3. In the GitHub repository, create an environment `production`, limited to the `master`
   branch, with the secrets `DEPLOY_SSH_KEY` (contents of `ci-key`) and
   `DEPLOY_KNOWN_HOSTS` (output of `ssh-keyscan -t ed25519 <host>`, checked against the
   server's own `/etc/ssh/ssh_host_ed25519_key.pub`).
4. Delete `ci-key`, then set the repository variable `DEPLOY_HOST`. Deploys are skipped
   until it is set.

The key can only run `receive-release.sh`; it cannot open a shell. Changes to the files in
this directory are not deployed by CI: rerun `setup-server.sh` for the scripts and unit,
edit `/etc/grab-anything.env` for settings, and install `Caddyfile` by hand, because it
also serves other sites.

## Backups

`grab-anything-backup.timer` backs up the database every day at 03:30 server time to
`/srv/grab-anything/data/backups/daily/<time>.db.gz`, checks its integrity, and keeps the
last 30. `setup-server.sh` takes the first one. **They are on the same disk as the database,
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
`before-restore-<time>.db.raw` instead and are not put back. Devices then refetch each list: items added since the
backup disappear from them, while newer edits to items that are in the backup stay on the
device that has them. Lists and shares created since the backup stop syncing. **Access revoked since the backup works
again, so revoke it again**, and lists and items deleted since then come back.

## Roll back by hand

Revert the commit and push. To go back at once, as root:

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

Logs: `journalctl -u grab-anything`.
