#!/usr/bin/env python3
"""DevPulse MacMini 性能与可用性看门狗（stdlib-only，Python 3.9+）。

功能概览：
1. 资源巡检：根分区可用空间、1m/5m/15m 负载与核数比、macOS 内存压力与 Swap、
   Hermesh worktree target/ 占用（区分已归档/活跃）、Git checkpoint 引用数、在跑构建进程。
2. 阈值告警：结构化写入日志（自动轮转）+ 经现有通知渠道提醒（默认 Hermesh 发给 Muse，
   辅以 macOS 通知中心与可选 Webhook，带按告警键冷却去重、恢复通知及 hermeshd 故障延迟补发）。
3. 磁盘自动清理（构建互斥保护）：
   - 清理前强制检查无 xcodebuild / cargo / rustc 正在运行，否则跳过本轮清理；
   - 看门狗负责：清理已归档会话（archived=1）worktree 的 target/、清理旧 checkpoint 引用；
   - Mole 负责：全路径调用 /opt/homebrew/bin/mo clean 与 mo optimize（严格白名单，绝不调用 mo purge）。
4. 负载持续超载自保护与自动恢复：
   - 连续 N 轮超载自动降低 ~/.cargo/config.toml 的 [build] jobs 并写 compile-pause.flag 暂停新编译，
     同时对在跑编译进程温和降优（renice + taskpolicy -b）；
   - 负载与内存回落至滞回阈值并持续 N 轮后自动恢复原 jobs 并解除暂停。
5. 服务健康自检与自恢复：
   - hermeshd（launchd daemon 状态 + unix socket + hermesh message contacts 探活），异常时受限流保护自动 kickstart/拉起；
   - SSH（127.0.0.1:22 TCP + SSH-2.0 banner 探活），异常时尝试非交互 sudo -n 恢复，失败立即高优告警；
   - Tailscale（如已安装）辅助检查；
   - pmset 只读核查（绝不擅自改系统电源设置），输出需管理员密码执行的建议命令清单。
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime
import fcntl
import json
import os
import re
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Sequence, Set, Tuple

ALLOWED_MOLE_SUBCOMMANDS = frozenset({"clean", "optimize"})
FORBIDDEN_MOLE_SUBCOMMANDS = frozenset({"purge"})
DEFAULT_SAFE_PATH = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
BUILD_PROCESS_NAMES = ("xcodebuild", "cargo", "rustc")
THROTTLE_PROCESS_NAMES = ("cargo", "rustc", "xcodebuild", "swift-frontend", "swiftc", "cc1", "ld")


def now_ts() -> float:
    return time.time()


def iso_now(ts: Optional[float] = None) -> str:
    dt = datetime.datetime.fromtimestamp(ts if ts is not None else now_ts()).astimezone()
    return dt.isoformat(timespec="seconds")


def expand_path(raw: str) -> Path:
    return Path(os.path.expandvars(os.path.expanduser(raw)))


def parse_env_file(path: Path) -> Dict[str, str]:
    values: Dict[str, str] = {}
    if not path.is_file():
        return values
    for raw_line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("export "):
            line = line[len("export ") :].strip()
        if "=" not in line:
            continue
        key, val = line.split("=", 1)
        key = key.strip()
        val = val.strip()
        if len(val) >= 2 and ((val[0] == val[-1] == '"') or (val[0] == val[-1] == "'")):
            val = val[1:-1]
        values[key] = val
    return values


def atomic_write_text(path: Path, content: str, mode: Optional[int] = None) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=str(path.parent))
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(content)
            fh.flush()
            os.fsync(fh.fileno())
        if mode is not None:
            os.chmod(tmp_path, mode)
        os.replace(tmp_path, path)
    except Exception:
        try:
            tmp_path.unlink(missing_ok=True)
        except OSError:
            pass
        raise


def atomic_write_json(path: Path, payload: Any) -> None:
    atomic_write_text(path, json.dumps(payload, ensure_ascii=False, indent=2, sort_keys=True) + "\n")


def read_json_file(path: Path, default: Any) -> Any:
    if not path.is_file():
        return default
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return default


def rotate_log_if_needed(path: Path, max_bytes: int = 10 * 1024 * 1024, backups: int = 3) -> None:
    try:
        if not path.exists() or path.stat().st_size < max_bytes:
            return
        for idx in range(backups, 0, -1):
            src = path.with_name(f"{path.name}.{idx}")
            dst = path.with_name(f"{path.name}.{idx + 1}")
            if idx == backups and src.exists():
                src.unlink(missing_ok=True)
            elif src.exists():
                src.rename(dst)
        path.rename(path.with_name(f"{path.name}.1"))
    except OSError:
        pass


def append_log(path: Path, line: str, max_bytes: int = 10 * 1024 * 1024) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    rotate_log_if_needed(path, max_bytes=max_bytes)
    with path.open("a", encoding="utf-8") as fh:
        fh.write(line.rstrip("\n") + "\n")


def safe_run(
    cmd: Sequence[str],
    *,
    timeout: int = 15,
    cwd: Optional[str] = None,
    env: Optional[Dict[str, str]] = None,
    input_text: Optional[str] = None,
) -> Tuple[int, str, str]:
    try:
        proc = subprocess.run(
            list(cmd),
            input=input_text,
            stdin=None if input_text is not None else subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
            cwd=cwd,
            env=env,
        )
        return proc.returncode, proc.stdout, proc.stderr
    except subprocess.TimeoutExpired as exc:
        out = exc.stdout.decode("utf-8", errors="replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        err = exc.stderr.decode("utf-8", errors="replace") if isinstance(exc.stderr, bytes) else (exc.stderr or "")
        return 124, out, (err + f"\n[timeout after {timeout}s]").strip()
    except FileNotFoundError as exc:
        return 127, "", str(exc)
    except OSError as exc:
        return 126, "", str(exc)


@dataclasses.dataclass
class WatchdogConfig:
    config_file: Path
    log_dir: Path
    state_dir: Path
    cargo_config: Path
    hermesh_dir: Path
    dev_root: Path
    git_repos: List[Path]
    mo_bin: str
    mo_subcommands: List[str]
    hermesh_bin: str
    tailscale_bin: str
    safe_path: str
    notify_hermesh_to: str
    webhook_url: str
    enable_osascript_notify: bool
    disk_warn_gib: float
    disk_crit_gib: float
    target_total_warn_gib: float
    archived_target_clean_gib: float
    checkpoint_clean_min: int
    checkpoint_orphan_days: int
    checkpoint_active_max_days: int
    checkpoint_active_keep_latest: int
    load_warn_ratio: float
    load_crit_ratio: float
    load_recover_ratio: float
    mem_free_warn_pct: float
    mem_free_crit_pct: float
    mem_free_recover_pct: float
    overload_ticks: int
    recover_ticks: int
    throttle_cargo_jobs: int
    pause_ttl_sec: int
    alert_cooldown_sec: int
    mole_cooldown_sec: int
    mole_timeout_sec: int
    restart_window_sec: int
    max_restarts_per_window: int
    ssh_host: str
    ssh_port: int
    ssh_try_sudo_n: bool
    check_tailscale: bool
    hermesh_service_label: str
    hermesh_app_path: str
    tailscale_app_path: str

    @property
    def watchdog_log(self) -> Path:
        return self.log_dir / "watchdog.log"

    @property
    def alerts_log(self) -> Path:
        return self.log_dir / "alerts.log"

    @property
    def status_file(self) -> Path:
        return self.state_dir / "status.json"

    @property
    def overload_state_file(self) -> Path:
        return self.state_dir / "overload-state.json"

    @property
    def pause_flag_file(self) -> Path:
        return self.state_dir / "compile-pause.flag"

    @property
    def jobs_override_file(self) -> Path:
        return self.state_dir / "compile-jobs.override"

    @property
    def alert_state_file(self) -> Path:
        return self.state_dir / "alert-state.json"

    @property
    def pending_alerts_file(self) -> Path:
        return self.state_dir / "pending-alerts.json"

    @property
    def service_state_file(self) -> Path:
        return self.state_dir / "service-state.json"

    @property
    def mole_state_file(self) -> Path:
        return self.state_dir / "mole-state.json"

    @property
    def lock_file(self) -> Path:
        return self.state_dir / "watchdog.lock"

    def subprocess_env(self) -> Dict[str, str]:
        env = os.environ.copy()
        env["PATH"] = self.safe_path
        env.setdefault("HOME", str(Path.home()))
        return env

    @classmethod
    def load(cls, config_path: Optional[Path] = None) -> "WatchdogConfig":
        cfg_file = config_path or expand_path(
            os.environ.get("DEVPULSE_WATCHDOG_CONFIG", "~/.config/devpulse-watchdog/watchdog.env")
        )
        file_vals = parse_env_file(cfg_file)

        def get(key: str, default: str) -> str:
            if key in os.environ and os.environ[key] != "":
                return os.environ[key]
            if key in file_vals and file_vals[key] != "":
                return file_vals[key]
            return default

        def get_float(key: str, default: float) -> float:
            try:
                return float(get(key, str(default)))
            except ValueError:
                return default

        def get_int(key: str, default: int) -> int:
            try:
                return int(get(key, str(default)))
            except ValueError:
                return default

        def get_bool(key: str, default: bool) -> bool:
            raw = get(key, "1" if default else "0").strip().lower()
            return raw in ("1", "true", "yes", "on")

        raw_repos = get("WATCHDOG_GIT_REPOS", "")
        git_repos = [expand_path(p.strip()) for p in raw_repos.split(":") if p.strip()]

        raw_mo_cmds = get("WATCHDOG_MOLE_SUBCOMMANDS", "clean,optimize")
        mo_subcommands = [c.strip().lower() for c in raw_mo_cmds.split(",") if c.strip()]
        validate_mole_subcommands(mo_subcommands)

        return cls(
            config_file=cfg_file,
            log_dir=expand_path(get("WATCHDOG_LOG_DIR", "~/Library/Logs/devpulse-watchdog")),
            state_dir=expand_path(get("WATCHDOG_STATE_DIR", "~/.local/state/devpulse-watchdog")),
            cargo_config=expand_path(get("WATCHDOG_CARGO_CONFIG", "~/.cargo/config.toml")),
            hermesh_dir=expand_path(get("WATCHDOG_HERMESH_DIR", "~/Library/Application Support/Hermesh")),
            dev_root=expand_path(get("WATCHDOG_DEV_ROOT", "~/dev")),
            git_repos=git_repos,
            mo_bin=get("WATCHDOG_MO_BIN", "/opt/homebrew/bin/mo"),
            mo_subcommands=mo_subcommands,
            hermesh_bin=get("WATCHDOG_HERMESH_BIN", "/Applications/Hermesh.app/Contents/Helpers/hermesh"),
            tailscale_bin=get("WATCHDOG_TAILSCALE_BIN", "/Applications/Tailscale.app/Contents/MacOS/Tailscale"),
            safe_path=get("WATCHDOG_PATH", DEFAULT_SAFE_PATH),
            notify_hermesh_to=get("WATCHDOG_NOTIFY_HERMESH_TO", "Muse"),
            webhook_url=get("WATCHDOG_WEBHOOK_URL", ""),
            enable_osascript_notify=get_bool("WATCHDOG_ENABLE_OSASCRIPT_NOTIFY", True),
            disk_warn_gib=get_float("WATCHDOG_DISK_WARN_GIB", 30.0),
            disk_crit_gib=get_float("WATCHDOG_DISK_CRIT_GIB", 15.0),
            target_total_warn_gib=get_float("WATCHDOG_TARGET_WARN_GIB", 15.0),
            archived_target_clean_gib=get_float("WATCHDOG_ARCHIVED_TARGET_CLEAN_GIB", 5.0),
            checkpoint_clean_min=get_int("WATCHDOG_CHECKPOINT_CLEAN_MIN", 30),
            checkpoint_orphan_days=get_int("WATCHDOG_CHECKPOINT_ORPHAN_DAYS", 7),
            checkpoint_active_max_days=get_int("WATCHDOG_CHECKPOINT_ACTIVE_MAX_DAYS", 14),
            checkpoint_active_keep_latest=get_int("WATCHDOG_CHECKPOINT_ACTIVE_KEEP_LATEST", 2),
            load_warn_ratio=get_float("WATCHDOG_LOAD_WARN_RATIO", 0.85),
            load_crit_ratio=get_float("WATCHDOG_LOAD_CRIT_RATIO", 1.0),
            load_recover_ratio=get_float("WATCHDOG_LOAD_RECOVER_RATIO", 0.60),
            mem_free_warn_pct=get_float("WATCHDOG_MEM_FREE_WARN_PCT", 20.0),
            mem_free_crit_pct=get_float("WATCHDOG_MEM_FREE_CRIT_PCT", 12.0),
            mem_free_recover_pct=get_float("WATCHDOG_MEM_FREE_RECOVER_PCT", 25.0),
            overload_ticks=max(1, get_int("WATCHDOG_OVERLOAD_TICKS", 2)),
            recover_ticks=max(1, get_int("WATCHDOG_RECOVER_TICKS", 2)),
            throttle_cargo_jobs=max(1, get_int("WATCHDOG_THROTTLE_CARGO_JOBS", 1)),
            pause_ttl_sec=max(120, get_int("WATCHDOG_PAUSE_TTL_SEC", 1800)),
            alert_cooldown_sec=max(60, get_int("WATCHDOG_ALERT_COOLDOWN_SEC", 1800)),
            mole_cooldown_sec=max(300, get_int("WATCHDOG_MOLE_COOLDOWN_SEC", 3600)),
            mole_timeout_sec=max(30, get_int("WATCHDOG_MOLE_TIMEOUT_SEC", 180)),
            restart_window_sec=max(60, get_int("WATCHDOG_RESTART_WINDOW_SEC", 600)),
            max_restarts_per_window=max(1, get_int("WATCHDOG_MAX_RESTARTS_PER_WINDOW", 2)),
            ssh_host=get("WATCHDOG_SSH_HOST", "127.0.0.1"),
            ssh_port=get_int("WATCHDOG_SSH_PORT", 22),
            ssh_try_sudo_n=get_bool("WATCHDOG_SSH_TRY_SUDO_N", True),
            check_tailscale=get_bool("WATCHDOG_CHECK_TAILSCALE", True),
            hermesh_service_label=get("WATCHDOG_HERMESH_SERVICE_LABEL", "com.hermesh.app.daemon"),
            hermesh_app_path=get("WATCHDOG_HERMESH_APP_PATH", "/Applications/Hermesh.app"),
            tailscale_app_path=get("WATCHDOG_TAILSCALE_APP_PATH", "/Applications/Tailscale.app"),
        )


def validate_mole_subcommands(subcommands: Sequence[str]) -> List[str]:
    cleaned: List[str] = []
    for raw in subcommands:
        cmd = raw.strip().lower()
        if not cmd:
            continue
        if cmd in FORBIDDEN_MOLE_SUBCOMMANDS:
            raise ValueError(f"安全护栏拒绝执行 Mole 危险子命令: {cmd}（禁止 mo purge）")
        if cmd not in ALLOWED_MOLE_SUBCOMMANDS:
            raise ValueError(
                f"不受支持的 Mole 子命令: {cmd}（仅允许 {sorted(ALLOWED_MOLE_SUBCOMMANDS)}）"
            )
        cleaned.append(cmd)
    return cleaned


# ---------------------------------------------------------------------------
# 1. 系统指标采集
# ---------------------------------------------------------------------------


def collect_disk_metrics(mount_point: str = "/") -> Dict[str, Any]:
    st = os.statvfs(mount_point)
    total_bytes = st.f_blocks * st.f_frsize
    avail_bytes = st.f_bavail * st.f_frsize
    used_bytes = max(0, total_bytes - st.f_bfree * st.f_frsize)
    gib = 1024.0 ** 3
    used_pct = (used_bytes / total_bytes * 100.0) if total_bytes > 0 else 0.0
    return {
        "mount": mount_point,
        "total_gib": round(total_bytes / gib, 2),
        "avail_gib": round(avail_bytes / gib, 2),
        "used_pct": round(used_pct, 1),
    }


def collect_load_metrics() -> Dict[str, Any]:
    load1, load5, load15 = os.getloadavg()
    ncpu = os.cpu_count() or 1
    return {
        "ncpu": ncpu,
        "load1": round(load1, 2),
        "load5": round(load5, 2),
        "load15": round(load15, 2),
        "load1_ratio": round(load1 / ncpu, 3),
        "load5_ratio": round(load5 / ncpu, 3),
    }


def parse_memory_pressure_output(text: str) -> Optional[float]:
    m = re.search(r"System-wide memory free percentage:\s*(\d+(?:\.\d+)?)%", text)
    if m:
        return float(m.group(1))
    return None


def parse_swapusage_output(text: str) -> Dict[str, Optional[float]]:
    def extract(label: str) -> Optional[float]:
        m = re.search(rf"{label}\s*=\s*([0-9.]+)([KMG])", text)
        if not m:
            return None
        val = float(m.group(1))
        unit = m.group(2)
        if unit == "G":
            return round(val * 1024.0, 1)
        if unit == "K":
            return round(val / 1024.0, 1)
        return round(val, 1)

    return {
        "total_mib": extract("total"),
        "used_mib": extract("used"),
        "free_mib": extract("free"),
    }


def collect_memory_metrics(env: Dict[str, str]) -> Dict[str, Any]:
    rc_lvl, out_lvl, _ = safe_run(["sysctl", "-n", "kern.memorystatus_vm_pressure_level"], timeout=5, env=env)
    pressure_level = 1
    if rc_lvl == 0:
        try:
            pressure_level = int(out_lvl.strip())
        except ValueError:
            pressure_level = 1

    rc_mp, out_mp, _ = safe_run(["memory_pressure"], timeout=8, env=env)
    free_pct = parse_memory_pressure_output(out_mp) if rc_mp == 0 else None

    rc_sw, out_sw, _ = safe_run(["sysctl", "-n", "vm.swapusage"], timeout=5, env=env)
    swap = parse_swapusage_output(out_sw) if rc_sw == 0 else {"total_mib": None, "used_mib": None, "free_mib": None}

    level_name = {1: "normal", 2: "warn", 4: "critical"}.get(pressure_level, f"level-{pressure_level}")
    return {
        "pressure_level": pressure_level,
        "pressure_name": level_name,
        "free_pct": free_pct,
        "swap_total_mib": swap["total_mib"],
        "swap_used_mib": swap["used_mib"],
    }


def detect_active_build_processes(
    env: Dict[str, str],
    process_names: Sequence[str] = BUILD_PROCESS_NAMES,
) -> List[Dict[str, Any]]:
    active: List[Dict[str, Any]] = []
    for name in process_names:
        rc, out, _ = safe_run(["pgrep", "-x", name], timeout=5, env=env)
        if rc == 0 and out.strip():
            pids = [int(tok) for tok in out.split() if tok.isdigit()]
            if pids:
                active.append({"name": name, "pids": pids})
    return active


def discover_hermesh_machines(hermesh_dir: Path) -> List[Path]:
    machines: List[Path] = []
    profiles_dir = hermesh_dir / "owner" / "profiles"
    if profiles_dir.is_dir():
        for entry in sorted(profiles_dir.iterdir()):
            m = entry / "machine"
            if m.is_dir():
                machines.append(m)
    direct = hermesh_dir / "machine"
    if direct.is_dir() and direct not in machines:
        machines.append(direct)
    return machines


def load_hermesh_session_archive_map(hermesh_dir: Path) -> Dict[str, Dict[str, int]]:
    """只读查询 Hermesh sessions.db，返回 {session_id: {archived, status, updated_at}}。"""
    result: Dict[str, Dict[str, int]] = {}
    for machine_dir in discover_hermesh_machines(hermesh_dir):
        db_path = machine_dir / "sessions.db"
        if not db_path.is_file():
            continue
        con: Optional[sqlite3.Connection] = None
        try:
            con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=3.0)
            cur = con.execute("SELECT session_id, archived, status, updated_at FROM sessions")
            for sid, archived, status, updated_at in cur.fetchall():
                result[str(sid)] = {
                    "archived": int(archived or 0),
                    "status": int(status or 0),
                    "updated_at": int(updated_at or 0),
                }
        except sqlite3.Error:
            continue
        finally:
            if con is not None:
                con.close()
    return result


def dir_size_bytes(path: Path, env: Dict[str, str]) -> int:
    """优先使用 macOS `du -sk` 计算实际磁盘占用，回退到 os.walk。"""
    rc, out, _ = safe_run(["du", "-sk", str(path)], timeout=30, env=env)
    if rc == 0 and out.strip():
        first = out.strip().split()[0]
        if first.isdigit():
            return int(first) * 1024
    total = 0
    for root, _, files in os.walk(path, followlinks=False):
        for fname in files:
            fpath = os.path.join(root, fname)
            try:
                if not os.path.islink(fpath):
                    total += os.path.getsize(fpath)
            except OSError:
                pass
    return total


def find_worktree_target_dirs(worktree_dir: Path) -> List[Path]:
    candidates = [
        worktree_dir / "target",
        worktree_dir / "apps" / "desktop" / "src-tauri" / "target",
        worktree_dir / "desktop" / "src-tauri" / "target",
    ]
    return [c for c in candidates if c.is_dir() and not c.is_symlink()]


def scan_worktree_targets(
    hermesh_dir: Path,
    session_map: Dict[str, Dict[str, int]],
    env: Dict[str, str],
) -> Dict[str, Any]:
    items: List[Dict[str, Any]] = []
    total_bytes = 0
    archived_bytes = 0
    active_bytes = 0
    unknown_bytes = 0

    for machine_dir in discover_hermesh_machines(hermesh_dir):
        wt_root = machine_dir / "worktrees"
        if not wt_root.is_dir():
            continue
        for wt_dir in sorted(wt_root.iterdir()):
            if not wt_dir.is_dir():
                continue
            sid = wt_dir.name
            sinfo = session_map.get(sid)
            if sinfo is None:
                state = "unknown"
                archived = False
            elif sinfo["archived"] == 1:
                state = "archived"
                archived = True
            else:
                state = "active"
                archived = False

            for target_dir in find_worktree_target_dirs(wt_dir):
                size_b = dir_size_bytes(target_dir, env)
                total_bytes += size_b
                if state == "archived":
                    archived_bytes += size_b
                elif state == "active":
                    active_bytes += size_b
                else:
                    unknown_bytes += size_b
                items.append(
                    {
                        "session_id": sid,
                        "path": str(target_dir),
                        "state": state,
                        "archived": archived,
                        "size_bytes": size_b,
                        "size_gib": round(size_b / (1024.0 ** 3), 3),
                    }
                )

    gib = 1024.0 ** 3
    return {
        "count": len(items),
        "total_bytes": total_bytes,
        "total_gib": round(total_bytes / gib, 2),
        "archived_bytes": archived_bytes,
        "archived_gib": round(archived_bytes / gib, 2),
        "active_bytes": active_bytes,
        "active_gib": round(active_bytes / gib, 2),
        "unknown_bytes": unknown_bytes,
        "unknown_gib": round(unknown_bytes / gib, 2),
        "items": items,
    }


def discover_git_repos(cfg: WatchdogConfig) -> List[Path]:
    if cfg.git_repos:
        return [p for p in cfg.git_repos if (p / ".git").exists()]
    repos: List[Path] = []
    if not cfg.dev_root.is_dir():
        return repos
    root_depth = len(cfg.dev_root.parts)
    for dirpath, dirnames, _ in os.walk(cfg.dev_root):
        cur = Path(dirpath)
        depth = len(cur.parts) - root_depth
        if ".git" in dirnames or (cur / ".git").is_file():
            repos.append(cur)
            dirnames[:] = []
            continue
        if depth >= 4:
            dirnames[:] = []
            continue
        dirnames[:] = [
            d for d in dirnames if d not in ("node_modules", "target", ".venv", "venv", "DerivedData", "build", "dist")
        ]
    return sorted(repos)


def scan_checkpoint_refs(
    repos: Sequence[Path],
    session_map: Dict[str, Dict[str, int]],
    cfg: WatchdogConfig,
    env: Dict[str, str],
    now: Optional[float] = None,
) -> Dict[str, Any]:
    """扫描所有仓库的 refs/hermesh/checkpoints/<session_id>/<seq>，并标记可安全清理的旧引用。"""
    current_ts = now if now is not None else now_ts()
    orphan_cutoff = current_ts - cfg.checkpoint_orphan_days * 86400
    active_cutoff = current_ts - cfg.checkpoint_active_max_days * 86400

    total_refs = 0
    prunable: List[Dict[str, Any]] = []
    per_repo_counts: Dict[str, int] = {}

    for repo in repos:
        rc, out, _ = safe_run(
            [
                "git",
                "-C",
                str(repo),
                "for-each-ref",
                "--format=%(refname)\t%(committerdate:unix)",
                "refs/hermesh/checkpoints",
            ],
            timeout=15,
            env=env,
        )
        if rc != 0 or not out.strip():
            continue

        grouped: Dict[str, List[Tuple[str, int, int]]] = {}
        repo_count = 0
        for line in out.splitlines():
            parts = line.strip().split("\t")
            if len(parts) != 2:
                continue
            refname, ts_str = parts
            commit_ts = int(ts_str) if ts_str.isdigit() else 0
            # refs/hermesh/checkpoints/<session_id>/<turn>
            segs = refname.split("/")
            if len(segs) < 5:
                continue
            sid = segs[3]
            seq_str = segs[4]
            seq_num = int(seq_str) if seq_str.isdigit() else 0
            grouped.setdefault(sid, []).append((refname, seq_num, commit_ts))
            repo_count += 1

        total_refs += repo_count
        per_repo_counts[str(repo)] = repo_count

        for sid, entries in grouped.items():
            # 按 (seq, commit_ts) 降序排列，便于保留活跃会话最新的 N 个 checkpoint
            entries.sort(key=lambda item: (item[1], item[2]), reverse=True)
            sinfo = session_map.get(sid)
            if sinfo is not None and sinfo["archived"] == 1:
                for refname, _, commit_ts in entries:
                    prunable.append(
                        {
                            "repo": str(repo),
                            "ref": refname,
                            "session_id": sid,
                            "reason": "archived_session",
                            "commit_ts": commit_ts,
                        }
                    )
            elif sinfo is None:
                for refname, _, commit_ts in entries:
                    if commit_ts > 0 and commit_ts < orphan_cutoff:
                        prunable.append(
                            {
                                "repo": str(repo),
                                "ref": refname,
                                "session_id": sid,
                                "reason": "orphan_expired",
                                "commit_ts": commit_ts,
                            }
                        )
            else:
                # 活跃会话：始终保留最新 keep_latest 个，超出且过期的旧 checkpoint 才标记清理
                for idx, (refname, _, commit_ts) in enumerate(entries):
                    if idx < cfg.checkpoint_active_keep_latest:
                        continue
                    if commit_ts > 0 and commit_ts < active_cutoff:
                        prunable.append(
                            {
                                "repo": str(repo),
                                "ref": refname,
                                "session_id": sid,
                                "reason": "active_old_checkpoint",
                                "commit_ts": commit_ts,
                            }
                        )

    return {
        "total_refs": total_refs,
        "prunable_count": len(prunable),
        "per_repo": per_repo_counts,
        "prunable": prunable,
    }


# ---------------------------------------------------------------------------
# 2. 磁盘清理（构建互斥 + target/checkpoint + Mole clean & optimize）
# ---------------------------------------------------------------------------


def run_mole_cleanup(
    cfg: WatchdogConfig,
    *,
    dry_run: bool,
    force: bool = False,
    now: Optional[float] = None,
    runner: Callable[..., Tuple[int, str, str]] = safe_run,
) -> Dict[str, Any]:
    """调用 Mole（严格白名单 clean + optimize，绝不调用 purge）。"""
    current_ts = now if now is not None else now_ts()
    subcommands = validate_mole_subcommands(cfg.mo_subcommands)
    mo_path = Path(cfg.mo_bin)
    if not mo_path.is_file() or not os.access(str(mo_path), os.X_OK):
        return {
            "status": "skipped",
            "reason": f"mo_not_found:{cfg.mo_bin}",
            "commands": [],
        }

    mole_state = read_json_file(cfg.mole_state_file, {})
    last_run_ts = float(mole_state.get("last_run_ts", 0.0) or 0.0)
    if not force and not dry_run and (current_ts - last_run_ts) < cfg.mole_cooldown_sec:
        remain = int(cfg.mole_cooldown_sec - (current_ts - last_run_ts))
        return {
            "status": "skipped_cooldown",
            "reason": f"cooldown_remaining_{remain}s",
            "commands": [],
        }

    env = cfg.subprocess_env()
    results: List[Dict[str, Any]] = []
    all_ok = True
    for sub in subcommands:
        if sub in FORBIDDEN_MOLE_SUBCOMMANDS or sub not in ALLOWED_MOLE_SUBCOMMANDS:
            raise ValueError(f"禁止调用 Mole 子命令: {sub}")
        cmd = [cfg.mo_bin, sub]
        if dry_run:
            cmd.append("--dry-run")
        rc, out, err = runner(cmd, timeout=cfg.mole_timeout_sec, cwd=str(Path.home()), env=env)
        if rc != 0:
            all_ok = False
        # 只保留摘要末行，避免日志膨胀
        tail_lines = [ln.strip() for ln in (out or "").splitlines() if ln.strip()][-4:]
        results.append(
            {
                "cmd": cmd,
                "rc": rc,
                "summary": " | ".join(tail_lines)[:300],
                "stderr": (err or "").strip()[:200],
            }
        )

    if not dry_run:
        atomic_write_json(
            cfg.mole_state_file,
            {
                "last_run_ts": current_ts,
                "last_run_iso": iso_now(current_ts),
                "ok": all_ok,
                "commands": [r["cmd"] for r in results],
            },
        )

    return {
        "status": "dry_run" if dry_run else ("ok" if all_ok else "partial_error"),
        "commands": results,
    }


def perform_disk_cleanup(
    cfg: WatchdogConfig,
    targets_info: Dict[str, Any],
    checkpoints_info: Dict[str, Any],
    active_builds: List[Dict[str, Any]],
    *,
    dry_run: bool,
    run_mole: bool = True,
    force_mole: bool = False,
    now: Optional[float] = None,
    runner: Callable[..., Tuple[int, str, str]] = safe_run,
) -> Dict[str, Any]:
    """分工清理：
    - 清理前硬门禁：若检测到 xcodebuild / cargo / rustc 正在跑，整轮跳过；
    - 看门狗负责：已归档会话 worktree target/ 与旧 checkpoint 引用；
    - Mole 负责：系统缓存与日志（仅磁盘低于阈值或显式强制时触发，且仅跑 mo clean + mo optimize，绝不 mo purge）。
    """
    if active_builds:
        names = [f"{b['name']}({','.join(map(str, b['pids']))})" for b in active_builds]
        return {
            "executed": False,
            "skipped_reason": "active_build_running",
            "active_builds": names,
            "removed_targets": [],
            "reclaimed_target_gib": 0.0,
            "removed_checkpoints": 0,
            "mole": {"status": "skipped_active_build", "commands": []},
        }

    removed_targets: List[Dict[str, Any]] = []
    reclaimed_bytes = 0
    for item in targets_info.get("items", []):
        if not item.get("archived"):
            continue
        tpath = Path(item["path"])
        if not tpath.exists():
            continue
        if not dry_run:
            try:
                shutil.rmtree(tpath)
            except OSError as exc:
                removed_targets.append(
                    {"path": str(tpath), "size_gib": item["size_gib"], "error": str(exc)}
                )
                continue
        reclaimed_bytes += int(item.get("size_bytes", 0))
        removed_targets.append(
            {
                "session_id": item["session_id"],
                "path": str(tpath),
                "size_gib": item["size_gib"],
                "dry_run": dry_run,
            }
        )

    removed_checkpoints = 0
    checkpoint_errors: List[str] = []
    env = cfg.subprocess_env()
    prunable_list = checkpoints_info.get("prunable", [])
    if dry_run:
        removed_checkpoints = len(prunable_list)
    elif prunable_list:
        by_repo: Dict[str, List[str]] = {}
        for cp in prunable_list:
            by_repo.setdefault(cp["repo"], []).append(cp["ref"])
        for repo, refs in by_repo.items():
            stdin_payload = "".join(f"delete {ref}\n" for ref in refs)
            rc, _, err = runner(
                ["git", "-C", repo, "update-ref", "--stdin"],
                timeout=30,
                env=env,
                input_text=stdin_payload,
            )
            if rc == 0:
                removed_checkpoints += len(refs)
            else:
                # 批量失败时逐条降级删除，避免单条异常阻断全部清理
                for ref in refs:
                    rc_one, _, err_one = runner(
                        ["git", "-C", repo, "update-ref", "-d", ref],
                        timeout=10,
                        env=env,
                    )
                    if rc_one == 0:
                        removed_checkpoints += 1
                    else:
                        checkpoint_errors.append(f"{ref}: {err_one.strip()}")

    if run_mole:
        mole_res = run_mole_cleanup(cfg, dry_run=dry_run, force=force_mole, now=now, runner=runner)
    else:
        mole_res = {"status": "skipped_disk_healthy", "commands": []}

    return {
        "executed": True,
        "dry_run": dry_run,
        "removed_targets": removed_targets,
        "reclaimed_target_gib": round(reclaimed_bytes / (1024.0 ** 3), 3),
        "removed_checkpoints": removed_checkpoints,
        "checkpoint_errors": checkpoint_errors,
        "mole": mole_res,
    }


# ---------------------------------------------------------------------------
# 3. 负载持续超载自动降编译并行与暂停新编译（含滞回恢复）
# ---------------------------------------------------------------------------


def read_cargo_build_jobs(cargo_config_path: Path) -> Optional[int]:
    if not cargo_config_path.is_file():
        return None
    in_build = False
    for raw_line in cargo_config_path.read_text(encoding="utf-8", errors="replace").splitlines():
        stripped = raw_line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            in_build = stripped == "[build]"
            continue
        if in_build:
            m = re.match(r"^jobs\s*=\s*(\d+)\b", stripped)
            if m:
                return int(m.group(1))
    return None


def update_cargo_build_jobs(cargo_config_path: Path, new_jobs: int) -> Tuple[Optional[int], bool]:
    """原子更新 ~/.cargo/config.toml 中 [build] 段的 jobs 值，保留原有注释与其余配置。"""
    if new_jobs < 1:
        raise ValueError("jobs 必须 >= 1")
    old_jobs = read_cargo_build_jobs(cargo_config_path)
    if not cargo_config_path.is_file():
        content = f"[build]\njobs = {new_jobs}\n"
        atomic_write_text(cargo_config_path, content)
        return None, True

    lines = cargo_config_path.read_text(encoding="utf-8", errors="replace").splitlines(keepends=True)
    out_lines: List[str] = []
    in_build = False
    found_build = False
    replaced = False

    for line in lines:
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            if in_build and not replaced:
                out_lines.append(f"jobs = {new_jobs}\n")
                replaced = True
            in_build = stripped == "[build]"
            if in_build:
                found_build = True
            out_lines.append(line)
            continue

        if in_build and not replaced and re.match(r"^\s*jobs\s*=\s*\d+", line):
            newline = "\n" if line.endswith("\n") else ""
            # 保留行尾注释（若有）
            comment_match = re.search(r"(\s*#.*)$", line.rstrip("\r\n"))
            comment = comment_match.group(1) if comment_match else ""
            out_lines.append(f"jobs = {new_jobs}{comment}{newline}")
            replaced = True
        else:
            out_lines.append(line)

    if in_build and not replaced:
        if out_lines and not out_lines[-1].endswith("\n"):
            out_lines[-1] += "\n"
        out_lines.append(f"jobs = {new_jobs}\n")
        replaced = True
    elif not found_build:
        if out_lines and not out_lines[-1].endswith("\n"):
            out_lines[-1] += "\n"
        out_lines.append(f"\n[build]\njobs = {new_jobs}\n")
        replaced = True

    new_content = "".join(out_lines)
    if old_jobs == new_jobs and new_content == "".join(lines):
        return old_jobs, False

    atomic_write_text(cargo_config_path, new_content)
    return old_jobs, True


def renice_running_compilers(
    env: Dict[str, str],
    *,
    dry_run: bool,
    runner: Callable[..., Tuple[int, str, str]] = safe_run,
) -> List[int]:
    """对正在运行的编译进程温和降优（renice +15 与 taskpolicy -b），绝不强杀。"""
    touched: List[int] = []
    seen: Set[int] = set()
    for name in THROTTLE_PROCESS_NAMES:
        rc, out, _ = runner(["pgrep", "-x", name], timeout=5, env=env)
        if rc != 0 or not out.strip():
            continue
        for tok in out.split():
            if not tok.isdigit():
                continue
            pid = int(tok)
            if pid in seen:
                continue
            seen.add(pid)
            touched.append(pid)
            if not dry_run:
                runner(["renice", "+15", "-p", str(pid)], timeout=5, env=env)
                runner(["taskpolicy", "-b", "-p", str(pid)], timeout=5, env=env)
    return touched


def evaluate_overload_and_throttle(
    cfg: WatchdogConfig,
    disk: Dict[str, Any],
    load: Dict[str, Any],
    mem: Dict[str, Any],
    *,
    dry_run: bool,
    now: Optional[float] = None,
    runner: Callable[..., Tuple[int, str, str]] = safe_run,
) -> Dict[str, Any]:
    current_ts = now if now is not None else now_ts()
    state = read_json_file(
        cfg.overload_state_file,
        {
            "mode": "normal",
            "overload_streak": 0,
            "healthy_streak": 0,
            "saved_cargo_jobs": None,
            "last_transition_ts": 0,
            "last_reason": "",
        },
    )

    reasons: List[str] = []
    if load["load1_ratio"] >= cfg.load_crit_ratio:
        reasons.append(f"load1={load['load1']}/{load['ncpu']}({load['load1_ratio']:.2f})")
    if load["load5_ratio"] >= cfg.load_warn_ratio:
        reasons.append(f"load5={load['load5']}/{load['ncpu']}({load['load5_ratio']:.2f})")
    if mem["pressure_level"] >= 2:
        reasons.append(f"vm_pressure={mem['pressure_name']}")
    if mem["free_pct"] is not None and mem["free_pct"] <= cfg.mem_free_crit_pct:
        reasons.append(f"mem_free={mem['free_pct']}%")
    disk_crit = disk["avail_gib"] < cfg.disk_crit_gib
    if disk_crit:
        reasons.append(f"disk_crit={disk['avail_gib']}GiB<{cfg.disk_crit_gib}GiB")

    is_overloaded = len(reasons) > 0
    is_healthy_for_recovery = (
        load["load1_ratio"] <= cfg.load_recover_ratio
        and load["load5_ratio"] <= max(cfg.load_recover_ratio, cfg.load_warn_ratio - 0.15)
        and mem["pressure_level"] <= 1
        and (mem["free_pct"] is None or mem["free_pct"] >= cfg.mem_free_recover_pct)
        and not disk_crit
    )

    prev_mode = state.get("mode", "normal")
    action = "none"
    reniced_pids: List[int] = []
    cargo_jobs_changed = False

    if is_overloaded:
        state["overload_streak"] = int(state.get("overload_streak", 0)) + 1
        state["healthy_streak"] = 0
        state["last_reason"] = "; ".join(reasons)
        # 磁盘紧急线立刻触发暂停，无需等 2 轮；CPU/内存持续超载需满足连续 overload_ticks 轮
        should_pause = disk_crit or state["overload_streak"] >= cfg.overload_ticks
        if should_pause:
            if prev_mode != "paused":
                action = "engaged_pause"
                state["mode"] = "paused"
                state["last_transition_ts"] = current_ts
                cur_jobs = read_cargo_build_jobs(cfg.cargo_config)
                if state.get("saved_cargo_jobs") is None:
                    state["saved_cargo_jobs"] = cur_jobs if cur_jobs is not None else 4
                if not dry_run:
                    _, cargo_jobs_changed = update_cargo_build_jobs(cfg.cargo_config, cfg.throttle_cargo_jobs)
                    atomic_write_text(cfg.jobs_override_file, f"{cfg.throttle_cargo_jobs}\n")
            else:
                action = "refreshed_pause"

            if not dry_run:
                pause_payload = {
                    "paused": True,
                    "paused_at": iso_now(current_ts),
                    "paused_at_ts": int(current_ts),
                    "expires_at_ts": int(current_ts + cfg.pause_ttl_sec),
                    "expires_at": iso_now(current_ts + cfg.pause_ttl_sec),
                    "reason": state["last_reason"],
                    "throttle_jobs": cfg.throttle_cargo_jobs,
                    "load1": load["load1"],
                    "load5": load["load5"],
                    "mem_free_pct": mem["free_pct"],
                    "disk_avail_gib": disk["avail_gib"],
                }
                atomic_write_json(cfg.pause_flag_file, pause_payload)
            reniced_pids = renice_running_compilers(cfg.subprocess_env(), dry_run=dry_run, runner=runner)
    else:
        state["overload_streak"] = 0
        if prev_mode == "paused":
            if is_healthy_for_recovery:
                state["healthy_streak"] = int(state.get("healthy_streak", 0)) + 1
                if state["healthy_streak"] >= cfg.recover_ticks:
                    action = "recovered"
                    state["mode"] = "normal"
                    state["healthy_streak"] = 0
                    state["last_transition_ts"] = current_ts
                    restore_jobs = int(state.get("saved_cargo_jobs") or 4)
                    if not dry_run:
                        _, cargo_jobs_changed = update_cargo_build_jobs(cfg.cargo_config, restore_jobs)
                        cfg.pause_flag_file.unlink(missing_ok=True)
                        cfg.jobs_override_file.unlink(missing_ok=True)
                    state["saved_cargo_jobs"] = None
                else:
                    # 恢复观察期内刷新 pause flag TTL，避免半恢复状态提前失效
                    if not dry_run and cfg.pause_flag_file.exists():
                        existing = read_json_file(cfg.pause_flag_file, {})
                        existing["expires_at_ts"] = int(current_ts + cfg.pause_ttl_sec)
                        existing["expires_at"] = iso_now(current_ts + cfg.pause_ttl_sec)
                        atomic_write_json(cfg.pause_flag_file, existing)
            else:
                state["healthy_streak"] = 0

    if not dry_run:
        atomic_write_json(cfg.overload_state_file, state)

    return {
        "overloaded": is_overloaded,
        "reasons": reasons,
        "mode": state["mode"],
        "prev_mode": prev_mode,
        "action": action,
        "overload_streak": state["overload_streak"],
        "healthy_streak": state["healthy_streak"],
        "saved_cargo_jobs": state.get("saved_cargo_jobs"),
        "cargo_jobs_changed": cargo_jobs_changed,
        "reniced_pids": reniced_pids,
        "pause_flag_active": cfg.pause_flag_file.exists() or state["mode"] == "paused",
    }


# ---------------------------------------------------------------------------
# 4. hermeshd / SSH / Tailscale 健康自检与自恢复
# ---------------------------------------------------------------------------


def probe_hermeshd(
    cfg: WatchdogConfig,
    runner: Callable[..., Tuple[int, str, str]] = safe_run,
) -> Dict[str, Any]:
    uid = os.getuid()
    env = cfg.subprocess_env()
    target = f"gui/{uid}/{cfg.hermesh_service_label}"
    rc_lc, out_lc, err_lc = runner(["launchctl", "print", target], timeout=8, env=env)
    launchd_running = rc_lc == 0 and ("state = running" in out_lc)

    sock_path = cfg.hermesh_dir / "run" / "hermeshd.sock"
    sock_ok = sock_path.exists()

    cli_bin = cfg.hermesh_bin
    if not Path(cli_bin).is_file():
        alt = expand_path("~/.local/bin/hermesh")
        if alt.is_file():
            cli_bin = str(alt)

    cli_ok = False
    cli_detail = ""
    if Path(cli_bin).is_file():
        rc_cli, out_cli, err_cli = runner([cli_bin, "message", "contacts"], timeout=10, env=env)
        cli_ok = rc_cli == 0 and bool(out_cli.strip())
        cli_detail = "ok" if cli_ok else (err_cli.strip() or f"rc={rc_cli}")
    else:
        cli_detail = f"cli_missing:{cli_bin}"

    healthy = launchd_running and sock_ok and cli_ok
    return {
        "healthy": healthy,
        "launchd_running": launchd_running,
        "launchd_error": "" if launchd_running else (err_lc.strip()[:160] or "not_running"),
        "socket_ok": sock_ok,
        "socket_path": str(sock_path),
        "cli_ok": cli_ok,
        "cli_bin": cli_bin,
        "cli_detail": cli_detail[:160],
    }


def probe_ssh_banner(host: str, port: int, timeout: float = 3.0) -> Dict[str, Any]:
    sock: Optional[socket.socket] = None
    try:
        sock = socket.create_connection((host, port), timeout=timeout)
        sock.settimeout(timeout)
        banner = sock.recv(128).decode("utf-8", errors="replace").strip()
        ok = banner.startswith("SSH-")
        return {"healthy": ok, "host": host, "port": port, "banner": banner[:80], "error": "" if ok else "invalid_banner"}
    except OSError as exc:
        return {"healthy": False, "host": host, "port": port, "banner": "", "error": str(exc)[:160]}
    finally:
        if sock is not None:
            try:
                sock.close()
            except OSError:
                pass


def probe_tailscale(
    cfg: WatchdogConfig,
    runner: Callable[..., Tuple[int, str, str]] = safe_run,
) -> Dict[str, Any]:
    if not cfg.check_tailscale:
        return {"enabled": False, "healthy": True, "detail": "disabled"}
    ts_bin = Path(cfg.tailscale_bin)
    if not ts_bin.is_file():
        return {"enabled": False, "healthy": True, "detail": "not_installed"}
    rc, out, err = runner([str(ts_bin), "status"], timeout=8, env=cfg.subprocess_env())
    ok = rc == 0 and bool(out.strip()) and ("Tailscale is stopped" not in out)
    first_line = (out.strip().splitlines()[0] if out.strip() else "")[:120]
    return {
        "enabled": True,
        "healthy": ok,
        "detail": first_line if ok else (err.strip() or out.strip() or f"rc={rc}")[:160],
    }


def _can_attempt_restart(svc_state: Dict[str, Any], svc_name: str, cfg: WatchdogConfig, current_ts: float) -> bool:
    history = [
        float(t)
        for t in svc_state.get(svc_name, {}).get("restarts", [])
        if (current_ts - float(t)) < cfg.restart_window_sec
    ]
    svc_state.setdefault(svc_name, {})["restarts"] = history
    return len(history) < cfg.max_restarts_per_window


def _record_restart(svc_state: Dict[str, Any], svc_name: str, current_ts: float) -> None:
    svc_state.setdefault(svc_name, {}).setdefault("restarts", []).append(current_ts)


def check_and_recover_services(
    cfg: WatchdogConfig,
    *,
    dry_run: bool,
    now: Optional[float] = None,
    runner: Callable[..., Tuple[int, str, str]] = safe_run,
    ssh_prober: Callable[[str, int, float], Dict[str, Any]] = probe_ssh_banner,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> Dict[str, Any]:
    current_ts = now if now is not None else now_ts()
    env = cfg.subprocess_env()
    svc_state = read_json_file(cfg.service_state_file, {})

    # --- 1) hermeshd ---
    hd = probe_hermeshd(cfg, runner=runner)
    hd["recovery_attempted"] = False
    hd["recovered"] = False
    hd["recovery_steps"] = []

    if not hd["healthy"]:
        if dry_run:
            hd["recovery_steps"].append("dry_run:would_kickstart_hermeshd")
        elif _can_attempt_restart(svc_state, "hermeshd", cfg, current_ts):
            hd["recovery_attempted"] = True
            _record_restart(svc_state, "hermeshd", current_ts)
            uid = os.getuid()
            target = f"gui/{uid}/{cfg.hermesh_service_label}"
            rc1, _, err1 = runner(["launchctl", "kickstart", "-k", target], timeout=10, env=env)
            hd["recovery_steps"].append(f"kickstart(rc={rc1},err={err1.strip()[:60]})")
            sleep_fn(4.0)
            reprobe1 = probe_hermeshd(cfg, runner=runner)
            if reprobe1["healthy"]:
                hd.update(reprobe1)
                hd["recovery_attempted"] = True
                hd["recovered"] = True
            elif Path(cfg.hermesh_app_path).exists():
                rc2, _, err2 = runner(["open", "-g", "-a", cfg.hermesh_app_path], timeout=10, env=env)
                hd["recovery_steps"].append(f"open_app(rc={rc2},err={err2.strip()[:60]})")
                sleep_fn(6.0)
                reprobe2 = probe_hermeshd(cfg, runner=runner)
                hd.update(reprobe2)
                hd["recovery_attempted"] = True
                hd["recovered"] = reprobe2["healthy"]
        else:
            hd["recovery_steps"].append("rate_limited")

    # --- 2) SSH ---
    ssh = ssh_prober(cfg.ssh_host, cfg.ssh_port, 3.0)
    ssh["recovery_attempted"] = False
    ssh["recovered"] = False
    ssh["recovery_steps"] = []

    if not ssh["healthy"]:
        if dry_run:
            ssh["recovery_steps"].append("dry_run:would_try_sudo_n_kickstart_sshd")
        elif cfg.ssh_try_sudo_n and _can_attempt_restart(svc_state, "sshd", cfg, current_ts):
            ssh["recovery_attempted"] = True
            _record_restart(svc_state, "sshd", current_ts)
            rc_s, _, err_s = runner(
                ["sudo", "-n", "launchctl", "kickstart", "-k", "system/com.openssh.sshd"],
                timeout=10,
                env=env,
            )
            ssh["recovery_steps"].append(f"sudo_n_kickstart(rc={rc_s},err={err_s.strip()[:80]})")
            if rc_s == 0:
                sleep_fn(2.0)
                reprobe_s = ssh_prober(cfg.ssh_host, cfg.ssh_port, 3.0)
                ssh.update(reprobe_s)
                ssh["recovery_attempted"] = True
                ssh["recovered"] = reprobe_s["healthy"]
        else:
            ssh["recovery_steps"].append("requires_admin_manual_recovery")

    # --- 3) Tailscale (辅助) ---
    ts = probe_tailscale(cfg, runner=runner)
    ts["recovery_attempted"] = False
    ts["recovered"] = False
    if ts.get("enabled") and not ts["healthy"]:
        if not dry_run and Path(cfg.tailscale_app_path).exists() and _can_attempt_restart(
            svc_state, "tailscale", cfg, current_ts
        ):
            ts["recovery_attempted"] = True
            _record_restart(svc_state, "tailscale", current_ts)
            runner(["open", "-g", "-a", cfg.tailscale_app_path], timeout=10, env=env)
            sleep_fn(3.0)
            reprobe_ts = probe_tailscale(cfg, runner=runner)
            ts.update(reprobe_ts)
            ts["recovery_attempted"] = True
            ts["recovered"] = reprobe_ts["healthy"]

    if not dry_run:
        atomic_write_json(cfg.service_state_file, svc_state)

    return {"hermeshd": hd, "ssh": ssh, "tailscale": ts}


# ---------------------------------------------------------------------------
# 5. pmset 只读检查与需管理员密码的命令清单（绝不擅自改系统设置）
# ---------------------------------------------------------------------------


def parse_pmset_output(text: str) -> Dict[str, Any]:
    parsed: Dict[str, Any] = {}
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("System-wide") or line.startswith("Currently in use"):
            continue
        # 形如: "autorestart          1" 或 "sleep                0 (sleep prevented by ...)"
        m = re.match(r"^([A-Za-z][A-Za-z0-9 _-]+?)\s+(-?\d+)(?:\s+(\(.*\)))?$", line)
        if m:
            key = m.group(1).strip()
            parsed[key] = {
                "value": int(m.group(2)),
                "note": (m.group(3) or "").strip(),
            }
    return parsed


def audit_pmset(
    env: Dict[str, str],
    runner: Callable[..., Tuple[int, str, str]] = safe_run,
) -> Dict[str, Any]:
    """只读执行 `pmset -g`，核查出差防失联关键项并输出需管理员密码执行的命令清单。"""
    rc, out, err = runner(["pmset", "-g"], timeout=8, env=env)
    if rc != 0:
        return {
            "ok": False,
            "error": err.strip() or f"pmset exited {rc}",
            "settings": {},
            "checks": [],
            "admin_commands": [],
        }

    settings = parse_pmset_output(out)

    def val(k: str) -> Optional[int]:
        entry = settings.get(k)
        return entry["value"] if isinstance(entry, dict) else None

    def note(k: str) -> str:
        entry = settings.get(k)
        return entry["note"] if isinstance(entry, dict) else ""

    checks = [
        {
            "key": "autorestart",
            "label": "断电来电自动重启",
            "current": val("autorestart"),
            "recommended": 1,
            "status": "ok" if val("autorestart") == 1 else "action_required",
            "command": "sudo pmset -a autorestart 1",
            "reason": "停电恢复后无需人工按电源键自动开机",
        },
        {
            "key": "womp",
            "label": "网络唤醒（Wake for network access）",
            "current": val("womp"),
            "recommended": 1,
            "status": "ok" if val("womp") == 1 else "action_required",
            "command": "sudo pmset -a womp 1",
            "reason": "允许局域网/旁路由魔术包或远程请求唤醒",
        },
        {
            "key": "sleep",
            "label": "系统空闲休眠",
            "current": val("sleep"),
            "recommended": 0,
            "note": note("sleep"),
            "status": "ok" if val("sleep") == 0 else "action_required",
            "command": "sudo pmset -a sleep 0",
            "reason": "防止无前台进程阻止休眠时整机入睡导致 SSH/Hermesh 断联",
        },
        {
            "key": "disksleep",
            "label": "磁盘空闲休眠（分钟）",
            "current": val("disksleep"),
            "recommended": 0,
            "status": "ok" if val("disksleep") == 0 else "recommended",
            "command": "sudo pmset -a disksleep 0",
            "reason": "避免长驻服务端/日志落盘或远程连接唤醒时磁盘停转卡顿",
        },
        {
            "key": "tcpkeepalive",
            "label": "休眠期间保持 TCP 保活",
            "current": val("tcpkeepalive"),
            "recommended": 1,
            "status": "ok" if val("tcpkeepalive") == 1 else "recommended",
            "command": "sudo pmset -a tcpkeepalive 1",
            "reason": "维持 Tailscale / SSH / Hermesh 长连接探活",
        },
        {
            "key": "standby",
            "label": "深度待机（Standby）",
            "current": val("standby"),
            "recommended": 0,
            "status": "ok" if val("standby") == 0 else "recommended",
            "command": "sudo pmset -a standby 0",
            "reason": "避免深度待机断开网络连接",
        },
    ]

    admin_commands: List[Dict[str, str]] = []
    pmset_diffs = [c for c in checks if c["status"] != "ok"]
    if pmset_diffs:
        args = " ".join(f"{c['key']} {c['recommended']}" for c in pmset_diffs)
        admin_commands.append(
            {
                "category": "pmset_recommended",
                "desc": "一次性补齐当前未达标的电源防失联配置",
                "command": f"sudo pmset -a {args}",
            }
        )
    admin_commands.extend(
        [
            {
                "category": "pmset_full_baseline",
                "desc": "完整出差防失联电源基线（幂等，含 autorestart/womp/sleep/disksleep/tcpkeepalive/standby）",
                "command": "sudo pmset -a autorestart 1 womp 1 sleep 0 disksleep 0 tcpkeepalive 1 standby 0",
            },
            {
                "category": "ssh_verify_enable",
                "desc": "确认并开启远程登录 SSH（需要管理员密码）",
                "command": "sudo systemsetup -getremotelogin && sudo systemsetup -setremotelogin on",
            },
            {
                "category": "sshd_manual_restart",
                "desc": "当 SSH 端口 22 探活失败时的管理员级重启命令",
                "command": "sudo launchctl kickstart -k system/com.openssh.sshd",
            },
            {
                "category": "optional_sudoers_sshd_only",
                "desc": "（可选）仅授权看门狗免密重启 sshd，不开放其他 root 权限（使用 visudo 校验语法）",
                "command": "sudo sh -c 'umask 0227 && printf \"%s ALL=(root) NOPASSWD: /bin/launchctl kickstart -k system/com.openssh.sshd\\n\" \"$(id -un)\" > /etc/sudoers.d/devpulse-watchdog-sshd && visudo -cf /etc/sudoers.d/devpulse-watchdog-sshd'",
            },
        ]
    )

    missing_critical = [c["key"] for c in checks if c["status"] == "action_required"]
    return {
        "ok": len(missing_critical) == 0,
        "missing_critical": missing_critical,
        "settings": settings,
        "checks": checks,
        "admin_commands": admin_commands,
    }


# ---------------------------------------------------------------------------
# 6. 通知渠道（Hermesh 主渠道 + macOS 通知 + 可选 Webhook + 冷却去重 + 断网补发）
# ---------------------------------------------------------------------------


def send_hermesh_alert(
    cfg: WatchdogConfig,
    subject: str,
    body: str,
    runner: Callable[..., Tuple[int, str, str]] = safe_run,
) -> Tuple[bool, str]:
    if not cfg.notify_hermesh_to:
        return False, "notify_hermesh_to_empty"
    cli_bin = cfg.hermesh_bin
    if not Path(cli_bin).is_file():
        alt = expand_path("~/.local/bin/hermesh")
        if alt.is_file():
            cli_bin = str(alt)
        else:
            return False, f"hermesh_cli_missing:{cli_bin}"
    rc, _, err = runner(
        [cli_bin, "message", "send", "--to", cfg.notify_hermesh_to, "--subject", subject, "--message", body],
        timeout=15,
        env=cfg.subprocess_env(),
    )
    return (rc == 0), ("ok" if rc == 0 else (err.strip()[:160] or f"rc={rc}"))


def send_osascript_alert(
    cfg: WatchdogConfig,
    title: str,
    body: str,
    runner: Callable[..., Tuple[int, str, str]] = safe_run,
) -> Tuple[bool, str]:
    if not cfg.enable_osascript_notify:
        return False, "disabled"
    safe_title = title.replace("\\", "\\\\").replace('"', '\\"')
    safe_body = body.replace("\n", " ").replace("\\", "\\\\").replace('"', '\\"')[:220]
    script = f'display notification "{safe_body}" with title "{safe_title}"'
    rc, _, err = runner(["/usr/bin/osascript", "-e", script], timeout=6, env=cfg.subprocess_env())
    return (rc == 0), ("ok" if rc == 0 else err.strip()[:120])


def send_webhook_alert(cfg: WatchdogConfig, subject: str, body: str) -> Tuple[bool, str]:
    if not cfg.webhook_url:
        return False, "not_configured"
    payload = json.dumps(
        {
            "msg_type": "text",
            "title": subject,
            "content": {"text": f"{subject}\n{body}"},
            "text": f"{subject}\n{body}",
        },
        ensure_ascii=False,
    ).encode("utf-8")
    req = urllib.request.Request(
        cfg.webhook_url,
        data=payload,
        headers={"Content-Type": "application/json; charset=utf-8"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=8) as resp:
            return (200 <= resp.status < 300), f"http_{resp.status}"
    except (urllib.error.URLError, OSError) as exc:
        return False, str(exc)[:160]


def dispatch_notifications(
    cfg: WatchdogConfig,
    alerts: List[Dict[str, Any]],
    *,
    dry_run: bool,
    now: Optional[float] = None,
    runner: Callable[..., Tuple[int, str, str]] = safe_run,
) -> Dict[str, Any]:
    """按 alert key 冷却去重，支持状态恢复通知及 hermeshd 故障期间的延迟补发。"""
    current_ts = now if now is not None else now_ts()
    alert_state = read_json_file(cfg.alert_state_file, {"active": {}, "last_sent": {}})
    active_map: Dict[str, Dict[str, Any]] = alert_state.get("active", {})
    last_sent: Dict[str, float] = alert_state.get("last_sent", {})

    pending_queue: List[Dict[str, Any]] = read_json_file(cfg.pending_alerts_file, [])
    current_keys = {a["key"] for a in alerts}
    to_send: List[Dict[str, Any]] = []

    # 1) 活跃告警（新建或超过冷却期）
    for alert in alerts:
        key = alert["key"]
        prev_ts = float(last_sent.get(key, 0.0) or 0.0)
        is_new = key not in active_map
        is_cooled = (current_ts - prev_ts) >= cfg.alert_cooldown_sec
        if is_new or is_cooled or alert.get("force_notify"):
            to_send.append(alert)
            last_sent[key] = current_ts
        active_map[key] = {"level": alert["level"], "summary": alert["summary"], "updated_at": current_ts}

    # 2) 状态恢复通知
    resolved_keys = [k for k in list(active_map.keys()) if k not in current_keys]
    for key in resolved_keys:
        prev = active_map.pop(key)
        to_send.append(
            {
                "key": f"resolved:{key}",
                "level": "INFO",
                "summary": f"已恢复：{key}（原告警：{prev.get('summary', '')}）",
            }
        )

    sent_records: List[Dict[str, Any]] = []
    # 先尝试补发队列中的历史告警（最多保留最近 10 条）
    remaining_pending: List[Dict[str, Any]] = []
    if not dry_run and pending_queue:
        for item in pending_queue[-10:]:
            ok_h, detail_h = send_hermesh_alert(cfg, item["subject"], item["body"], runner=runner)
            if ok_h:
                sent_records.append({"channel": "hermesh_flush", "subject": item["subject"], "ok": True})
            else:
                remaining_pending.append(item)

    if to_send:
        severities = [a["level"] for a in to_send]
        top_level = "CRITICAL" if "CRITICAL" in severities else ("WARN" if "WARN" in severities else "INFO")
        subject = f"[MacMini看门狗/{top_level}] {len(to_send)} 项状态通知"
        lines = [f"- [{a['level']}] {a['summary']}" for a in to_send]
        lines.append(f"时间：{iso_now(current_ts)} · 日志：{cfg.alerts_log}")
        body = "\n".join(lines)

        if dry_run:
            sent_records.append({"channel": "dry_run", "subject": subject, "body": body})
        else:
            append_log(cfg.alerts_log, f"[{iso_now(current_ts)}] {subject} | " + " ; ".join(a["summary"] for a in to_send))
            ok_h, detail_h = send_hermesh_alert(cfg, subject, body, runner=runner)
            sent_records.append({"channel": "hermesh", "ok": ok_h, "detail": detail_h})
            if not ok_h:
                remaining_pending.append({"subject": subject, "body": body, "queued_at": iso_now(current_ts)})
            ok_o, detail_o = send_osascript_alert(cfg, subject, body, runner=runner)
            sent_records.append({"channel": "osascript", "ok": ok_o, "detail": detail_o})
            if cfg.webhook_url:
                ok_w, detail_w = send_webhook_alert(cfg, subject, body)
                sent_records.append({"channel": "webhook", "ok": ok_w, "detail": detail_w})

    if not dry_run:
        atomic_write_json(cfg.alert_state_file, {"active": active_map, "last_sent": last_sent})
        atomic_write_json(cfg.pending_alerts_file, remaining_pending[-10:])

    return {
        "triggered_count": len(to_send),
        "pending_count": len(remaining_pending),
        "sent": sent_records,
    }


# ---------------------------------------------------------------------------
# 7. 主巡检编排
# ---------------------------------------------------------------------------


def run_watchdog_tick(
    cfg: WatchdogConfig,
    *,
    dry_run: bool = False,
    force_clean: bool = False,
    now: Optional[float] = None,
) -> Dict[str, Any]:
    current_ts = now if now is not None else now_ts()
    env = cfg.subprocess_env()
    cfg.state_dir.mkdir(parents=True, exist_ok=True)
    cfg.log_dir.mkdir(parents=True, exist_ok=True)

    # 非阻塞单实例锁，避免定时任务重叠竞争
    lock_fh = cfg.lock_file.open("a+", encoding="utf-8")
    try:
        fcntl.flock(lock_fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        lock_fh.close()
        return {"skipped": True, "reason": "another_watchdog_instance_running", "timestamp": iso_now(current_ts)}

    try:
        disk = collect_disk_metrics("/")
        load = collect_load_metrics()
        mem = collect_memory_metrics(env)
        active_builds = detect_active_build_processes(env)
        session_map = load_hermesh_session_archive_map(cfg.hermesh_dir)
        targets = scan_worktree_targets(cfg.hermesh_dir, session_map, env)
        repos = discover_git_repos(cfg)
        checkpoints = scan_checkpoint_refs(repos, session_map, cfg, env, now=current_ts)

        # 磁盘清理判定：
        # - 磁盘低于阈值或显式 --force-clean：执行完整双轨清理（worktree target + checkpoint + Mole clean/optimize）
        # - 磁盘充裕但已归档 target 或可清理 checkpoint 堆积：仅执行看门狗侧 target/checkpoint 清理，不打扰日常 Mole 定时任务
        disk_low_for_clean = force_clean or (disk["avail_gib"] < cfg.disk_warn_gib)
        hygiene_needed = (
            targets["archived_gib"] >= cfg.archived_target_clean_gib
            or checkpoints["prunable_count"] >= cfg.checkpoint_clean_min
        )
        cleanup_result: Dict[str, Any] = {"executed": False, "skipped_reason": "below_threshold"}
        if disk_low_for_clean or hygiene_needed:
            cleanup_result = perform_disk_cleanup(
                cfg,
                targets,
                checkpoints,
                active_builds,
                dry_run=dry_run,
                run_mole=disk_low_for_clean,
                force_mole=force_clean,
                now=current_ts,
            )
            if cleanup_result.get("executed") and not dry_run:
                # 清理后重采磁盘余量以反映最新状态
                disk = collect_disk_metrics("/")

        # 超载降并行与暂停新编译
        throttle_result = evaluate_overload_and_throttle(
            cfg, disk, load, mem, dry_run=dry_run, now=current_ts
        )

        # 服务健康自检与自恢复
        services = check_and_recover_services(cfg, dry_run=dry_run, now=current_ts)

        # pmset 只读巡检
        pmset_report = audit_pmset(env)

        # 汇总告警
        alerts: List[Dict[str, Any]] = []
        if disk["avail_gib"] < cfg.disk_crit_gib:
            alerts.append(
                {
                    "key": "disk_critical",
                    "level": "CRITICAL",
                    "summary": f"根分区可用空间危急：{disk['avail_gib']} GiB（红线 {cfg.disk_crit_gib} GiB），已暂停新编译",
                }
            )
        elif disk["avail_gib"] < cfg.disk_warn_gib:
            alerts.append(
                {
                    "key": "disk_low",
                    "level": "WARN",
                    "summary": f"根分区可用空间偏低：{disk['avail_gib']} GiB（阈值 {cfg.disk_warn_gib} GiB），清理结果={cleanup_result.get('executed') or cleanup_result.get('skipped_reason')}",
                }
            )

        if targets["total_gib"] >= cfg.target_total_warn_gib:
            alerts.append(
                {
                    "key": "worktree_targets_large",
                    "level": "WARN",
                    "summary": f"worktree target 总量 {targets['total_gib']} GiB（活跃 {targets['active_gib']} GiB / 已归档 {targets['archived_gib']} GiB，阈值 {cfg.target_total_warn_gib} GiB）",
                }
            )

        if throttle_result["action"] == "engaged_pause":
            alerts.append(
                {
                    "key": "overload_paused",
                    "level": "WARN",
                    "summary": f"持续超载已自动降 cargo jobs={cfg.throttle_cargo_jobs} 并暂停新编译（原因：{', '.join(throttle_result['reasons'])}）",
                    "force_notify": True,
                }
            )
        elif throttle_result["mode"] == "paused":
            alerts.append(
                {
                    "key": "overload_paused",
                    "level": "WARN",
                    "summary": f"本机仍处于超载限流态（load={load['load1']}/{load['load5']}，mem_free={mem['free_pct']}%）",
                }
            )
        elif mem["free_pct"] is not None and mem["free_pct"] <= cfg.mem_free_warn_pct:
            alerts.append(
                {
                    "key": "memory_pressure",
                    "level": "WARN",
                    "summary": f"内存压力升高：free={mem['free_pct']}%，level={mem['pressure_name']}，swap={mem['swap_used_mib']}MiB",
                }
            )

        hd = services["hermeshd"]
        if not hd["healthy"]:
            alerts.append(
                {
                    "key": "hermeshd_down",
                    "level": "CRITICAL",
                    "summary": f"hermeshd 异常且自恢复失败（launchd={hd['launchd_running']}, sock={hd['socket_ok']}, cli={hd['cli_detail']}, steps={hd['recovery_steps']}）",
                }
            )
        elif hd.get("recovered"):
            alerts.append(
                {
                    "key": "hermeshd_recovered",
                    "level": "INFO",
                    "summary": f"hermeshd 曾探测异常并已自动恢复（steps={hd['recovery_steps']}）",
                    "force_notify": True,
                }
            )

        ssh = services["ssh"]
        if not ssh["healthy"]:
            alerts.append(
                {
                    "key": "ssh_down",
                    "level": "CRITICAL",
                    "summary": f"SSH(22) 健康检查失败（err={ssh['error']}，steps={ssh['recovery_steps']}）；请管理员执行：sudo systemsetup -setremotelogin on && sudo launchctl kickstart -k system/com.openssh.sshd",
                }
            )
        elif ssh.get("recovered"):
            alerts.append(
                {
                    "key": "ssh_recovered",
                    "level": "INFO",
                    "summary": f"SSH(22) 曾探测异常并已自动恢复（steps={ssh['recovery_steps']}）",
                    "force_notify": True,
                }
            )

        ts_info = services["tailscale"]
        if ts_info.get("enabled") and not ts_info["healthy"]:
            alerts.append(
                {
                    "key": "tailscale_down",
                    "level": "WARN",
                    "summary": f"Tailscale 异常（{ts_info['detail']}），远程直连可能受影响",
                }
            )

        if not pmset_report.get("ok") and pmset_report.get("missing_critical"):
            alerts.append(
                {
                    "key": "pmset_drift",
                    "level": "WARN",
                    "summary": f"pmset 关键防失联项漂移：{','.join(pmset_report['missing_critical'])}（看门狗不擅自修改系统设置，请运行 --audit-pmset 查看管理员命令）",
                }
            )

        notify_res = dispatch_notifications(cfg, alerts, dry_run=dry_run, now=current_ts)

        report = {
            "timestamp": iso_now(current_ts),
            "dry_run": dry_run,
            "disk": disk,
            "load": load,
            "memory": mem,
            "active_builds": active_builds,
            "worktree_targets": {k: v for k, v in targets.items() if k != "items"},
            "worktree_target_items": targets["items"],
            "checkpoints": {
                "total_refs": checkpoints["total_refs"],
                "prunable_count": checkpoints["prunable_count"],
                "per_repo": checkpoints["per_repo"],
            },
            "cleanup": cleanup_result,
            "throttle": throttle_result,
            "services": services,
            "pmset_ok": pmset_report.get("ok"),
            "pmset_missing_critical": pmset_report.get("missing_critical", []),
            "alerts": alerts,
            "notifications": notify_res,
        }

        summary_line = (
            f"[{report['timestamp']}]"
            f"{' [DRY-RUN]' if dry_run else ''} "
            f"disk_avail={disk['avail_gib']}GiB "
            f"load={load['load1']}/{load['load5']}/{load['load15']}({load['ncpu']}c) "
            f"mem_free={mem['free_pct']}%({mem['pressure_name']}) "
            f"targets={targets['total_gib']}GiB(arch={targets['archived_gib']}GiB) "
            f"cp={checkpoints['total_refs']}(prune={checkpoints['prunable_count']}) "
            f"mode={throttle_result['mode']} "
            f"hermeshd={'ok' if hd['healthy'] else 'FAIL'} "
            f"ssh={'ok' if ssh['healthy'] else 'FAIL'} "
            f"alerts={len(alerts)}"
        )
        if not dry_run:
            append_log(cfg.watchdog_log, summary_line)
            atomic_write_json(cfg.status_file, report)
        report["summary_line"] = summary_line
        return report
    finally:
        try:
            fcntl.flock(lock_fh.fileno(), fcntl.LOCK_UN)
        finally:
            lock_fh.close()


def format_status_text(cfg: WatchdogConfig) -> str:
    data = read_json_file(cfg.status_file, None)
    if not data:
        return f"尚无巡检快照（{cfg.status_file} 不存在）。请先执行 --once。"
    d = data["disk"]
    l = data["load"]
    m = data["memory"]
    t = data["worktree_targets"]
    cp = data["checkpoints"]
    th = data["throttle"]
    sv = data["services"]
    lines = [
        f"=== MacMini 看门狗最新巡检（{data['timestamp']}） ===",
        f"磁盘根分区：可用 {d['avail_gib']} GiB / 总量 {d['total_gib']} GiB（已用 {d['used_pct']}%）",
        f"系统负载：{l['load1']} / {l['load5']} / {l['load15']}（{l['ncpu']} 核，1m比={l['load1_ratio']}）",
        f"内存压力：free={m['free_pct']}%，level={m['pressure_name']}，swap={m['swap_used_mib']}/{m['swap_total_mib']} MiB",
        f"worktree target：总计 {t['total_gib']} GiB（活跃 {t['active_gib']} GiB / 已归档 {t['archived_gib']} GiB，共 {t['count']} 处）",
        f"checkpoint 引用：共 {cp['total_refs']} 个（可安全清理 {cp['prunable_count']} 个）",
        f"编译限流态：{th['mode']}（pause_flag={'存在' if cfg.pause_flag_file.exists() else '无'}，cargo jobs={read_cargo_build_jobs(cfg.cargo_config)}）",
        f"核心服务：hermeshd={'正常' if sv['hermeshd']['healthy'] else '异常'} | SSH(22)={'正常' if sv['ssh']['healthy'] else '异常'} | Tailscale={'正常' if sv['tailscale']['healthy'] else '异常'}",
        f"Mole 路径：{cfg.mo_bin}（允许子命令：{','.join(cfg.mo_subcommands)}，严禁 purge）",
        f"配置文件：{cfg.config_file}",
        f"日志目录：{cfg.log_dir}",
    ]
    if data.get("alerts"):
        lines.append("当前告警：")
        for a in data["alerts"]:
            lines.append(f"  - [{a['level']}] {a['summary']}")
    else:
        lines.append("当前告警：无")
    return "\n".join(lines)


def format_pmset_audit_text(report: Dict[str, Any]) -> str:
    lines = ["=== MacMini pmset 只读检查（绝不擅自修改系统设置） ==="]
    if report.get("error"):
        lines.append(f"检查失败：{report['error']}")
        return "\n".join(lines)
    for c in report["checks"]:
        mark = "OK" if c["status"] == "ok" else ("必改" if c["status"] == "action_required" else "建议")
        note = f" {c['note']}" if c.get("note") else ""
        lines.append(
            f"  [{mark}] {c['key']}（{c['label']}）：当前={c['current']}{note}，建议={c['recommended']} —— {c['reason']}"
        )
    lines.append("")
    lines.append("需管理员密码手动执行的命令清单（复制后在交互终端执行）：")
    for idx, item in enumerate(report["admin_commands"], 1):
        lines.append(f"  {idx}. {item['desc']}")
        lines.append(f"     {item['command']}")
    return "\n".join(lines)


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="DevPulse MacMini 性能与可用性看门狗")
    parser.add_argument("--config", type=str, default=None, help="自定义配置文件路径（默认 ~/.config/devpulse-watchdog/watchdog.env）")
    parser.add_argument("--once", action="store_true", help="执行一次完整巡检（默认行为）")
    parser.add_argument("--dry-run", action="store_true", help="演练模式：不删文件、不改 cargo 配置、不重启服务、不发外发告警")
    parser.add_argument("--force-clean", action="store_true", help="强制执行一次磁盘清理（仍遵守构建互斥与 --dry-run）")
    parser.add_argument("--status", action="store_true", help="查看最近一次巡检状态摘要")
    parser.add_argument("--audit-pmset", action="store_true", help="只读核查 pmset 设置并输出需管理员密码的命令清单")
    parser.add_argument("--test-notify", action="store_true", help="发送一条测试通知验证现有通知渠道")
    parser.add_argument("--json", action="store_true", help="以 JSON 格式输出结果")
    args = parser.parse_args(argv)

    cfg = WatchdogConfig.load(Path(args.config) if args.config else None)

    if args.audit_pmset:
        report = audit_pmset(cfg.subprocess_env())
        print(json.dumps(report, ensure_ascii=False, indent=2) if args.json else format_pmset_audit_text(report))
        return 0 if report.get("ok") else 1

    if args.status:
        if args.json:
            print(json.dumps(read_json_file(cfg.status_file, {}), ensure_ascii=False, indent=2))
        else:
            print(format_status_text(cfg))
        return 0

    if args.test_notify:
        subject = "[MacMini看门狗/TEST] 通知渠道连通性测试"
        body = f"这是一条来自 MacMini 性能看门狗的连通性测试消息。\n时间：{iso_now()}\n主机：{socket.gethostname()}"
        ok_h, detail_h = send_hermesh_alert(cfg, subject, body)
        ok_o, detail_o = send_osascript_alert(cfg, subject, body)
        res = {"hermesh": {"ok": ok_h, "detail": detail_h}, "osascript": {"ok": ok_o, "detail": detail_o}}
        if cfg.webhook_url:
            ok_w, detail_w = send_webhook_alert(cfg, subject, body)
            res["webhook"] = {"ok": ok_w, "detail": detail_w}
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return 0 if ok_h else 1

    report = run_watchdog_tick(cfg, dry_run=args.dry_run, force_clean=args.force_clean)
    if args.json:
        print(json.dumps(report, ensure_ascii=False, indent=2))
    else:
        print(report.get("summary_line", json.dumps(report, ensure_ascii=False)))
        if args.dry_run:
            print(json.dumps({"cleanup": report.get("cleanup"), "throttle": report.get("throttle"), "alerts": report.get("alerts")}, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
