FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY web web
COPY demo/verify.js demo/
RUN cargo build --release --locked -p custody-server -p custody-witness

# What writes out speech: whisper.cpp and its English model, both MIT.
FROM debian:bookworm-slim AS whisper
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates cmake curl g++ git make
COPY scripts/whisper.sh .
RUN ./whisper.sh /whisper v1.9.6 base.en

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg libgomp1 && rm -rf /var/lib/apt/lists/*
COPY --from=whisper /whisper/build/bin/whisper-cli /usr/local/bin/
COPY --from=whisper /whisper/models/ggml-base.en.bin /usr/local/share/custody/
RUN useradd --system --uid 10001 custody && install -d -o custody /var/lib/custody /var/lib/witness /public
COPY --from=build /src/target/release/custody-server /src/target/release/custody-witness /usr/local/bin/
USER custody
ENV CUSTODY_DATA=/var/lib/custody CUSTODY_LISTEN=0.0.0.0:8080 \
    CUSTODY_WHISPER=/usr/local/bin/whisper-cli CUSTODY_WHISPER_MODEL=/usr/local/share/custody/ggml-base.en.bin
EXPOSE 8080
ENTRYPOINT ["custody-server"]
CMD ["serve"]
