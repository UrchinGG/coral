FROM alpine:3.20
RUN apk add --no-cache wireguard-tools
HEALTHCHECK --interval=30s --timeout=5s CMD [ "$(wg show wg0 latest-handshakes | cut -f2)" -gt 0 ]
CMD ["sh", "-c", "wg-quick up wg0 && exec sleep infinity"]
