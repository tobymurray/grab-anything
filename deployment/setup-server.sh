#!/bin/bash
# One-time server setup for CI deploys. Run as root from a copy of this directory:
#   sudo ./setup-server.sh "ssh-ed25519 AAAA... grab-anything-ci"
#
# Moves the app from the old ~/grab-anything install to /srv/grab-anything under its own
# user, and allows the given key to do one thing: hand a release to receive-release.sh.
# The old install is copied, not removed. Safe to run again (for example to change the key).
set -euo pipefail
cd "$(dirname "$0")"

KEY=${1:?usage: setup-server.sh "<public key>"}
OLD=/home/toby/grab-anything
ROOT=/srv/grab-anything
DEPLOYER=grab-anything-deploy
CADDYFILE=/etc/caddy/Caddyfile

[[ $EUID -eq 0 ]] || { echo "Run as root"; exit 1; }
[[ $KEY =~ ^ssh-ed25519\ [A-Za-z0-9+/=]+(\ [A-Za-z0-9@._-]+)?$ ]] || { echo "Expected one ssh-ed25519 public key"; exit 1; }
for tool in sqlite3 curl flock sudo gzip; do
    command -v $tool > /dev/null || { echo "Missing: $tool"; exit 1; }
done

id grab-anything &> /dev/null || useradd --system --home-dir $ROOT --shell /usr/sbin/nologin grab-anything
id $DEPLOYER &> /dev/null || useradd --system --create-home --home-dir /var/lib/$DEPLOYER --shell /bin/bash -G grab-anything $DEPLOYER

install -d -m 755 $ROOT
install -d -m 755 -o $DEPLOYER -g $DEPLOYER $ROOT/releases
install -d -m 2770 -o grab-anything -g grab-anything $ROOT/data $ROOT/data/backups $ROOT/data/backups/daily
# The deploy user swaps $ROOT/current, so it needs to write to the directory itself.
chown $DEPLOYER:$DEPLOYER $ROOT

install -m 755 receive-release.sh /usr/local/bin/grab-anything-receive-release
install -m 755 backup.sh /usr/local/bin/grab-anything-backup
install -m 755 restore-backup.sh /usr/local/bin/grab-anything-restore
install -m 644 grab-anything.service grab-anything-backup.service grab-anything-backup.timer /etc/systemd/system/
[[ -f /etc/grab-anything.env ]] || install -m 640 -g grab-anything grab-anything.env /etc/grab-anything.env

cat > /etc/sudoers.d/grab-anything-deploy.tmp << EOF
$DEPLOYER ALL=(root) NOPASSWD: /usr/bin/systemctl stop grab-anything, /usr/bin/systemctl start grab-anything
EOF
chmod 440 /etc/sudoers.d/grab-anything-deploy.tmp
visudo -cqf /etc/sudoers.d/grab-anything-deploy.tmp
mv /etc/sudoers.d/grab-anything-deploy.tmp /etc/sudoers.d/grab-anything-deploy

install -d -m 755 /var/lib/$DEPLOYER/.ssh
# Root owns the file, so a deploy cannot loosen its own key.
echo "restrict,command=\"/usr/local/bin/grab-anything-receive-release\" $KEY" > /var/lib/$DEPLOYER/.ssh/authorized_keys
chmod 644 /var/lib/$DEPLOYER/.ssh/authorized_keys
chown -R root:root /var/lib/$DEPLOYER

systemctl daemon-reload

if [[ ! -e $ROOT/current && -d $OLD ]]; then
    echo "Moving the existing install"
    systemctl stop grab-anything || true
    legacy=$ROOT/releases/00000000T000000-legacy
    mkdir -p $legacy
    install -m 755 $OLD/backend/grab-anything-backend $legacy/backend
    cp -r $OLD/frontend $legacy/frontend
    chmod -R go=rX $legacy/frontend
    chown -R $DEPLOYER:$DEPLOYER $legacy
    sqlite3 $OLD/data/grocery_list.db ".backup '$ROOT/data/grocery_list.db'"
    chown grab-anything:grab-anything $ROOT/data/grocery_list.db
    chmod 660 $ROOT/data/grocery_list.db
    ln -s $legacy $ROOT/current
    systemctl start grab-anything
fi
systemctl enable grab-anything
systemctl enable --now grab-anything-backup.timer
# Take one now, so a broken backup shows up here and not on the day it is needed.
if [[ -f $ROOT/data/grocery_list.db ]]; then
    systemctl start grab-anything-backup || { journalctl -u grab-anything-backup -n 20 --no-pager; exit 1; }
fi

if [[ -f $CADDYFILE ]] && grep -q "$OLD/frontend" $CADDYFILE; then
    cp $CADDYFILE $CADDYFILE.before-cd
    sed -i "s#$OLD/frontend#$ROOT/current/frontend#" $CADDYFILE
    if caddy validate --config $CADDYFILE &> /dev/null; then
        systemctl reload caddy
    else
        cp $CADDYFILE.before-cd $CADDYFILE
        echo "Caddyfile did not validate; restored it"
        exit 1
    fi
fi
unclaimed=
# sqlite3 would create a missing database, owned by root.
[[ ! -f $ROOT/data/grocery_list.db ]] || unclaimed=$(sqlite3 $ROOT/data/grocery_list.db "SELECT name FROM lists WHERE id NOT IN (SELECT list_id FROM share_tokens)" || true)
if [[ -n $unclaimed ]]; then
    echo "Before the first deploy, open each of these lists on a device that has it. No device can sync them afterwards:"
    echo "$unclaimed"
fi
echo "Ready for deploys"
