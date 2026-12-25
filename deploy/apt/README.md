# amlite apt repository (repo.aadityabhatia.com)

```
git tag v0.1.6 && git push --tags
  └─ GitHub Actions (.github/workflows/release.yml): clean Ubuntu 26.04 build → release assets
       (.deb, tarball, SHA256SUMS)
       └─ GitHub "release" webhook ──HTTPS + HMAC──▶ nginx /apt-hook ─▶ 127.0.0.1:3040 (hook)
            └─ update: download .deb, verify SHA256SUMS + package name/arch, reprepro includedeb,
               sign Release (InRelease + Release.gpg) ─▶ https://repo.aadityabhatia.com/apt
```

A systemd timer runs the same `update` every 10 minutes as a safety net (missed webhook).
The same `update` also publishes `typhon-gcs` from aadi121205/Typhon, pre-releases included. That repository has no
webhook, so a new Typhon release appears within about 10 minutes. The list of packages is at the top of `update`.
A manual build + `gh release upload` (what `scripts/*.sh` do) works too: the server doesn't care who built it.

## Encryption and trust
- Everything is served over HTTPS (Let's Encrypt, managed by certbot) and the apt metadata is GPG-signed
  (key `812D 2163 8D80 E985 BD04 3E99 5656 25AE 7750 2805`, ed25519, expires 2031-12-10).
- The signing-key passphrase and the webhook secret are encrypted at rest with `systemd-creds`
  (`/etc/amlite-repo/*.cred`) and only decrypted into the two service units (`LoadCredentialEncrypted=`).
  Caveat: the host key for that lives on the same disk (not encrypted media), so this protects against
  leaked backups and casual reads, not against root on the box.
- The webhook rejects anything without a valid `X-Hub-Signature-256` HMAC; services run as the unprivileged
  `amlite-repo` user with a locked-down systemd sandbox; downloads must match `SHA256SUMS`.

## Install on a client
```sh
sudo install -d -m 0755 /etc/apt/keyrings
sudo curl -fsSL https://repo.aadityabhatia.com/apt/amlite.gpg -o /etc/apt/keyrings/amlite.gpg
sudo tee /etc/apt/sources.list.d/amlite.sources >/dev/null <<'SRC'
Types: deb
URIs: https://repo.aadityabhatia.com/apt
Suites: stable
Components: main
Signed-By: /etc/apt/keyrings/amlite.gpg
SRC
sudo apt update && sudo apt install amlite
```
Check the key fingerprint above against `gpg --show-keys /etc/apt/keyrings/amlite.gpg`.

## Server layout
| What | Where |
|---|---|
| served repo | `/var/www/repo/apt` (nginx root of `repo.aadityabhatia.com`, `/apt/`) |
| reprepro config/db, gpg home | `/var/lib/amlite-repo` (user `amlite-repo`) |
| scripts | `/usr/local/lib/amlite-repo/{update,hook}` |
| units | `amlite-repo-hook.service`, `amlite-repo-update.service` + `.timer` |
| nginx | `/etc/nginx/snippets/amlite-hook.conf`, `conf.d/amlite-hook-zone.conf`, one `include` line in the vhost |

Operate: `systemctl status amlite-repo-hook`, `sudo systemctl start amlite-repo-update` (pull now),
`journalctl -u amlite-repo-hook -u amlite-repo-update`. Re-apply after editing these files: `sudo ./setup.sh`.

## Rotating the signing key
`/var/lib/amlite-repo/gnupg/openpgp-revocs.d/<fingerprint>.rev` holds the revocation certificate. To rotate:
remove `/var/lib/amlite-repo/fingerprint` and `gnupg/`, run `setup.sh` (it makes a new key), and have clients
re-fetch `amlite.gpg`.
