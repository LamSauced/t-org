# t-org server image: the web UI built in, data in /data.
#
#   docker build -t t-org .
#   docker run -d --name t-org -p 7700:7700 -v t-org-data:/data t-org
#   docker exec -it t-org t-org-server user add yourname --admin
#
# Build without the built-in embedding model (smaller, no 650 MB download):
#   docker build --build-arg FEATURES=slim -t t-org:slim .

# ---- web UI
FROM node:22-bookworm-slim AS ui
WORKDIR /src/ui
COPY ui/package.json ui/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY ui/ ./
RUN npm run build

# ---- server
FROM rust:1-bookworm AS build
ARG FEATURES=default
WORKDIR /src
COPY . .
COPY --from=ui /src/ui/dist ui/dist
# The repo's linker wrapper uses mold when present; the image doesn't have it.
ENV T_ORG_NO_MOLD=1
RUN if [ "$FEATURES" = slim ]; then flags="--no-default-features"; else flags=""; fi; \
    cargo build --release --locked -p t-org-server $flags \
    && cp target/release/t-org-server /usr/local/bin/t-org-server

# ---- runtime
FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home-dir /data --shell /usr/sbin/nologin t-org \
    && mkdir -p /data && chown t-org:t-org /data
COPY --from=build /usr/local/bin/t-org-server /usr/local/bin/t-org-server
USER t-org
ENV T_ORG_DATA_DIR=/data \
    T_ORG_BIND=0.0.0.0:7700 \
    RUST_LOG=info
VOLUME /data
EXPOSE 7700
ENTRYPOINT ["t-org-server"]
CMD ["serve"]
