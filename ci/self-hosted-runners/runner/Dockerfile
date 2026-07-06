# Ephemeral GitHub Actions runner for octans Linux GPU CI.
#
# Built on the CUDA devel image so wgpu/CUDA backends can compile *and* run.
# The NVIDIA userspace driver (libcuda, nvidia-smi) is injected at runtime by
# the container toolkit when the pod requests `nvidia.com/gpu`; we only ship
# the CUDA toolkit + a Vulkan loader here.
#
# Build & push (cluster must be able to pull this):
#   docker build -t ghcr.io/ilithebutterfly/octans-linux-gpu-runner:latest ci/self-hosted-runners/runner
#   docker push  ghcr.io/ilithebutterfly/octans-linux-gpu-runner:latest
ARG CUDA_TAG=12.4.1-devel-ubuntu22.04
FROM nvidia/cuda:${CUDA_TAG}

# "latest" resolves the newest release at build time. GitHub HARD-rejects
# deprecated runners ("cannot receive messages") before they can self-update, so
# never ship a stale pin — leave this as latest unless you must pin a version.
ARG RUNNER_VERSION=latest
ARG TARGETARCH=x64

ENV DEBIAN_FRONTEND=noninteractive \
    RUNNER_MANUALLY_TRAP_SIG=1 \
    ACTIONS_RUNNER_PRINT_LOG_TO_STDOUT=1 \
    RUSTUP_HOME=/opt/rust/rustup \
    CARGO_HOME=/opt/rust/cargo \
    PATH=/opt/rust/cargo/bin:/usr/local/nvidia/bin:${PATH}

# Build + runtime deps. vulkan loader/tools let wgpu pick the NVIDIA ICD that the
# container toolkit mounts; libssl/pkg-config/cmake cover typical Rust -sys crates.
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl git jq unzip tar sudo \
        build-essential pkg-config cmake libssl-dev \
        libvulkan1 vulkan-tools \
    && rm -rf /var/lib/apt/lists/*

# Non-root runner user (keeps us compatible with a restricted PodSecurity ns).
RUN useradd -m -u 1001 -s /bin/bash runner

# Rust toolchain, shared location, world-readable so the runner user can use it.
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
      | sh -s -- -y --profile minimal --default-toolchain stable \
                 --component rustfmt --component clippy \
    && chmod -R a+rwX /opt/rust

# Actions runner. Resolve "latest" via the releases redirect (no API rate limit).
WORKDIR /home/runner
RUN set -eux; \
    ver="${RUNNER_VERSION}"; \
    if [ "$ver" = "latest" ]; then \
      ver=$(curl -sIL -o /dev/null -w '%{url_effective}' \
            https://github.com/actions/runner/releases/latest | sed 's#.*/tag/v##'); \
    fi; \
    echo "installing actions runner v${ver}"; \
    curl -fsSL -o runner.tar.gz \
      "https://github.com/actions/runner/releases/download/v${ver}/actions-runner-linux-${TARGETARCH}-${ver}.tar.gz"; \
    tar xzf runner.tar.gz && rm runner.tar.gz; \
    ./bin/installdependencies.sh; \
    chown -R runner:runner /home/runner

COPY entrypoint.sh /entrypoint.sh
RUN chmod +x /entrypoint.sh

USER runner
ENTRYPOINT ["/entrypoint.sh"]
