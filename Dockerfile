FROM rust:1-slim-trixie AS build
RUN apt-get update && apt-get install -y --no-install-recommends build-essential cmake
WORKDIR /src
COPY . .
ARG RUSTREAD_BUILD
RUN cargo build --locked --release

FROM debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 rustread \
    && install -d -o rustread /data
COPY --from=build /src/target/release/rustread /usr/local/bin/rustread
USER rustread
VOLUME /data
EXPOSE 7878
ENTRYPOINT ["rustread", "--host", "0.0.0.0", "--db", "/data/rustread.db", "--no-open"]
