#!/bin/bash
# Install self-hosted UnTread static web client on Nginx (Wave 3, KB-02/KB-03).
# Coexists cleanly with legacy deploy/console-web/install.sh (sbot-console).
# Usage (as root on VPS after DNS A/AAAA record points to this host):
#   sudo bash deploy/console-web/install-ut-web.sh <host> [dist_dir]
# Example:
#   sudo bash deploy/console-web/install-ut-web.sh web.example.invalid /tmp/ut-web-dist
# Idempotent. Zero instance domains or credentials are stored in this script.
set -euo pipefail
cd "$(dirname "$0")"
[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 2; }

host=${1:?usage: install-ut-web.sh <host> [dist_dir]}
dist_dir=${2:-}
[[ $host =~ ^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$ ]] || { echo "bad host: $host" >&2; exit 2; }

web_root=/srv/www/ut-web
releases_dir="$web_root/releases"
current_link="$web_root/current"
site=/etc/nginx/sites-available/ut-web
enabled=/etc/nginx/sites-enabled/ut-web

install -d -m 0755 "$web_root" "$releases_dir" /var/lib/letsencrypt

# Optional atomic static release deployment from dist_dir (built locally or in CI, never on VPS)
if [ -n "$dist_dir" ]; then
  [ -f "$dist_dir/index.html" ] || { echo "dist_dir missing index.html: $dist_dir" >&2; exit 2; }
  stamp=$(date -u +%Y%m%dT%H%M%SZ)-$$
  rel="$releases_dir/$stamp"
  install -d -m 0755 "$rel"
  cp -a "$dist_dir/." "$rel/"
  chmod -R a+rX,go-w "$rel"
  ln -sfn "$rel" "$web_root/current.new"
  mv -Tf "$web_root/current.new" "$current_link"
  echo "deployed static bundle -> $rel"
elif [ ! -e "$current_link" ]; then
  placeholder="$releases_dir/bootstrap"
  install -d -m 0755 "$placeholder"
  ln -sfn "$placeholder" "$web_root/current.new"
  mv -Tf "$web_root/current.new" "$current_link"
fi

# 1) Port-80 bootstrap for Let's Encrypt webroot challenge when certificate is not yet present
if [ ! -f "/etc/letsencrypt/live/$host/fullchain.pem" ]; then
  sed -n '/^server {/,/^}/p' ut-web-nginx.conf | sed -n '1,/^}/p' | sed "s/__HOST__/$host/g" > "$site"
  ln -sf "$site" "$enabled"
  nginx -t && systemctl reload nginx
  certbot certonly --webroot -w /var/lib/letsencrypt -d "$host" --non-interactive --agree-tos --register-unsafely-without-email --keep-until-expiring
fi

# 2) Render full TLS + strict CSP site config
sed "s/__HOST__/$host/g" ut-web-nginx.conf > "$site"
ln -sf "$site" "$enabled"
nginx -t
systemctl reload nginx

cat <<MSG

Done: https://$host serves $current_link (Nginx site: $site; legacy sbot-console untouched).
- To deploy a new clients/web/dist build:
    sudo bash deploy/console-web/install-ut-web.sh $host /path/to/dist
- Static client connects to Hub strictly via paired Noise NK relay (wss:). Loopback RustFS S3 is never proxied.
MSG
