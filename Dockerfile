# summary: Container image for PCManFM-Web 2.0 — builds the Rust backend, then runs it alone on port 9530 as uid 1000; WITH_OFFICE=0 builds it without LibreOffice.
# Both bases pinned by digest (house hardening rule): bump deliberately. Both are multi-arch (amd64 and arm64).
FROM rust:1-slim-trixie@sha256:3b199fd6db7d709274df56565b8f4003f9e30d7bfcff9d53148c86053b7855e2 AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked && strip target/release/pcmanfm-web

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
# Converters for previews and archives, all optional (the page hides what is missing; Help > About says why):
#   ffmpeg               video poster frames and conversion of videos browsers cannot play
#   unar                 RAR and 7z listing/extraction (free software, unlike unrar)
#   libreoffice-*-nogui  office documents -> PDF (headless, no X libraries); about 1 GB.
#                        Left out with --build-arg WITH_OFFICE=0 (a host with a small
#                        disk): the page then offers only the text view of a document.
#   fonts-*              metric-compatible fonts so converted pages lay out like the original
#   exiftool             photo metadata edits (orientation, capture date) without re-encoding
#   heif-dec/enc, cwebp  HEIC/AVIF decoding and the re-encode of a turned HEIC or lossy WebP
#   poppler-utils        pdftotext: the text inside PDFs for Find Files (Advanced)
#   curl                 the healthcheck
ARG WITH_OFFICE=1
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl ffmpeg unar \
        libimage-exiftool-perl libheif-examples libheif-plugin-libde265 libheif-plugin-dav1d libheif-plugin-x265 webp \
        poppler-utils \
    && if [ "$WITH_OFFICE" = "1" ]; then apt-get install -y --no-install-recommends \
        libreoffice-writer-nogui libreoffice-calc-nogui libreoffice-impress-nogui \
        fonts-liberation2 fonts-dejavu-core; fi \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=build /src/target/release/pcmanfm-web /app/pcmanfm-web
COPY index.html ./
COPY icons/*.png ./icons/
# uid/gid 1000 matches the host user, so files written to bind mounts keep host ownership.
RUN useradd --create-home --uid 1000 appuser && mkdir -p /app/config /app/state && chown -R appuser:appuser /app
USER appuser
ENV PCMANFM_HOST=0.0.0.0 PCMANFM_FRONTEND_DIR=/app PCMANFM_STATE=/app/state PCMANFM_CONFIG=/app/config/folders.json
EXPOSE 9530
HEALTHCHECK --interval=30s --timeout=5s --retries=3 --start-period=10s CMD curl -fsS -o /dev/null http://127.0.0.1:9530/health
CMD ["/app/pcmanfm-web"]
