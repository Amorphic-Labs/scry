# The install rehearsal's sandbox (rehearse.sh): Ubuntu 26.04 with systemd as PID 1, its own
# Docker daemon, the toolchains `just install-from-source` needs, and the harness stand-ins on
# PATH. It runs privileged, with no host mount and no published port.
FROM ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd

# The commit under test's rust-toolchain.toml channel and the repo's pinned just, zig and
# cargo-zigbuild.
ARG RUST_TOOLCHAIN
ARG JUST_VERSION
ARG ZIG_VERSION
ARG ZIGBUILD_VERSION

ENV container=docker DEBIAN_FRONTEND=noninteractive

# python3 reads Codex's config.toml for the codex stand-in; util-linux and e2fsprogs make the
# disk-full case's loop file system.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        systemd systemd-sysv dbus dbus-user-session docker.io docker-compose-v2 \
        build-essential pkg-config ca-certificates curl git jq openssl python3 \
        iproute2 util-linux e2fsprogs xz-utils \
    && rm -rf /var/lib/apt/lists/* \
    && curl -fsSL https://just.systems/install.sh | bash -s -- --tag "$JUST_VERSION" --to /usr/local/bin \
    && curl -fsSL "https://ziglang.org/download/$ZIG_VERSION/zig-$(uname -m)-linux-$ZIG_VERSION.tar.xz" \
        | tar -xJ -C /opt \
    && ln -s /opt/zig-*/zig /usr/local/bin/zig \
    && curl -fsSL "https://github.com/rust-cross/cargo-zigbuild/releases/download/v$ZIGBUILD_VERSION/cargo-zigbuild-$(uname -m)-unknown-linux-gnu.tar.xz" \
        | tar -xJ -C /usr/local/bin --strip-components=1 --wildcards '*/cargo-zigbuild'

# A privileged container shares the host's kernel, so sysctls, binfmt_misc and module loads made
# here change the host; getty has no console to run on.
RUN systemctl mask systemd-sysctl.service systemd-binfmt.service proc-sys-fs-binfmt_misc.automount \
        proc-sys-fs-binfmt_misc.mount systemd-modules-load.service getty@tty1.service

# The inner Docker keeps images in /var/lib/docker, a volume: the containerd image store would
# keep them in /var/lib/containerd, on the sandbox's own overlay, which overlayfs can't nest on.
RUN mkdir -p /etc/docker && echo '{"features": {"containerd-snapshotter": false}}' > /etc/docker/daemon.json

# The person who installs scry: a login user in the docker group, with linger on, so the user
# service starts at boot without a login.
RUN useradd --create-home --home-dir /srv/rehearsal --shell /bin/bash --groups docker rehearsal \
    && mkdir -p /var/lib/systemd/linger \
    && touch /var/lib/systemd/linger/rehearsal

USER rehearsal
WORKDIR /srv/rehearsal
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal \
        --default-toolchain "$RUST_TOOLCHAIN" --component clippy,rustfmt,rust-analyzer \
    && curl -fsSL https://vite.plus | VP_NODE_MANAGER=yes VP_SELF_SETUP_NO_MODIFY_PATH=1 bash \
    && printf '%s\n' '. "$HOME/.config/vite-plus/env"' 'PATH="$HOME/.local/bin:$PATH"' >> .profile
USER root

COPY bin/ /usr/local/bin/
COPY init.sh sandbox.sh stand-in.sh ROLLBACK.md /usr/local/lib/scry-rehearsal/
COPY settings/ /usr/local/lib/scry-rehearsal/settings/

STOPSIGNAL SIGRTMIN+3
CMD ["/usr/local/lib/scry-rehearsal/init.sh"]
