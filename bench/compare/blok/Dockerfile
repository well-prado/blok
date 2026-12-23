ARG BLOKCTL_IMAGE=ghcr.io/well-prado/blokctl:3.0.0-beta.23
FROM ${BLOKCTL_IMAGE}
WORKDIR /app
COPY . .
CMD ["serve", "--host", "0.0.0.0", "--port", "8080", "--workers"]
