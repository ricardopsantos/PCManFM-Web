# PCManFM-Web extensions: optional features

Some features need another program or another service. They are the extension points of the app: each one is **off
by switch or by absence**, never an error.

## How a feature is decided

`config/features.yml` (or the file named by `PCMANFM_FEATURES`) gives each feature `true`, `false` or `auto`. A
missing file means everything is `auto`.

| Value | Meaning |
|---|---|
| `auto` (default) | on when the dependency answers |
| `true` | on when the dependency answers (same as auto, written down on purpose) |
| `false` | always hidden, whatever is installed |

A feature is **active** only when it is not switched off **and** its dependency is healthy. The server re-checks
optional services every `PCMANFM_HEALTH_SECONDS` (30) in a background thread and looks tools up live, so installing
`ffmpeg` or starting a service turns the feature on without a restart. `GET /api/version` returns `features`
(booleans the page uses) and `feature_status` (enabled, healthy, active and a reason). **Help > About** shows the
same table.

![About box](images/06-about.png)

## The features

| Name | Needs | When it is off |
|---|---|---|
| `encrypt` | the `pyrage` package (age passphrase files, `.tar.age`, the page asks for the passphrase) | Encrypt / Decrypt are greyed out |
| `office` | `soffice` (LibreOffice) | documents show a text view or a Download offer |
| `anydoc` | the `firecrawl-anydoc` package | no text fallback for documents |
| `unar` | `unar` and `lsar` | RAR / 7z cannot be listed or extracted |
| `video` | `ffmpeg`, `ffprobe` | no video posters or conversion |
| `heic` | `pillow-heif` | HEIC photos show as plain files |
| `exif` | `exiftool` | no lossless rotate, capture-date tools or full EXIF |

```yaml
# config/features.yml
encrypt: auto
```

## Adding a feature

1. Add its name to `FEATURE_NAMES` and a probe line to the health list in `src/api/pages.rs` (a `(name, ok, reason)` entry).
2. Guard the endpoint with `feature_status()[name]["active"]` and answer 501 with a plain sentence when it is off.
3. In `index.html`, read `feat.<name>` and either hide the menu item or disable it with a "not set up on this
   server" label.
4. Add its row to `FEATURE_LABELS` (About box) and to `config/features.yml.example`, and test both states in
   `tests/test_feature_switches.py`.
