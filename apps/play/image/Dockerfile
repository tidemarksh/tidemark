# syntax=docker/dockerfile:1
# The editor's disk image, for a light machine (its kernel is the machine's own: no kernel, no boot loader here).
# Debian 13 with systemd, a developer's first tools, and Code OSS's server started as the user dev on port 8000; the
# network by DHCP on any card; nothing else at boot. Booting it is all the page does. Built by image/build.sh.

FROM debian:trixie AS system
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      systemd systemd-sysv systemd-resolved udev dbus iproute2 procps less \
      sudo git build-essential curl ca-certificates python3 \
 && apt-get clean && rm -rf /var/lib/apt/lists/*
ADD code-oss-server-linux-x64.tar.gz /opt/code-oss/
COPY <<EOF /etc/systemd/system/code-oss.service
[Unit]
Description=Code OSS's server, for the editor in the page
After=network.target

[Service]
User=dev
WorkingDirectory=/home/dev
ExecStart=/opt/code-oss/bin/code-server-oss --host 0.0.0.0 --port 8000 --without-connection-token --accept-server-license-terms
Restart=on-failure

[Install]
WantedBy=multi-user.target
EOF
COPY <<EOF /etc/systemd/network/80-dhcp.network
[Match]
Name=en* eth*

[Network]
DHCP=ipv4
EOF
# (the kernel mounts the root read-only: systemd mounts it again as fstab says)
COPY <<EOF /etc/fstab
/dev/vda1 / ext4 defaults,noatime 0 0
EOF
# dev: no password (nobody logs in), sudo without one
RUN useradd -m -s /bin/bash dev && passwd -l dev \
 && echo 'dev ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/dev && chmod 440 /etc/sudoers.d/dev \
 && systemctl enable code-oss systemd-networkd systemd-resolved \
 && systemctl disable apt-daily.timer apt-daily-upgrade.timer

# The disk: one partition, an ext4 file system of the system above, 16 GiB (sparse until written), as compressed qcow2.
FROM debian:trixie AS disk
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends e2fsprogs fdisk qemu-utils \
 && apt-get clean && rm -rf /var/lib/apt/lists/*
COPY --from=system / /rootfs
# (Docker puts its own over these three while the system is built)
RUN echo tidemark > /rootfs/etc/hostname \
 && printf '127.0.0.1 localhost\n127.0.1.1 tidemark\n' > /rootfs/etc/hosts \
 && ln -sf ../run/systemd/resolve/stub-resolv.conf /rootfs/etc/resolv.conf
RUN truncate -s 16G /disk.raw \
 && echo 'start=2048, type=83' | sfdisk -q --label dos /disk.raw \
 && mkfs.ext4 -q -L root -d /rootfs -E offset=1048576 /disk.raw $(( 16 * 1024 * 1024 - 1024 ))k \
 && qemu-img convert -c -O qcow2 /disk.raw /debian-13-code-x86_64.qcow2 \
 && rm /disk.raw

FROM scratch
COPY --from=disk /debian-13-code-x86_64.qcow2 /
