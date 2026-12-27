#!/bin/bash
# One-time server setup for CI deploys. Run as root from a copy of this directory:
#   sudo ./setup-server.sh "ssh-ed25519 AAAA... grab-anything-ci"
#
# Prepares /srv/grab-anything under its own user, and allows the given key to do one thing: hand a
# release to receive-release.sh. An old ~/grab-anything install is left alone; its database cannot be
# used here (see README.md). Safe to run again (for example to change the key).
set -euo pipefail
cd "$(dirname "$0")"

KEY=${1:?usage: setup-server.sh "<public key>"}
ROOT=/srv/grab-anything
DEPLOYER=grab-anything-deploy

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
systemctl enable grab-anything
systemctl enable --now grab-anything-backup.timer
# Take one now, so a broken backup shows up here and not on the day it is needed.
if [[ -f $ROOT/data/grocery_list.db ]]; then
    systemctl start grab-anything-backup || { journalctl -u grab-anything-backup -n 20 --no-pager; exit 1; }
fi

echo "Ready for deploys"
