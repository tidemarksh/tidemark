# syntax=docker/dockerfile:1
# Multi-architecture fast-boot Linux desktop image for tidemark.sh (x86_64, aarch64, riscv64).
#
# Key fast-boot optimizations:
#   - `disk.qcow2` is read lazily via HTTP Range requests, so installed developer tools cost 0 bytes at startup.
#   - `memory.zst` IS downloaded before resume, so heavy services (`code-oss.service`, `docker.service`) are NOT
#     running at suspend time: `docker.socket` activates Docker on first `docker` invocation, and `code-oss.service`
#     is started on demand when the user opens the Code OSS window.
#   - `prepare.sh` drops page caches (`echo 3 > /proc/sys/vm/drop_caches`) immediately before suspend.

FROM debian:trixie AS system
ARG TARGETARCH
ARG WITH_CODE_OSS=0

RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      systemd systemd-sysv systemd-resolved udev dbus iproute2 procps less \
      sudo git build-essential curl ca-certificates xz-utils jq vim nano tmux htop tree file zip unzip \
      netcat-openbsd openssh-client python3 python3-venv \
      rustc cargo golang-go \
      docker.io docker-cli iptables qemu-guest-agent \
 && apt-get clean && rm -rf /var/lib/apt/lists/*

# Node.js 24 on amd64/arm64 (Debian's nodejs package as fallback on riscv64)
ARG NODE=24.22.1
RUN case "$TARGETARCH" in \
      amd64) node_arch=x64 ;; \
      arm64) node_arch=arm64 ;; \
      *) node_arch="" ;; \
    esac; \
    if [ -n "$node_arch" ]; then \
      curl -fsSL "https://nodejs.org/dist/v$NODE/node-v$NODE-linux-$node_arch.tar.xz" \
        | tar -xJ -C /usr/local --strip-components=1; \
    else \
      apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends nodejs npm \
        && apt-get clean && rm -rf /var/lib/apt/lists/*; \
    fi

# Optional Code OSS server (x86_64; disabled at boot, started on-demand when Code OSS window opens)
COPY optional/ /tmp/optional/
RUN if [ "$WITH_CODE_OSS" = "1" ] && [ -f /tmp/optional/code-oss-server-linux-x64.tar.gz ]; then \
      mkdir -p /opt/code-oss && tar -xzf /tmp/optional/code-oss-server-linux-x64.tar.gz -C /opt/code-oss; \
    fi \
 && if [ -f /tmp/optional/nginx-alpine.tar ]; then \
      mkdir -p /opt/images && mv /tmp/optional/nginx-alpine.tar /opt/images/nginx-alpine.tar; \
    fi \
 && rm -rf /tmp/optional

COPY <<EOF /etc/systemd/system/code-oss.service
[Unit]
Description=Code OSS server (started on demand)
After=network.target

[Service]
User=dev
WorkingDirectory=/home/dev
ExecStart=/opt/code-oss/bin/code-server-oss --host 0.0.0.0 --port 8000 --without-connection-token --accept-server-license-terms
Restart=on-failure

[Install]
WantedBy=multi-user.target
EOF

# Load pre-saved nginx:alpine container image once during `prepare`, then clean up the tarball
COPY <<EOF /etc/systemd/system/images.service
[Unit]
Description=Preload container images once
After=docker.service
Requires=docker.service
ConditionPathExists=/opt/images/nginx-alpine.tar

[Service]
Type=oneshot
ExecStart=/usr/bin/docker load -i /opt/images/nginx-alpine.tar
ExecStartPost=/usr/bin/rm -f /opt/images/nginx-alpine.tar

[Install]
WantedBy=multi-user.target
EOF

# Lightweight native C multi-PTY / filesystem / telemetry helper daemon on :7681 (~40 KB binary, <1 MiB RSS)
COPY tidemark-agentd.c /tmp/tidemark-agentd.c
RUN gcc -O2 -Wall -Wextra -pthread -o /usr/local/bin/tidemark-agentd /tmp/tidemark-agentd.c -lutil \
 && strip /usr/local/bin/tidemark-agentd \
 && rm -f /tmp/tidemark-agentd.c
COPY <<EOF /etc/systemd/system/tidemark-agentd.service
[Unit]
Description=Tidemark desktop helper daemon
After=network.target

[Service]
Type=simple
ExecStart=/usr/local/bin/tidemark-agentd
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
EOF

COPY <<EOF /etc/systemd/network/80-dhcp.network
[Match]
Name=en* eth*

[Network]
DHCP=ipv4
EOF

# Autologin serial console on hvc0
COPY <<"EOF" /etc/systemd/system/serial-getty@hvc0.service.d/autologin.conf
[Service]
ExecStart=
ExecStart=-/sbin/agetty --autologin dev --noclear --keep-baud 115200,57600,38400,9600 - ${TERM}
EOF

COPY <<"EOF" /etc/sysctl.d/20-quiet-console.conf
kernel.printk = 3 4 1 3
EOF

COPY <<EOF /etc/fstab
/dev/vda1 / ext4 defaults,noatime 0 0
EOF

# User `dev` with passwordless sudo & docker group
RUN useradd -m -s /bin/bash -G docker -p '*' dev \
 && echo 'dev ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/dev && chmod 440 /etc/sudoers.d/dev \
 && systemctl enable tidemark-agentd docker.socket images systemd-networkd systemd-resolved \
 && systemctl disable docker.service containerd.service code-oss.service apt-daily.timer apt-daily-upgrade.timer || true

# Copy tutorial workspace for quick exploration
COPY --chown=dev:dev tutorial /home/dev/tutorial

# Clean bash prompt & welcome banner
COPY --chown=dev:dev <<"EOF" /home/dev/.bashrc
case $- in *i*) ;; *) return;; esac
export TERM="${TERM:-xterm-256color}"
export EDITOR=vim
HISTCONTROL=ignoreboth
HISTSIZE=2000
PS1='\[\e[38;5;73m\]dev\[\e[0m\]@\[\e[38;5;215m\]tidemark\[\e[0m\]:\[\e[38;5;110m\]\w\[\e[0m\]\$ '
alias ll='ls -la --color=auto'
alias ls='ls --color=auto'
EOF

# Build compressed ext4 qcow2 root disk (16 GiB sparse) on the host architecture for fast qemu-img compression
FROM --platform=$BUILDPLATFORM debian:trixie AS disk
ARG OUTPUT_NAME=debian-13-web-x86_64.qcow2
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends e2fsprogs fdisk qemu-utils \
 && apt-get clean && rm -rf /var/lib/apt/lists/*
COPY --from=system / /rootfs
RUN echo tidemark > /rootfs/etc/hostname \
 && printf '127.0.0.1 localhost\n127.0.1.1 tidemark\n' > /rootfs/etc/hosts \
 && ln -sf ../run/systemd/resolve/stub-resolv.conf /rootfs/etc/resolv.conf
RUN truncate -s 16G /disk.raw \
 && echo 'start=2048, type=83' | sfdisk -q --label dos /disk.raw \
 && mkfs.ext4 -q -L root -d /rootfs -E offset=1048576 /disk.raw $(( 16 * 1024 * 1024 - 1024 ))k \
 && qemu-img convert -c -O qcow2 /disk.raw "/$OUTPUT_NAME" \
 && rm /disk.raw

FROM scratch
ARG OUTPUT_NAME=debian-13-web-x86_64.qcow2
COPY --from=disk /${OUTPUT_NAME} /
