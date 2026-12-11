#!/usr/bin/env bash
# Set up the amlite apt repository on repo.aadityabhatia.com. Run as root; safe to re-run.
#   sudo ./setup.sh
# Creates: system user amlite-repo, reprepro repo (served at https://repo.aadityabhatia.com/apt),
# a signing key (passphrase encrypted at rest with systemd-creds), a signed GitHub webhook receiver,
# and a 10-minute fallback timer. Existing site content and certificates are not touched.
set -euo pipefail
[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
SRC=$(cd "$(dirname "$0")" && pwd)
U=amlite-repo; BASE=/var/lib/amlite-repo; WEB=/var/www/repo/apt; CRED=/etc/amlite-repo
LIB=/usr/local/lib/amlite-repo; BACKUP=/root/amlite-repo-setup
VHOST=$(readlink -f /etc/nginx/sites-enabled/repo.aadityabhatia.com)
export DEBIAN_FRONTEND=noninteractive

apt-get update -qq
apt-get install -y -qq reprepro jq curl gnupg openssl python3 >/dev/null

id "$U" >/dev/null 2>&1 || useradd --system --home-dir "$BASE" --no-create-home --shell /usr/sbin/nologin "$U"
install -d -o "$U" -g "$U" -m 0750 "$BASE" "$BASE/conf"
install -d -o "$U" -g "$U" -m 0700 "$BASE/gnupg"
install -d -o "$U" -g "$U" -m 0755 "$WEB"
install -d -o root -g root -m 0700 "$CRED" "$BACKUP"
install -d -o root -g root -m 0755 "$LIB"
install -m 0755 -o root -g root "$SRC/update" "$LIB/update"
install -m 0755 -o root -g root "$SRC/hook"   "$LIB/hook"

# ── signing key: generated here, never leaves the server unencrypted ──
if [ ! -s "$BASE/fingerprint" ]; then
  pass=$(openssl rand -base64 36)
  printf %s "$pass" | systemd-creds encrypt --name=gpg-pass - "$CRED/gpg-pass.cred"
  printf %s "$pass" | install -m 0600 /dev/stdin "$BACKUP/gpg-pass.txt"
  printf %s "$pass" | runuser -u "$U" -- env GNUPGHOME="$BASE/gnupg" \
      gpg --batch --pinentry-mode loopback --passphrase-fd 0 \
      --quick-generate-key "amlite apt repository" ed25519 sign 5y
  fpr=$(runuser -u "$U" -- env GNUPGHOME="$BASE/gnupg" gpg --list-secret-keys --with-colons | awk -F: '/^fpr/{print $10; exit}')
  printf %s "$fpr" | install -m 0640 -o root -g "$U" /dev/stdin "$BASE/fingerprint"
  printf %s "$pass" | runuser -u "$U" -- env GNUPGHOME="$BASE/gnupg" \
      gpg --batch --pinentry-mode loopback --passphrase-fd 0 --export-secret-keys --armor "$fpr" > "$BACKUP/secret-key.asc"
  install -m 0600 "$BASE/gnupg/openpgp-revocs.d/$fpr.rev" "$BACKUP/revocation.rev"
  chmod 600 "$BACKUP"/*
fi
FPR=$(cat "$BASE/fingerprint")
runuser -u "$U" -- env GNUPGHOME="$BASE/gnupg" gpg --export "$FPR" > "$WEB/amlite.gpg"
runuser -u "$U" -- env GNUPGHOME="$BASE/gnupg" gpg --export --armor "$FPR" > "$WEB/amlite.asc"
chmod 644 "$WEB/amlite.gpg" "$WEB/amlite.asc"

# ── reprepro ──
cat > "$BASE/conf/distributions" <<DIST
Origin: amlite
Label: amlite
Suite: stable
Codename: stable
Architectures: amd64
Components: main
Description: amlite (Apple Music client for Linux) packages
DIST
printf 'outdir %s\n' "$WEB" > "$BASE/conf/options"
chown -R "$U:$U" "$BASE/conf"

# ── webhook secret (encrypted at rest; the plain copy goes in the root-only backup dir for GitHub) ──
if [ ! -s "$CRED/hook-secret.cred" ]; then
  s=$(openssl rand -hex 32)
  printf %s "$s" | systemd-creds encrypt --name=hook-secret - "$CRED/hook-secret.cred"
  printf %s "$s" | install -m 0600 /dev/stdin "$BACKUP/hook-secret.txt"
fi

# ── systemd ──
install -m 0644 "$SRC"/systemd/amlite-repo-* /etc/systemd/system/
systemctl daemon-reload

# ── nginx: add the webhook to the existing HTTPS server block; validate, roll back on failure ──
install -m 0644 "$SRC/nginx-zone.conf" /etc/nginx/conf.d/amlite-hook-zone.conf
install -d /etc/nginx/snippets
install -m 0644 "$SRC/nginx-hook.conf" /etc/nginx/snippets/amlite-hook.conf
if ! grep -q 'snippets/amlite-hook.conf' "$VHOST"; then
  cp -a "$VHOST" "$BACKUP/repo.aadityabhatia.com.vhost.orig"
  python3 - "$VHOST" <<'PY'
import sys
p = sys.argv[1]; s = open(p).read()
marker = "    autoindex_exact_size off;\n"
assert s.count(marker) == 1, "unexpected vhost layout; edit by hand"
open(p, "w").write(s.replace(marker, marker + "    include /etc/nginx/snippets/amlite-hook.conf;\n"))
PY
fi
if nginx -t 2>"$BACKUP/nginx-test.log"; then
  systemctl reload nginx
else
  cat "$BACKUP/nginx-test.log" >&2
  [ -f "$BACKUP/repo.aadityabhatia.com.vhost.orig" ] && cp -a "$BACKUP/repo.aadityabhatia.com.vhost.orig" "$VHOST"
  rm -f /etc/nginx/conf.d/amlite-hook-zone.conf /etc/nginx/snippets/amlite-hook.conf
  nginx -t && systemctl reload nginx
  echo "nginx config rejected; reverted. Nothing else changed in nginx." >&2; exit 1
fi

systemctl enable --now amlite-repo-hook.service amlite-repo-update.timer
systemctl start amlite-repo-update.service || true
echo "SETUP-OK fingerprint=$FPR"
