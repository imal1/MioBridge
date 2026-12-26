FROM ubuntu:24.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
  && apt-get install -y --no-install-recommends \
    ca-certificates dbus dbus-user-session systemd systemd-sysv passwd util-linux \
  && apt-get clean \
  && rm -rf /var/lib/apt/lists/*

RUN touch /etc/miobridge-disposable-systemd-test

STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
