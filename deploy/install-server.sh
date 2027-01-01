#!/usr/bin/env bash
# Install the ShareSticky server's runtime on a hardened Ubuntu 24.04 host
# (run deploy/harden.sh first). Safe to run again; keeps existing secrets.
#
#   ssh user@host 'sudo bash -s' < deploy/install-server.sh
#
# Sets up: Postgres with a peer-authenticated role, the sharesticky system
# user, /etc/sharesticky/env (root, 600), the systemd unit, msmtp for the
# host's own mail through SMTP2GO, and the sharesticky-secret helper that
# lets a person type secrets in without them touching files or chat.
# The binary itself comes from deploy/build-server.sh.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive

echo "== packages"
apt-get update -q
# msmtp-mta first, so nothing pulls in Postfix as the mail transport.
apt-get install -yq msmtp msmtp-mta
apt-get install -yq postgresql build-essential pkg-config curl bsd-mailx

echo "== user and database"
id sharesticky >/dev/null 2>&1 ||
  useradd --system --home-dir /var/lib/sharesticky --create-home --shell /usr/sbin/nologin sharesticky
sudo -u postgres psql -tAc "SELECT 1 FROM pg_roles WHERE rolname = 'sharesticky'" | grep -q 1 ||
  sudo -u postgres createuser sharesticky
sudo -u postgres psql -tAc "SELECT 1 FROM pg_database WHERE datname = 'sharesticky'" | grep -q 1 ||
  sudo -u postgres createdb --owner sharesticky sharesticky

echo "== /etc/sharesticky/env"
install -d -m 755 /etc/sharesticky
ENV=/etc/sharesticky/env
if [ ! -f "$ENV" ]; then
  (umask 077; cat > "$ENV") <<EOF
# ShareSticky server settings (see server/.env.example). Root-only.
# Set secrets with: sudo sharesticky-secret api-key
DATABASE_URL=postgres://sharesticky@localhost/sharesticky?host=/var/run/postgresql
SHARESTICKY_PEPPER=$(openssl rand -hex 32)
SHARESTICKY_BIND=127.0.0.1:8080
SHARESTICKY_EMAIL=smtp2go
SHARESTICKY_EMAIL_FROM="ShareSticky <noreply@sharesticky.com>"
SMTP2GO_API_KEY=
RUST_LOG=info
EOF
fi
chown root:root "$ENV"
chmod 600 "$ENV"

echo "== systemd unit"
cat > /etc/systemd/system/sharesticky-server.service <<'EOF'
[Unit]
Description=ShareSticky sharing server
After=network-online.target postgresql.service
Wants=network-online.target
Requires=postgresql.service

[Service]
User=sharesticky
Group=sharesticky
EnvironmentFile=/etc/sharesticky/env
ExecStart=/usr/local/bin/sharesticky-server
Restart=on-failure
RestartSec=5
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload

echo "== host mail: msmtp through SMTP2GO, root's mail to info@"
cat > /etc/aliases <<'EOF'
root: info@sharesticky.com
default: info@sharesticky.com
EOF
if [ ! -f /etc/msmtprc ]; then
  (umask 077; cat > /etc/msmtprc) <<'EOF'
# Set the SMTP user and password with: sudo sharesticky-secret smtp
defaults
auth           on
tls            on
tls_starttls   on
tls_trust_file /etc/ssl/certs/ca-certificates.crt
syslog         LOG_MAIL
aliases        /etc/aliases

account        smtp2go
host           mail.smtp2go.com
port           587
from           vm-alerts@sharesticky.com
# Mail from cron and mailx says it's from the local user; SMTP2GO only
# accepts our verified domain.
set_from_header on
user           UNSET
password       UNSET

account default : smtp2go
EOF
fi
chown root:root /etc/msmtprc
chmod 600 /etc/msmtprc
cat > /etc/apt/apt.conf.d/53sharesticky-mail <<'EOF'
Unattended-Upgrade::Mail "root";
Unattended-Upgrade::MailReport "only-on-error";
EOF

echo "== sharesticky-secret helper"
cat > /usr/local/sbin/sharesticky-secret <<'EOF'
#!/usr/bin/env bash
# Type a secret in without it touching a file you edit, the shell history or
# a chat.   sudo sharesticky-secret api-key | smtp
set -euo pipefail
[ "$(id -u)" = 0 ] || { echo "run it with sudo" >&2; exit 1; }
replace_line() { # file key value
  local tmp; tmp=$(mktemp)
  grep -v "^$2[[:space:]=]" "$1" > "$tmp" || true
  printf '%s\n' "$3" >> "$tmp"
  install -m 600 -o root -g root "$tmp" "$1"; rm -f "$tmp"
}
case "${1:-}" in
  api-key)
    read -rsp "SMTP2GO API key (typing is hidden): " key; echo
    [[ "$key" =~ ^api-[A-Za-z0-9]{16,}$ ]] || { echo "that doesn't look like an SMTP2GO API key (api-...)" >&2; exit 1; }
    replace_line /etc/sharesticky/env SMTP2GO_API_KEY "SMTP2GO_API_KEY=$key"
    systemctl enable -q sharesticky-server
    systemctl restart sharesticky-server
    echo "Saved. Server restarted: $(systemctl is-active sharesticky-server)"
    ;;
  smtp)
    read -rp  "SMTP2GO SMTP username: " user
    read -rsp "SMTP2GO SMTP password (typing is hidden): " pass; echo
    [ -n "$user" ] && [ -n "$pass" ] || { echo "both are needed" >&2; exit 1; }
    tmp=$(mktemp)
    # Values go through the environment: awk -v would eat backslashes.
    U="$user" P="$pass" awk '
      /^user[[:space:]]/     { print "user           " ENVIRON["U"]; next }
      /^password[[:space:]]/ { print "password       " ENVIRON["P"]; next }
      { print }' /etc/msmtprc > "$tmp"
    install -m 600 -o root -g root "$tmp" /etc/msmtprc; rm -f "$tmp"
    echo "Saved to /etc/msmtprc."
    ;;
  *) echo "usage: sudo sharesticky-secret api-key | smtp" >&2; exit 2 ;;
esac
EOF
chmod 750 /usr/local/sbin/sharesticky-secret

echo "== done"
if grep -q '^SMTP2GO_API_KEY=.\+' "$ENV" && [ -x /usr/local/bin/sharesticky-server ]; then
  systemctl enable -q sharesticky-server
  systemctl restart sharesticky-server
fi
echo "server: $(systemctl is-active sharesticky-server || true)"
