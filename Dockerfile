FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --release --locked -p custody-server

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 custody && install -d -o custody /var/lib/custody
COPY --from=build /src/target/release/custody-server /usr/local/bin/
USER custody
ENV CUSTODY_DATA=/var/lib/custody CUSTODY_LISTEN=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["custody-server"]
CMD ["serve"]
