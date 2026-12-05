FROM rust:1.93-alpine AS builder

RUN apk add --no-cache musl-dev

WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY assets ./assets
COPY templates ./templates
COPY src ./src

RUN cargo build --release --locked

FROM alpine:3.21

RUN apk add --no-cache ca-certificates tzdata \
    && mkdir -p /var/log /output

ENV TZ=Europe/Amsterdam

COPY --from=builder /build/target/release/p1-meter-monitor /usr/local/bin/p1-meter-monitor

CMD ["p1-meter-monitor"]
