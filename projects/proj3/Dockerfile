FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo build --release --locked && rm -rf src
COPY src src
RUN touch src/main.rs src/lib.rs && cargo build --release --locked --bin isbd-server

FROM debian:bookworm-slim
COPY --from=build /src/target/release/isbd-server /usr/local/bin/isbd-server
ENV ISBD_DATA_DIR=/var/lib/isbd \
    ISBD_PORT=8080
VOLUME /var/lib/isbd
EXPOSE 8080
CMD ["isbd-server"]
