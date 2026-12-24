# Build from the repository root: docker build -f server/Dockerfile .
FROM rust:1-slim-trixie AS build
RUN apt-get update && apt-get install -y --no-install-recommends gcc g++ cmake make libc6-dev
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p echo-server

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 echo && mkdir /data && chown echo /data
COPY --from=build /src/target/release/echo-server /usr/local/bin/
USER echo
ENV ECHO_DATA=/data
VOLUME /data
EXPOSE 8080
ENTRYPOINT ["echo-server"]
CMD ["serve"]
