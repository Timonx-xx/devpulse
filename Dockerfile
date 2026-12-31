# syntax=docker/dockerfile:1

ARG RUST_IMAGE=rust:1-bookworm
ARG RUNTIME_IMAGE=debian:bookworm-slim

FROM ${RUST_IMAGE} AS builder
WORKDIR /src

# 复制 workspace 清单与 hub 所需源码，保持 Cargo.lock 原样以支持 --locked 可复现构建
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY apps/desktop/src-tauri/Cargo.toml apps/desktop/src-tauri/build.rs ./apps/desktop/src-tauri/
COPY apps/desktop/src-tauri/src ./apps/desktop/src-tauri/src

# 同一 BuildKit builder 跨源码版本复用索引及包。离线模式缺包即失败。
# 兜底本机编译默认单并发（jobs=1, codegen-units=1）防小内存服务器 OOM/SIGKILL；CI 镜像构建可按需调高。
ARG CARGO_HTTP_TIMEOUT=30
ARG CARGO_NET_RETRY=3
ARG CARGO_NET_OFFLINE=false
ARG CARGO_BUILD_JOBS=1
ARG CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
ENV CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse \
    CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS} \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=${CARGO_PROFILE_RELEASE_CODEGEN_UNITS}
# 写入 /api/health 的 commit 与发布版本，用来核对正在运行的程序；放在构建前一行，提交变化时必定重新编译
ARG MIAOMO_BUILD_COMMIT=
ARG DEVPULSE_BUILD_COMMIT=
ARG MIAOMO_RELEASE_TAG=
ARG DEVPULSE_RELEASE_TAG=
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    cargo build --release --locked -p devpulse-hub

FROM ${RUNTIME_IMAGE} AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 devpulse \
    && useradd --uid 10001 --gid 10001 --home-dir /data --shell /usr/sbin/nologin --create-home devpulse

COPY --from=builder /src/target/release/devpulse-hub /usr/local/bin/devpulse-hub
RUN ln -sf /usr/local/bin/devpulse-hub /usr/local/bin/miaomo-hub

USER devpulse
WORKDIR /data
VOLUME ["/data"]

ENV DEVPULSE_HUB_LISTEN=0.0.0.0:7878 \
    DEVPULSE_HUB_DATA=/data

EXPOSE 7878

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/devpulse-hub", "--healthcheck"]

ENTRYPOINT ["/usr/local/bin/devpulse-hub"]
