#!/usr/bin/env bash
# Nightly backups of the ShareSticky database, and a pull-only account that
# lets one machine download them. Safe to run again.
#
#   ssh user@host 'sudo PULL_KEY="ssh-ed25519 AAAA... comment" bash -s' < deploy/install-backups.sh
#
# - sharesticky-backup.timer, 03:30 daily (before the 04:00 update reboots):
#   pg_dump, then a test restore into a scratch database; a dump that won't
#   restore is discarded and the run fails. 7 days are kept. A failure mails
#   root (info@ through msmtp).
# - sharesticky-pull: its only SSH key is forced to run sharesticky-backup-send,
#   which streams the newest dump (or, when asked for "sha256", its checksum
#   and file name). No shell, no forwarding, nothing else readable.
set -euo pipefail
: "${PULL_KEY:?set PULL_KEY to the public key of the pulling machine}"
DIR=/var/backups/sharesticky

echo "== accounts and folder"
id sharesticky-pull >/dev/null 2>&1 ||
  useradd --system --create-home --home-dir /var/lib/sharesticky-pull --shell /bin/sh sharesticky-pull
install -d -m 750 -o root -g sharesticky-pull "$DIR"

echo "== backup script"
cat > /usr/local/sbin/sharesticky-backup <<'EOF'
#!/usr/bin/env bash
# Dump the database, prove the dump restores, keep 7 days.
set -euo pipefail
DIR=/var/backups/sharesticky
STAMP=$(date -u +%Y%m%dT%H%M%SZ)
FILE="$DIR/sharesticky-$STAMP.dump"
CHECK=sharesticky_restore_check
cleanup() { sudo -u postgres dropdb --if-exists "$CHECK" >/dev/null 2>&1 || true; rm -f "$FILE.part"; }
trap cleanup EXIT

sudo -u postgres pg_dump --format=custom sharesticky > "$FILE.part"

# A backup is only a backup if it restores.
sudo -u postgres dropdb --if-exists "$CHECK"
sudo -u postgres createdb "$CHECK"
sudo -u postgres pg_restore --no-owner --exit-on-error --dbname "$CHECK" < "$FILE.part"
accounts=$(sudo -u postgres psql -tAd "$CHECK" -c "SELECT count(*) FROM accounts")

mv "$FILE.part" "$FILE"
chown root:sharesticky-pull "$FILE"
chmod 640 "$FILE"
(cd "$DIR" && sha256sum "$(basename "$FILE")" > latest.sha256.part && mv latest.sha256.part latest.sha256)
chown root:sharesticky-pull "$DIR/latest.sha256"; chmod 640 "$DIR/latest.sha256"
ln -sfn "$(basename "$FILE")" "$DIR/latest.dump"

find "$DIR" -name 'sharesticky-*.dump' -mtime +7 -delete
echo "backup ok: $(basename "$FILE"), $(stat -c %s "$FILE") bytes, restores with $accounts accounts"
EOF
chmod 750 /usr/local/sbin/sharesticky-backup

echo "== send script (the pull key's forced command)"
cat > /usr/local/bin/sharesticky-backup-send <<'EOF'
#!/bin/sh
# Forced command for sharesticky-pull: "sha256" prints the newest dump's
# checksum line; anything else streams the newest dump.
DIR=/var/backups/sharesticky
case "${SSH_ORIGINAL_COMMAND:-}" in
  sha256) exec cat "$DIR/latest.sha256" ;;
  *)      exec cat "$DIR/latest.dump" ;;
esac
EOF
chmod 755 /usr/local/bin/sharesticky-backup-send
install -d -m 700 -o sharesticky-pull -g sharesticky-pull /var/lib/sharesticky-pull/.ssh
printf 'restrict,command="/usr/local/bin/sharesticky-backup-send" %s\n' "$PULL_KEY" > /var/lib/sharesticky-pull/.ssh/authorized_keys
chown sharesticky-pull:sharesticky-pull /var/lib/sharesticky-pull/.ssh/authorized_keys
chmod 600 /var/lib/sharesticky-pull/.ssh/authorized_keys

echo "== timer"
cat > /etc/systemd/system/sharesticky-backup.service <<'EOF'
[Unit]
Description=Back up the ShareSticky database
After=postgresql.service
Requires=postgresql.service
OnFailure=sharesticky-backup-failed.service

[Service]
Type=oneshot
ExecStart=/usr/local/sbin/sharesticky-backup
EOF
cat > /etc/systemd/system/sharesticky-backup-failed.service <<'EOF'
[Unit]
Description=Mail root that the ShareSticky backup failed

[Service]
Type=oneshot
ExecStart=/bin/sh -c 'journalctl -u sharesticky-backup -n 40 --no-pager | mail -s "ShareSticky backup FAILED on %H" root'
EOF
cat > /etc/systemd/system/sharesticky-backup.timer <<'EOF'
[Unit]
Description=Nightly ShareSticky database backup

[Timer]
OnCalendar=*-*-* 03:30:00
Persistent=true

[Install]
WantedBy=timers.target
EOF
systemctl daemon-reload
systemctl enable -q --now sharesticky-backup.timer

echo "== first backup"
systemctl start sharesticky-backup.service
journalctl -u sharesticky-backup -n 1 --no-pager -o cat
