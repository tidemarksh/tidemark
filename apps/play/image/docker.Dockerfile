# The Docker demo's machine: Debian 13 with Docker and the guest agent (the page runs `docker run` through it), and
# nginx's image (alpine), loaded into Docker on the first boot. `tidemark prepare` boots it until the image is
# loaded and suspends it there; the page resumes it. Written out as a disk image, as the editor's (Dockerfile).
FROM debian:trixie AS system
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      systemd systemd-sysv systemd-resolved udev dbus iproute2 procps less sudo ca-certificates \
      docker.io docker-cli iptables qemu-guest-agent \
 && apt-get clean && rm -rf /var/lib/apt/lists/*
COPY nginx-alpine.tar /opt/images/nginx-alpine.tar
COPY <<EOF /etc/systemd/system/images.service
[Unit]
Description=The demo's container images, loaded once
After=docker.service
Requires=docker.service
ConditionPathExists=/opt/images/nginx-alpine.tar

[Service]
Type=oneshot
ExecStart=/usr/bin/docker load -i /opt/images/nginx-alpine.tar
ExecStartPost=/usr/bin/rm /opt/images/nginx-alpine.tar

[Install]
WantedBy=multi-user.target
EOF
COPY <<EOF /etc/systemd/network/80-dhcp.network
[Match]
Name=en* eth*

[Network]
DHCP=ipv4
EOF
COPY <<EOF /etc/fstab
/dev/vda1 / ext4 defaults,noatime 0 0
EOF
RUN useradd -m -s /bin/bash -G docker dev && passwd -l dev \
 && echo 'dev ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/dev && chmod 440 /etc/sudoers.d/dev \
 && systemctl enable images docker systemd-networkd systemd-resolved \
 && systemctl disable apt-daily.timer apt-daily-upgrade.timer

FROM debian:trixie AS disk
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends e2fsprogs fdisk qemu-utils \
 && apt-get clean && rm -rf /var/lib/apt/lists/*
COPY --from=system / /rootfs
RUN echo tidemark > /rootfs/etc/hostname \
 && printf '127.0.0.1 localhost\n127.0.1.1 tidemark\n' > /rootfs/etc/hosts \
 && ln -sf ../run/systemd/resolve/stub-resolv.conf /rootfs/etc/resolv.conf
RUN truncate -s 8G /disk.raw \
 && echo 'start=2048, type=83' | sfdisk -q --label dos /disk.raw \
 && mkfs.ext4 -q -L root -d /rootfs -E offset=1048576 /disk.raw $(( 8 * 1024 * 1024 - 1024 ))k \
 && qemu-img convert -c -O qcow2 /disk.raw /debian-13-docker-x86_64.qcow2 \
 && rm /disk.raw

FROM scratch
COPY --from=disk /debian-13-docker-x86_64.qcow2 /
