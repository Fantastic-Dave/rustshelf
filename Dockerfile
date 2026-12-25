# Wraps the ready-made Linux program next to this file, and adds ffmpeg.
FROM alpine:3
RUN apk add --no-cache ffmpeg tzdata
COPY --chmod=755 rustshelf /usr/local/bin/rustshelf
RUN mkdir /data && chown 1000:1000 /data
ENV RUSTSHELF_DATA=/data
# Not root. docker-compose.yml can name another user.
USER 1000:1000
EXPOSE 13378
ENTRYPOINT ["rustshelf"]
CMD ["serve"]
