ARG BLOKCTL_IMAGE=ghcr.io/well-prado/blokctl:3.0.0-beta.11
FROM ${BLOKCTL_IMAGE}
WORKDIR /app
COPY . .
CMD ["blokctl", "serve", "--port", "8080", "--workers"]
