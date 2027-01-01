#!/usr/bin/env bash
# Harden a fresh Ubuntu 24.04 server. Safe to run again.
#
#   ssh user@host 'sudo bash -s' < deploy/harden.sh
#
# ADMIN_CIDR limits who may SSH in (default: the home LAN). Make sure the
# machine you run this from is inside it, or you lock yourself out.
set -euo pipefail

ADMIN_CIDR="${ADMIN_CIDR:-192.168.0.0/24}"
export DEBIAN_FRONTEND=noninteractive

echo "== packages"
apt-get update -q
apt-get upgrade -yq
apt-get install -yq ufw fail2ban unattended-upgrades

echo "== ssh: keys only, no root"
# sshd keeps the first value it reads, and this file sorts before
# 50-cloud-init.conf, which may turn passwords back on.
cat > /etc/ssh/sshd_config.d/10-hardening.conf <<'EOF'
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
PubkeyAuthentication yes
MaxAuthTries 3
EOF
sshd -t
systemctl reload ssh

echo "== firewall: deny in, SSH from $ADMIN_CIDR only"
ufw default deny incoming
ufw default allow outgoing
ufw allow from "$ADMIN_CIDR" to any port 22 proto tcp comment 'ssh from admin network'
ufw --force enable

echo "== fail2ban"
systemctl enable --now fail2ban

echo "== automatic security updates, reboot at 04:00 when needed"
cat > /etc/apt/apt.conf.d/20auto-upgrades <<'EOF'
APT::Periodic::Update-Package-Lists "1";
APT::Periodic::Unattended-Upgrade "1";
EOF
cat > /etc/apt/apt.conf.d/52sharesticky-reboot <<'EOF'
Unattended-Upgrade::Automatic-Reboot "true";
Unattended-Upgrade::Automatic-Reboot-Time "04:00";
EOF
systemctl enable --now unattended-upgrades

echo "== done"
ufw status verbose
