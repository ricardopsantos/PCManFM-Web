# summary: Container image for PCManFM-Web — gunicorn serving server.py on port 9530 as uid 1000; WITH_OFFICE=0 builds it without LibreOffice.
# Pinned by digest (house hardening rule): bump deliberately.
FROM python:3.12-slim@sha256:a6e34c598f2467ed0e9a8d349809fcd8b5c603269512df273a0bb1784edc11b1
# Converters for previews and archives:
#   ffmpeg               video poster frames and conversion of videos browsers cannot play
#   unar                 RAR and 7z listing/extraction (free software, unlike unrar)
#   libreoffice-*-nogui  office documents -> PDF (headless, no X libraries); about 1 GB.
#                        Left out with --build-arg WITH_OFFICE=0 (a host with a small
#                        disk): the page then offers only the text view of a document.
#   fonts-*              metric-compatible fonts so converted pages lay out like the original
ARG WITH_OFFICE=1
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg unar \
    && if [ "$WITH_OFFICE" = "1" ]; then apt-get install -y --no-install-recommends \
        libreoffice-writer-nogui libreoffice-calc-nogui libreoffice-impress-nogui \
        fonts-liberation2 fonts-dejavu-core; fi \
    && rm -rf /var/lib/apt/lists/*
# exiftool edits photo metadata (orientation, capture date) without re-encoding
# the picture. Its own layer, so adding it did not re-download the 1 GB above.
RUN apt-get update && apt-get install -y --no-install-recommends libimage-exiftool-perl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt
COPY server.py index.html ./
COPY icons/*.png ./icons/
# uid/gid 1000 matches the host user, so files written to bind mounts keep host ownership.
RUN useradd --create-home --uid 1000 appuser && mkdir -p /app/config /app/state && chown -R appuser:appuser /app
USER appuser
EXPOSE 9530
# gthread: /api/raw holds a thread for a whole transfer, so streaming needs many threads.
CMD ["gunicorn", "--bind", "0.0.0.0:9530", "--workers", "2", "--worker-class", "gthread", "--threads", "16", "--timeout", "600", "--access-logfile", "-", "server:app"]
