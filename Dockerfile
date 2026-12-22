FROM rust:1-slim-bookworm AS build
WORKDIR /app
COPY . .
RUN cargo build --release

FROM debian:bookworm-slim
COPY --from=build /app/target/release/deliver-email /usr/local/bin/app
ENV APP_DATA=/data
RUN install -d -o 65534 -g 65534 /data
VOLUME ["/data"]
USER 65534:65534
CMD ["app", "serve"]
