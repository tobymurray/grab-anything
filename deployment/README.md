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

**Moving from the old install empties every device.** The app gets a new address, and browsers keep
storage per address: the lists, unsent edits **and access tokens** of the old address stay behind.
The lists stay on the server, but only a share link opens them again: **nobody can open a list that
has no working link**. So, in this order:

- **Before step 2**, open the app online on every device and check that its edits reach the others.
- **After step 2 and before step 3**, make a write link for every list with **Share**, on a device
  that has the list, and keep the links somewhere safe. Step 3 cuts the old app off from the server.
  Step 2 turns token checks on, so try another device if one cannot make the link. Check when the
  links expire: **Share** may limit them to seven days; **Access**, if the old app has it, offers
  "Never".
- **After the first deploy**, open each link on every device that should have the list. If a link
  has the form `/join/<token>`, change it to `/join#<token>` first; the new app only reads that.

1. Create a key: `ssh-keygen -t ed25519 -N '' -C grab-anything-ci -f ci-key`
2. Copy this directory to the server and run, as root,
   `./setup-server.sh "<contents of ci-key.pub>"`. It creates the users, the service and the daily
   backup, with token checks on. If there is an old `~/grab-anything` install, it copies that to
   `/srv/grab-anything`, runs it from there, and leaves the original in place. If it names lists
   that no device has a token for, open each on a device that has it, then make its link; no
   device can open them after step 3.
3. Point the names in `Caddyfile` at the server, install the file as `/etc/caddy/Caddyfile`, and run
   `systemctl reload caddy`; if the file has an error, that fails and Caddy keeps the old
   configuration. If Caddy serves other sites, add these blocks to the existing file instead.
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
`before-restore-<time>.db.raw` instead and are not put back.

Devices then refetch each list: items added since the backup disappear from them, while newer edits
to items that are in the backup stay on the device that has them. Lists and shares created since the
backup stop syncing; devices can still edit those lists, and nothing tells them that the edits stay
unsent. **Access revoked since the backup works again, so revoke it again.** Items deleted since
then come back, and so do lists, but a device that had already dropped such a list needs a share
link to open it.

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
applies when a failed deploy restores the previous release, and to going back to the old install.

Logs: `journalctl -u grab-anything`.
