FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY web web
COPY demo/verify.js demo/
RUN cargo build --release --locked -p custody-server -p custody-witness

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg && rm -rf /var/lib/apt/lists/*
RUN useradd --system --uid 10001 custody && install -d -o custody /var/lib/custody /var/lib/witness /public
COPY --from=build /src/target/release/custody-server /src/target/release/custody-witness /usr/local/bin/
USER custody
ENV CUSTODY_DATA=/var/lib/custody CUSTODY_LISTEN=0.0.0.0:8080
EXPOSE 8080
ENTRYPOINT ["custody-server"]
CMD ["serve"]
