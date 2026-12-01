# The image holds a prebuilt static musl binary, so nothing is compiled here. Put the binary for each
# platform at dist/<arch>/tapas first (arch is amd64 or arm64), as .github/workflows/release.yml does.
FROM alpine:3.22

ARG TARGETARCH

# Both the MySQL and the Postgres driver are pure Rust with built-in TLS roots, so the binary needs no
# client libraries and one image serves both databases.
COPY --chmod=755 dist/${TARGETARCH}/tapas /usr/local/bin/tapas

RUN adduser -D -u 10001 tapas
USER tapas
WORKDIR /work

ENTRYPOINT ["tapas"]
