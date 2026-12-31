FROM rust:1.101.0-slim-trixie@sha256:80ef3a39857119e38e07dec5b547e64e0834a0454a94786fd3b4addf82d18f97 AS build

WORKDIR /build

# Build the dependencies in a layer of their own, so that they are cached.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs && cargo build --release --locked

COPY ca.crt ./
COPY src src
# Cargo rebuilds only files that are newer than its last build.
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd

ENV OTEL_SERVICE_NAME=users-api
ENV OTEL_EXPORTER_OTLP_ENDPOINT=http://signoz-otel-collector.zt.foreningenbs.no:4317

COPY --from=build /build/target/release/users-api /users-api

ARG BUILD_TIMESTAMP BUILD_COMMIT BUILD_URL
ENV BUILD_TIMESTAMP=$BUILD_TIMESTAMP BUILD_COMMIT=$BUILD_COMMIT BUILD_URL=$BUILD_URL

EXPOSE 8000
CMD ["/users-api"]
