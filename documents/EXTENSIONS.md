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

A feature is **active** only when it is not switched off **and** its dependency is there. Tools are looked up on the
`PATH` each time the page asks (`GET /api/version`), so installing `ffmpeg` turns the feature on without a restart.
`GET /api/version` returns `features` (booleans the page uses) and `feature_status` (enabled, healthy, active and a
reason). **Help > About** shows the same table.

A switch decides what the page offers. The server needs no switch to stay safe: a request that needs a tool that is
not installed answers 501 with a plain sentence ("… needs ffmpeg, which is not installed on this server").

![About box](images/06-about.png)

## The features

| Name | Needs | When it is off |
|---|---|---|
| `encrypt` | nothing, built in (`.crypt.tar`: AES-256-CBC + HMAC-SHA256, PBKDF2 600 000 rounds; older `.tar.age` files still decrypt; the page asks for the passphrase) | on unless switched off |
| `office` | `soffice` (LibreOffice) | documents show a text view or a Download offer |
| `anydoc` | nothing, built in | on unless switched off |
| `unar` | `unar` and `lsar` | RAR / 7z cannot be listed or extracted (ZIP and tar are built in) |
| `video` | `ffmpeg`, `ffprobe` | no video posters or conversion |
| `heic` | `heif-dec` (libheif-examples); rotating a HEIC also uses `heif-enc` | HEIC photos show as plain files |
| `exif` | `exiftool` | no lossless rotate, capture-date tools or full EXIF |

Two tools have no switch of their own: `cwebp` (webp) re-encodes a lossy WebP after it is turned, and `pdftotext`
(poppler-utils) lets Find Files (Advanced) search the text inside PDFs. Without `cwebp` turning a lossy WebP answers
501; without `pdftotext` the content filter passes over PDFs.

```yaml
# config/features.yml
encrypt: auto
```

## Adding a feature

1. Add its name to `FEATURE_NAMES` and a `(name, healthy, reason)` line to the health list of `version()` in
   `src/api/pages.rs`.
2. Run its tool through `media::run_tool` (or check for it the same way), so a server without it answers 501 with a
   plain sentence.
3. In `index.html`, read `feat.<name>` and either hide the menu item or disable it with a "not set up on this
   server" label.
4. Add its row to `FEATURE_LABELS` (About box) and to `config/features.yml.example`; the `r454_…` tests in
   `src/review_tests.rs` check that the example names every feature.
