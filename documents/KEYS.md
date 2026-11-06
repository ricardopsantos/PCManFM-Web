# PCManFM-Web keys and secrets

The full detail behind the security notes in the [README](../README.md).

PCManFM-Web has **no login and no passwords of its own**, and it asks for no API key to run. What it does hold or
touch is short:

| Item | What it is | Where it lives |
|---|---|---|
| Reverse-proxy login | The only thing that keeps strangers out. Not part of this app: Caddy basic auth, an SSO gateway, Tailscale, or a LAN-only bind. | In your proxy. |
| Encrypt passphrase | Typed in the page each time; never stored. A lost passphrase cannot be recovered. | Nowhere: the server keeps no key. |
| `config/folders.json` | The allowlist. Not a secret, but it decides what the server can touch. | The `config/` folder; the app never writes it. |

## Rules

- Keep the server on `127.0.0.1` (the default) and put an authenticating proxy in front of it. Do not publish the
  port. If you must reach it from another machine, use a VPN such as Tailscale.
- Set `PCMANFM_ALLOWED_HOSTS` to the name your proxy serves it under; other `Host` names are refused.
- Never put a password, token or key in `config/folders.json` or `config/features.yml`; neither has a field for one.
- The denylist hides `.ssh`, `.gnupg`, `.env`, private keys and similar names everywhere, even in an allowed folder;
  extend it with `PCMANFM_DENY_GLOBS`.
- Refused requests are logged (`PCMANFM_DENY_LOG`) in a format the bundled fail2ban filter understands, so repeated
  probing can be banned.
