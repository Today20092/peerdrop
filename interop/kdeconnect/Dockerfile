FROM ubuntu:26.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends kdeconnect=25.12.3-0ubuntu1 dbus-x11 xvfb xauth && install -d -o ubuntu /bus
ENV LANG=C.UTF-8 DBUS_SESSION_BUS_ADDRESS=unix:path=/bus/session QT_QPA_PLATFORM=offscreen
USER ubuntu
WORKDIR /home/ubuntu
RUN mkdir -p Downloads .config && echo 'XDG_DOWNLOAD_DIR="$HOME/Downloads"' > .config/user-dirs.dirs
