# PCManFM-Web keys and secrets

The full detail behind the security notes in the [README](../README.md).

PCManFM-Web asks for no API key to run, and by default it has no login of its own: a reverse proxy keeps strangers
out. Its optional built-in login is the one place it holds passwords, and only as hashes. What it holds or touches is
short:

| Item | What it is | Where it lives |
|---|---|---|
| Reverse-proxy login | What keeps strangers out by default. Not part of this app: Caddy basic auth, an SSO gateway, Tailscale, or a LAN-only bind. | In your proxy. |
| Built-in login users file (optional) | One `user:$argon2id$…` line per user, made with `pcmanfm-web hash-password`; the password itself is never stored. Off unless `PCMANFM_AUTH_FILE` is set. | Wherever `PCMANFM_AUTH_FILE` points; keep it readable only by the server's user. |
| Login session | A random token in the `pcmanfm_session` cookie (`HttpOnly`, `SameSite=Strict`, `Secure`), valid `PCMANFM_AUTH_SESSION_HOURS` (12). | In the server's memory only: a restart signs everyone out. |
| Encrypt passphrase | Typed in the page each time; never stored. A lost passphrase cannot be recovered. | Nowhere: the server keeps no key. |
| `config/folders.json` | The allowlist. Not a secret, but it decides what the server can touch. | The `config/` folder; the app never writes it. |

## Rules

- Keep the server on `127.0.0.1` (the default) and put an authenticating proxy in front of it. Do not publish the
  port. If you must reach it from another machine, use a VPN such as Tailscale.
- Set `PCMANFM_ALLOWED_HOSTS` to the name your proxy serves it under; other `Host` names are refused.
- Never put a password, token or key in `config/folders.json` or `config/features.yml`; neither has a field for one.
- With the built-in login on, a failed login is logged (without the password) and an address with
  `PCMANFM_AUTH_MAX_FAILURES` (5) failures in 15 minutes gets 429. Leave `PCMANFM_AUTH_SECURE_COOKIE` at 1 outside a
  plain-HTTP test.
- The denylist hides `.ssh`, `.gnupg`, `.env`, private keys and similar names everywhere, even in an allowed folder;
  extend it with `PCMANFM_DENY_GLOBS`.
- Refused requests are logged (`PCMANFM_DENY_LOG`) in a format the bundled fail2ban filter understands, so repeated
  probing can be banned.
