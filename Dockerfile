# syntax=docker/dockerfile:1
# Static musl build (Alpine) on a distroless static base, running as non-root.
# Builds for the platform it runs on.
# The default build includes every feature except pdf-render (which needs the Pdfium library).
#   docker build -t doc2md .
FROM rust:1.88-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock README.md ./
COPY src ./src
ARG FEATURES=""
RUN cargo build --release --locked ${FEATURES:+--features "$FEATURES"} \
 && mkdir -p /data

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /src/target/release/doc2md /doc2md
COPY --from=build --chown=65532:65532 /data /data
ENV DOC2MD_DATA_DIR=/data \
    DOC2MD_BIND=0.0.0.0:4242 \
    DOC2MD_LOG_FORMAT=json
VOLUME ["/data"]
EXPOSE 4242
USER 65532:65532
# Run with a read-only root filesystem: docker run --read-only -v doc2md-data:/data ...
ENTRYPOINT ["/doc2md"]
