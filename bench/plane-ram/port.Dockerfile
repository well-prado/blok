ARG BLOK_VERSION
FROM ghcr.io/well-prado/blokctl:${BLOK_VERSION} AS blok
FROM oven/bun:1.3-slim AS bun
FROM makeplane/plane-frontend:stable AS web
FROM makeplane/plane-admin:stable AS admin
# With python3, which the app's blok.json also enables.
FROM python:3.13-slim-trixie
COPY --from=blok /usr/local/bin/blokctl /usr/local/bin/blokctl
COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun
RUN useradd --create-home --uid 10001 blok && install -d -o blok -g blok /app
WORKDIR /app
COPY --from=web --chown=blok:blok /usr/share/caddy/html public
COPY --from=admin --chown=blok:blok /usr/share/caddy/html public
COPY --chown=blok:blok blok.json ./
COPY --chown=blok:blok lib lib
COPY --chown=blok:blok migrations migrations
COPY --chown=blok:blok nodes nodes
COPY --chown=blok:blok queries queries
COPY --chown=blok:blok schemas schemas
COPY --chown=blok:blok templates templates
COPY --chown=blok:blok workflows workflows
USER blok
ENV PORT=8080
ENTRYPOINT ["blokctl", "serve", "--host", "0.0.0.0", "--workers"]
