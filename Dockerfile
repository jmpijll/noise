FROM rust:1.94-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY assets/icon.svg assets/wordmark.svg assets/portraits.svg ./assets/
COPY assets/fonts/figtree ./assets/fonts/figtree/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release --bin noise-server --bin noise-probe && \
    cp target/release/noise-server target/release/noise-probe /usr/local/bin/

FROM build AS test
COPY tests ./tests
COPY examples ./examples
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo test --locked --all-targets

FROM debian:bookworm-slim AS probe
COPY --from=build /usr/local/bin/noise-probe /usr/local/bin/noise-probe
USER 10001:10001
ENTRYPOINT ["noise-probe"]

FROM debian:bookworm-slim AS shaper
RUN apt-get update && apt-get install -y --no-install-recommends iproute2 ethtool nftables && rm -rf /var/lib/apt/lists/*
ENTRYPOINT ["sh", "-ec"]

FROM build AS runtime-files
RUN set -eu; \
    exe=/usr/local/bin/noise-server; \
    install -d /runtime/usr/local/bin /runtime/usr/share/doc; \
    install -d -m 0750 -o 10001 -g 10001 /runtime/data; \
    install -d -m 1777 /runtime/tmp; \
    install -s "$exe" "/runtime$exe"; \
    ldd "$exe" > /tmp/noise-libraries; \
    if grep -q 'not found' /tmp/noise-libraries; then exit 1; fi; \
    awk '/=> \// {print $3} /^[[:space:]]*\// {print $1}' /tmp/noise-libraries | \
        xargs -r cp -L --parents -t /runtime; \
    cp -L --parents -t /runtime /usr/share/doc/libc6/copyright /usr/share/doc/libgcc-s1/copyright; \
    install -d /runtime/etc && printf 'hosts: files dns\n' > /runtime/etc/nsswitch.conf

FROM ubuntu:24.04 AS gpu
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg && rm -rf /var/lib/apt/lists/* \
    && install -d -m 0750 -o 10001 -g 10001 /data
COPY --from=runtime-files /runtime/usr/local/bin/noise-server /usr/local/bin/noise-server
ENV NOISE_RENDITION_FFMPEG=/usr/bin/ffmpeg NVIDIA_DRIVER_CAPABILITIES=compute,video,utility
USER 10001:10001
EXPOSE 47990/udp 47990/tcp
ENTRYPOINT ["/usr/local/bin/noise-server"]
HEALTHCHECK --interval=30s --timeout=8s --start-period=5s CMD ["/usr/local/bin/noise-server", "check", "/data/identity", "127.0.0.1:47990"]
CMD ["host", "/data/identity", "[::]:47990"]

FROM build AS codec-build
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release --bin noise-codec-probe && \
    install -s target/release/noise-codec-probe /usr/local/bin/noise-codec-probe

FROM gpu AS codec-probe
COPY --from=codec-build /usr/local/bin/noise-codec-probe /usr/local/bin/noise-codec-probe
HEALTHCHECK NONE
ENTRYPOINT ["/usr/local/bin/noise-codec-probe"]
CMD ["--help"]

FROM scratch AS relay
COPY --from=runtime-files /runtime/ /
USER 10001:10001
EXPOSE 47990/udp 47990/tcp
ENTRYPOINT ["/usr/local/bin/noise-server"]
ENV PATH=/usr/local/bin
HEALTHCHECK --interval=30s --timeout=8s --start-period=5s CMD ["/usr/local/bin/noise-server", "check", "/data/identity", "127.0.0.1:47990"]
CMD ["host", "/data/identity", "[::]:47990"]
