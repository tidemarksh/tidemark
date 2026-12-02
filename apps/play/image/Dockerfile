# syntax=docker/dockerfile:1
# The demos' machine, one for both demos: a disk image for a light machine (its kernel is the machine's own: no kernel,
# no boot loader here). Debian 13 with systemd; a developer's tools (Rust, Go, Python, Node.js, the coding agents) and
# Code OSS's server, started as the user dev on port 8000 with the languages' extensions, on the tutorial's folder
# (tutorial/: the same small web server in four languages, built once here); Docker with nginx's image (alpine), loaded
# on the first boot, and the guest agent (the page runs commands through it); the network by DHCP on any card; nothing
# else at boot. Built by image/build.sh.

FROM debian:trixie AS system
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      systemd systemd-sysv systemd-resolved udev dbus iproute2 procps less \
      sudo git build-essential curl ca-certificates xz-utils python3 python3-venv \
      rustc cargo rust-src golang-go \
      docker.io docker-cli iptables qemu-guest-agent \
 && apt-get clean && rm -rf /var/lib/apt/lists/*
# Node.js 24 (Debian's 20 is past its end of life), and the coding agents
ARG NODE=24.22.1
RUN curl -fsSL "https://nodejs.org/dist/v$NODE/node-v$NODE-linux-x64.tar.xz" | tar -xJ -C /usr/local --strip-components=1 \
 && npm install -g @anthropic-ai/claude-code @openai/codex @google/gemini-cli opencode-ai \
 && npm cache clean --force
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
# The console (the page's terminal): dev logged in at once, a shell when the page resumes the machine
COPY <<"EOF" /etc/systemd/system/serial-getty@hvc0.service.d/autologin.conf
[Service]
ExecStart=
ExecStart=-/sbin/agetty --autologin dev --noclear --keep-baud 115200,57600,38400,9600 - ${TERM}
EOF
# (the kernel's messages stay in its log, dmesg: only its errors come to the console)
COPY <<"EOF" /etc/sysctl.d/20-quiet-console.conf
kernel.printk = 3 4 1 3
EOF
# (the kernel mounts the root read-only: systemd mounts it again as fstab says)
COPY <<EOF /etc/fstab
/dev/vda1 / ext4 defaults,noatime 0 0
EOF
# dev: no password (nobody logs in; `*` matches none, and the account is not locked, which sudo would refuse), sudo
# without one, Docker's group; the editor's extensions (from Open VSX: Code OSS has no Marketplace), in dev's
# extensions of the server: the languages', and Claude Code's own
RUN useradd -m -s /bin/bash -G docker -p '*' dev \
 && for ext in rust-lang/rust-analyzer/linux-x64/0.4.3136 golang/Go/0.58.0 detachhead/basedpyright/1.40.2 \
      anthropic/claude-code/linux-x64/2.1.334; do \
      url=$(curl -fsSL "https://open-vsx.org/api/$ext" | python3 -c 'import json,sys; print(json.load(sys.stdin)["files"]["download"])'); \
      curl -fsSL -o /tmp/ext.vsix "$url"; \
      runuser -u dev -- /opt/code-oss/bin/code-server-oss --install-extension /tmp/ext.vsix; \
      rm /tmp/ext.vsix; \
    done \
 && echo 'dev ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/dev && chmod 440 /etc/sudoers.d/dev \
 && systemctl enable code-oss images docker systemd-networkd systemd-resolved \
 && systemctl disable apt-daily.timer apt-daily-upgrade.timer
# gopls, built by this Go (Go's extension asks to build again one built by another); the tutorial's folder, built once
# (the first build in the page is then short): Rust's build, Go's cache, Node.js's types for the editor; Claude Code's
# folder, which its extension expects
COPY --chown=dev:dev tutorial /home/dev/tutorial
RUN runuser -u dev -- sh -c 'GOTOOLCHAIN=local go install golang.org/x/tools/gopls@v0.20.0 && go clean -modcache' \
 && runuser -u dev -- sh -c 'cd /home/dev/tutorial/rust && cargo build -q' \
 && runuser -u dev -- sh -c 'cd /home/dev/tutorial/go && go build -o /dev/null .' \
 && runuser -u dev -- sh -c 'cd /home/dev/tutorial/node && npm install -s --no-fund --no-audit && npm cache clean --force' \
 && runuser -u dev -- mkdir -p /home/dev/.claude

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
 && qemu-img convert -c -O qcow2 /disk.raw /debian-13-demo-x86_64.qcow2 \
 && rm /disk.raw

FROM scratch
COPY --from=disk /debian-13-demo-x86_64.qcow2 /
