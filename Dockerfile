# syntax=docker/dockerfile:1

# 1. Build the PWA
FROM node:25-alpine AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# 2. Build the server
FROM rust:1-slim-bookworm AS server
WORKDIR /src
COPY backend/Cargo.toml backend/Cargo.lock ./
COPY backend/src ./src
COPY backend/migrations ./migrations
COPY backend/assets ./assets
RUN cargo build --release --locked

# 3. Minimal runtime: no shell, no package manager, non-root
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=server /src/target/release/fiscenvo /app/fiscenvo
COPY --from=web /web/build /app/web
ENV WEB_DIR=/app/web \
    BIND_ADDR=0.0.0.0:8080
EXPOSE 8080
USER nonroot
ENTRYPOINT ["/app/fiscenvo"]
