#!/usr/bin/env bash
# Publish the ShareSticky API as https://api.sharesticky.com through the front
# web server (lib-server, Apache under Virtualmin). Safe to run again.
#
#   ssh user@lib-server 'sudo bash -s' < deploy/install-api-proxy.sh
#
# Writes its own site file, which Virtualmin doesn't manage. Port 80 answers
# ACME challenges and redirects everything else to HTTPS. The 443 block only
# switches on once the certificate exists (<IfFile>), so a first run before
# DNS exists is harmless. The certificate comes from certbot's webroot method
# and gets its own renewal timer, scoped to this name only, because Virtualmin
# masks certbot's global timer and renews its own certificates itself.
set -euo pipefail
NAME=api.sharesticky.com
UPSTREAM=http://192.168.0.111:8080
WEBROOT=/var/www/sharesticky-acme
LIVE=/etc/letsencrypt/live/$NAME

echo "== site"
install -d -m 755 "$WEBROOT"
cat > /etc/apache2/sites-available/sharesticky-api.conf <<EOF
# ShareSticky API -> the server VM. Installed by deploy/install-api-proxy.sh;
# not managed by Virtualmin.
<VirtualHost *:80>
    ServerName $NAME
    DocumentRoot $WEBROOT
    <Directory $WEBROOT>
        Require all granted
    </Directory>
    RewriteEngine on
    RewriteCond %{REQUEST_URI} !^/\.well-known/acme-challenge/
    RewriteRule ^ https://$NAME%{REQUEST_URI} [R=301,L]
    ErrorLog \${APACHE_LOG_DIR}/sharesticky-api_error.log
    CustomLog \${APACHE_LOG_DIR}/sharesticky-api_access.log combined
</VirtualHost>

<IfFile $LIVE/fullchain.pem>
<VirtualHost *:443>
    ServerName $NAME
    SSLEngine on
    SSLCertificateFile $LIVE/fullchain.pem
    SSLCertificateKeyFile $LIVE/privkey.pem
    SSLProtocol all -SSLv3 -TLSv1 -TLSv1.1
    ProxyPreserveHost On
    ProxyPass / $UPSTREAM/ timeout=30
    ProxyPassReverse / $UPSTREAM/
    RequestHeader set X-Forwarded-Proto "https"
    Header always set Strict-Transport-Security "max-age=31536000"
    ErrorLog \${APACHE_LOG_DIR}/sharesticky-api_error.log
    CustomLog \${APACHE_LOG_DIR}/sharesticky-api_access.log combined
</VirtualHost>
</IfFile>
EOF
a2ensite -q sharesticky-api
apache2ctl configtest
systemctl reload apache2

echo "== certificate"
if [ -f "$LIVE/fullchain.pem" ]; then
  echo "already have one for $NAME"
elif getent hosts "$NAME" >/dev/null; then
  certbot certonly --non-interactive --agree-tos --webroot -w "$WEBROOT" -d "$NAME" --cert-name "$NAME"
  apache2ctl configtest
  systemctl reload apache2
else
  echo "$NAME doesn't resolve yet: add the DNS record, then run this again"
fi

echo "== renewal timer (this certificate only)"
cat > /etc/systemd/system/sharesticky-api-cert.service <<EOF
[Unit]
Description=Renew the $NAME certificate

[Service]
Type=oneshot
ExecStart=/usr/bin/certbot renew --quiet --cert-name $NAME --deploy-hook "systemctl reload apache2"
EOF
cat > /etc/systemd/system/sharesticky-api-cert.timer <<'EOF'
[Unit]
Description=Twice-daily check to renew the ShareSticky API certificate

[Timer]
OnCalendar=*-*-* 04,16:17:00
RandomizedDelaySec=1h
Persistent=true

[Install]
WantedBy=timers.target
EOF
systemctl daemon-reload
systemctl enable -q --now sharesticky-api-cert.timer
echo "done"
