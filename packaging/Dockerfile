# syntax=docker/dockerfile:1
#
# Static k9rs image: build a musl binary, then copy it onto distroless/static,
# which has no shell, no package manager and runs as a non-root user.
#
# Build from the repository root:
#   docker build -f packaging/Dockerfile -t k9rs .
# Run (k9rs is a full-screen TUI, so a TTY is required):
#   docker run -it --rm \
#     -e KUBECONFIG=/home/nonroot/.kube/config \
#     -v "$HOME/.kube:/home/nonroot/.kube:ro" k9rs
#
# Not verified in CI yet: this file was written without a working Docker daemon.

ARG RUST_VERSION=1.95

FROM rust:${RUST_VERSION}-alpine AS build
# The alpine toolchain targets x86_64/aarch64-unknown-linux-musl natively, so the
# binary is static. The C toolchain is for the crates that compile C or assembly
# (ring, and the psm/stacker pair).
RUN apk add --no-cache build-base
WORKDIR /src
COPY . .
RUN cargo build --release --locked --package k9rs --bin k9rs \
 && cp target/release/k9rs /k9rs

FROM gcr.io/distroless/static:nonroot
COPY --from=build /k9rs /usr/local/bin/k9rs
# The licences travel with the binary.
COPY LICENSE-MIT UNLICENSE COPYING NOTICE LICENSE-APACHE THIRD-PARTY-LICENSES.md /usr/share/doc/k9rs/
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/k9rs"]
