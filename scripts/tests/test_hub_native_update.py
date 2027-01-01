"""DevPulse Hub 原生二进制一键更新脚本测试（全本地隔离，不访问外网与真实 systemd）。

运行：python3 scripts/tests/test_hub_native_update.py
"""
import hashlib
import json
import os
import stat
import subprocess
import tarfile
import tempfile
import time
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "deploy/hub/native/devpulse-hub-update.sh"
OLD_COMMIT = "1111111111111111111111111111111111111111"
NEW_COMMIT = "2222222222222222222222222222222222222222"
BAD_COMMIT = "3333333333333333333333333333333333333333"


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class HubNativeUpdateTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.release_dir = self.root / "release"
        self.release_dir.mkdir()
        self.install_dir = self.root / "bin"
        self.install_dir.mkdir()
        self.stub_dir = self.root / "stubs"
        self.stub_dir.mkdir()
        self.backup_dir = self.root / "backups"
        self.state_dir = self.root / "state"
        self.log_file = self.root / "update.log"
        self.bin_path = self.install_dir / "devpulse-hub"
        self.running_commit_file = self.root / "running_commit"
        self.restart_mode_file = self.root / "restart_mode"
        self.health_mode_file = self.root / "health_mode"
        self.restart_log = self.root / "restart.log"
        self.data_dir = self.root / "data"
        self.data_dir.mkdir()

        self.write_fake_binary(self.bin_path, OLD_COMMIT)
        self.running_commit_file.write_text(OLD_COMMIT)
        self.restart_mode_file.write_text("ok")
        self.health_mode_file.write_text("ok")

        self.install_curl_stub()
        self.restart_cmd = self.make_restart_cmd()
        self.conf = self.root / "update.conf"
        self.write_conf()

        self.base_env = {
            **os.environ,
            "PATH": f"{self.stub_dir}:{os.environ['PATH']}",
            "DEVPULSE_NATIVE_UPDATE_CONF": str(self.conf),
        }

    def write_fake_binary(self, path: Path, commit: str, broken: bool = False):
        if broken:
            path.write_text("#!/bin/sh\nexit 126\n")
        else:
            path.write_text(
                f"#!/bin/sh\n"
                f"if [ \"$1\" = \"--help\" ]; then echo 'devpulse-hub mock {commit}'; exit 0; fi\n"
                f"echo '{commit}'\n"
            )
        path.chmod(0o755)

    def build_release(
        self,
        tag: str = "v0.2.68-v2-rust.22222222",
        commit: str = NEW_COMMIT,
        arch: str = "x86_64",
        broken_bin: bool = False,
        tamper_tarball: bool = False,
        tamper_manifest: bool = False,
        legacy_only: bool = False,
    ):
        prefix = "devpulse-hub" if legacy_only else "miaomo-hub"
        work = self.root / f"pkg-{time.time_ns()}"
        work.mkdir()
        bin_file = work / "devpulse-hub"
        self.write_fake_binary(bin_file, commit, broken=broken_bin)

        x86_name = f"{prefix}-linux-x86_64-musl.tar.gz"
        arm_name = f"{prefix}-linux-aarch64-musl.tar.gz"
        for name in (x86_name, arm_name):
            tar_path = self.release_dir / name
            with tarfile.open(tar_path, "w:gz") as tf:
                tf.add(bin_file, arcname="devpulse-hub")

        x86_sha = sha256_file(self.release_dir / x86_name)
        arm_sha = sha256_file(self.release_dir / arm_name)
        manifest = {
            "tag": tag,
            "version": tag.lstrip("v"),
            "commit": commit,
            "published_at": "2026-12-26T04:00:00Z",
            "assets": {
                "linux-x86_64-musl": {
                    "file": x86_name,
                    "sha256": x86_sha,
                    "size": (self.release_dir / x86_name).stat().st_size,
                },
                "linux-aarch64-musl": {
                    "file": arm_name,
                    "sha256": arm_sha,
                    "size": (self.release_dir / arm_name).stat().st_size,
                },
            },
        }
        # 新版本同时附带旧名清单，供已部署的旧更新脚本读取；旧版本只有旧名
        for name in {prefix, "devpulse-hub"}:
            manifest_path = self.release_dir / f"{name}-manifest.json"
            manifest_path.write_text(json.dumps(manifest, indent=2) + "\n")
            (self.release_dir / f"{name}-SHA256SUMS.txt").write_text(
                f"{x86_sha}  {x86_name}\n"
                f"{arm_sha}  {arm_name}\n"
                f"{sha256_file(manifest_path)}  {name}-manifest.json\n"
            )

        if tamper_tarball:
            target = self.release_dir / f"{prefix}-linux-{arch}-musl.tar.gz"
            target.write_bytes(target.read_bytes() + b"CORRUPTED")
        if tamper_manifest:
            manifest_path = self.release_dir / f"{prefix}-manifest.json"
            manifest_path.write_text(manifest_path.read_text() + " ")

    def install_curl_stub(self):
        stub = self.stub_dir / "curl"
        stub.write_text(
            f"""#!/usr/bin/env bash
set -euo pipefail
out=""
url=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    --retry|--retry-delay|--connect-timeout|--max-time) shift 2 ;;
    -*) shift ;;
    *) url="$1"; shift ;;
  esac
done

if [[ "$url" == http://127.0.0.1:7878/api/health ]]; then
  mode="$(cat "{self.health_mode_file}")"
  commit="$(cat "{self.running_commit_file}")"
  case "$mode" in
    ok)
      printf '{{"ok":true,"service":"devpulse-hub","schema":8,"commit":"%s"}}\\n' "$commit"
      exit 0
      ;;
    down)
      exit 7
      ;;
    not_ok)
      printf '{{"ok":false,"commit":"%s"}}\\n' "$commit"
      exit 0
      ;;
    wrong_commit_on_new)
      if [ "$commit" = "{NEW_COMMIT}" ]; then
        printf '{{"ok":true,"service":"devpulse-hub","schema":8,"commit":"{BAD_COMMIT}"}}\\n'
      else
        printf '{{"ok":true,"service":"devpulse-hub","schema":8,"commit":"%s"}}\\n' "$commit"
      fi
      exit 0
      ;;
    down_on_new)
      if [ "$commit" = "{NEW_COMMIT}" ]; then
        exit 7
      else
        printf '{{"ok":true,"service":"devpulse-hub","schema":8,"commit":"%s"}}\\n' "$commit"
      fi
      exit 0
      ;;
  esac
fi

if [[ "$url" == mock://* ]]; then
  rel="${{url#mock://}}"
  src="{self.release_dir}/${{rel##*/}}"
  if [ ! -f "$src" ]; then
    echo "404: $src" >&2
    exit 22
  fi
  if [ -n "$out" ]; then
    cp "$src" "$out"
  else
    cat "$src"
  fi
  exit 0
fi

echo "unexpected curl url: $url" >&2
exit 1
"""
        )
        stub.chmod(0o755)

    def make_restart_cmd(self) -> str:
        script = self.root / "mock-restart.sh"
        script.write_text(
            f"""#!/usr/bin/env bash
set -euo pipefail
bin_commit="$("{self.bin_path}")"
echo "restart:${{bin_commit}}" >> "{self.restart_log}"
mode="$(cat "{self.restart_mode_file}")"
db="{self.data_dir}/hub.db"
schema="$(cat "$db" 2>/dev/null | head -c 1 || true)"
if [ "$mode" = "migrate_on_new" ]; then
  if [ "$bin_commit" = "{NEW_COMMIT}" ] && [ "$schema" = "8" ]; then
    cp "$db" "$db.pre-v9-2000.bak"
    printf '9 new-writes' > "$db"
    printf 'wal' > "$db-wal"
    printf '9 half' > "$db.pre-v9-3000.bak"
  elif [ "$bin_commit" = "{OLD_COMMIT}" ] && [ "$schema" = "9" ]; then
    exit 1
  fi
fi
if [ "$mode" = "fail_on_new" ] && [ "$bin_commit" = "{NEW_COMMIT}" ]; then
  exit 1
fi
printf '%s' "$bin_commit" > "{self.running_commit_file}"
"""
        )
        script.chmod(0o755)
        return str(script)

    def write_conf(self, extra: str = ""):
        self.conf.write_text(
            f"RELEASE_BASE_URL=mock://release\n"
            f"ARCH=x86_64\n"
            f"BIN_PATH={self.bin_path}\n"
            f"BACKUP_DIR={self.backup_dir}\n"
            f"KEEP_BACKUPS=3\n"
            f"RESTART_CMD={self.restart_cmd}\n"
            f"HEALTH_URL=http://127.0.0.1:7878/api/health\n"
            f"HEALTH_TRIES=2\n"
            f"HEALTH_INTERVAL=1\n"
            f"STATE_DIR={self.state_dir}\n"
            f"DATA_DIR={self.data_dir}\n"
            f"LOG_FILE={self.log_file}\n"
            f"{extra}"
        )

    def run_update(self, *args, env_override=None):
        env = {**self.base_env, **(env_override or {})}
        proc = subprocess.run(
            ["bash", str(SCRIPT), *args, "--json"],
            env=env,
            capture_output=True,
            text=True,
            timeout=30,
        )
        lines = [l for l in proc.stdout.strip().splitlines() if l.strip()]
        self.assertEqual(len(lines), 1, f"stdout={proc.stdout!r}\nstderr={proc.stderr!r}")
        return proc.returncode, json.loads(lines[0])

    def test_check_update_idempotent_and_backup_created(self):
        self.build_release()
        code, out = self.run_update("check")
        self.assertEqual((code, out["status"], out["target_commit"], out["running_commit"]),
                         (0, "update_available", NEW_COMMIT, OLD_COMMIT))

        code, out = self.run_update("update")
        self.assertEqual((code, out["status"], out["rolled_back"], out["running_commit"]),
                         (0, "updated", False, NEW_COMMIT))
        self.assertEqual(subprocess.check_output([str(self.bin_path)], text=True).strip(), NEW_COMMIT)
        self.assertTrue((self.backup_dir / "devpulse-hub.prev").exists())
        prev_bin = (self.backup_dir / "devpulse-hub.prev").resolve()
        self.assertEqual(subprocess.check_output([str(prev_bin)], text=True).strip(), OLD_COMMIT)

        # 再次执行应幂等返回 up_to_date，不再重复重启
        before_restarts = self.restart_log.read_text()
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"]), (0, "up_to_date"))
        self.assertEqual(self.restart_log.read_text(), before_restarts)

        code, out = self.run_update("check")
        self.assertEqual((code, out["status"]), (0, "up_to_date"))

    def test_old_release_with_only_legacy_names_still_updates(self):
        self.build_release(legacy_only=True)
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"], out["running_commit"]), (0, "updated", NEW_COMMIT))

    def test_tarball_sha256_mismatch_aborts_untouched(self):
        self.build_release(tamper_tarball=True)
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"], out["rolled_back"]), (1, "update_failed", False))
        self.assertIn("SHA-256 校验失败", out["message"])
        self.assertEqual(subprocess.check_output([str(self.bin_path)], text=True).strip(), OLD_COMMIT)
        self.assertFalse(self.restart_log.exists())

    def test_manifest_sha256_mismatch_aborts_untouched(self):
        self.build_release(tamper_manifest=True)
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"], out["rolled_back"]), (1, "update_failed", False))
        self.assertEqual(subprocess.check_output([str(self.bin_path)], text=True).strip(), OLD_COMMIT)
        self.assertFalse(self.restart_log.exists())

    def test_broken_binary_preflight_blocks_before_replace(self):
        self.build_release(broken_bin=True)
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"], out["rolled_back"]), (1, "update_failed", False))
        self.assertIn("预检失败", out["message"])
        self.assertEqual(subprocess.check_output([str(self.bin_path)], text=True).strip(), OLD_COMMIT)
        self.assertFalse(self.restart_log.exists())

    def test_restart_failure_auto_rolls_back_and_verifies_old_health(self):
        self.build_release()
        self.restart_mode_file.write_text("fail_on_new")
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"], out["rolled_back"], out["running_commit"]),
                         (1, "update_failed", True, OLD_COMMIT))
        self.assertIn("自动回滚", out["message"])
        self.assertEqual(subprocess.check_output([str(self.bin_path)], text=True).strip(), OLD_COMMIT)
        self.assertEqual(self.running_commit_file.read_text().strip(), OLD_COMMIT)

    def test_wrong_commit_in_health_triggers_auto_rollback(self):
        self.build_release()
        self.health_mode_file.write_text("wrong_commit_on_new")
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"], out["rolled_back"], out["running_commit"]),
                         (1, "update_failed", True, OLD_COMMIT))
        self.assertIn("提交号不匹配", out["message"])
        self.assertEqual(subprocess.check_output([str(self.bin_path)], text=True).strip(), OLD_COMMIT)
        self.assertEqual(self.running_commit_file.read_text().strip(), OLD_COMMIT)

    def test_health_down_after_restart_triggers_auto_rollback(self):
        self.build_release()
        self.health_mode_file.write_text("down_on_new")
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"], out["rolled_back"], out["running_commit"]),
                         (1, "update_failed", True, OLD_COMMIT))
        self.assertEqual(subprocess.check_output([str(self.bin_path)], text=True).strip(), OLD_COMMIT)
        self.assertEqual(self.running_commit_file.read_text().strip(), OLD_COMMIT)

    def seed_v8_database(self):
        db = self.data_dir / "hub.db"
        db.write_text("8 before-update")
        # 早前升级留下的备份不能被误当成本次的
        (self.data_dir / "hub.db.pre-v8-1000.bak").write_text("7 ancient")
        return db

    def test_failed_update_after_migration_restores_matching_database(self):
        db = self.seed_v8_database()
        self.build_release()
        self.restart_mode_file.write_text("migrate_on_new")
        self.health_mode_file.write_text("down_on_new")
        stop_log = self.root / "stop.log"
        self.write_conf(f"STOP_CMD=echo stop >> \"{stop_log}\"; true\n")
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"], out["rolled_back"], out["running_commit"]),
                         (1, "update_failed", True, OLD_COMMIT), out)
        self.assertEqual(db.read_text(), "8 before-update")
        self.assertFalse((self.data_dir / "hub.db-wal").exists())
        self.assertEqual(stop_log.read_text().strip(), "stop")
        failed = [p for p in self.data_dir.glob("hub.db.failed-*") if not p.name.endswith("-wal")]
        self.assertEqual([p.read_text() for p in failed], ["9 new-writes"])
        self.assertIn(str(failed[0]), out["message"])
        self.assertTrue((self.data_dir / "hub.db.pre-v9-2000.bak").exists())

    def test_failed_update_without_migration_keeps_database(self):
        db = self.seed_v8_database()
        self.build_release()
        self.health_mode_file.write_text("down_on_new")
        self.write_conf("STOP_CMD=exit 1\n")
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"], out["rolled_back"]), (1, "update_failed", True))
        self.assertEqual(db.read_text(), "8 before-update")
        self.assertEqual(list(self.data_dir.glob("hub.db.failed-*")), [])

    def test_database_not_touched_when_service_cannot_be_stopped(self):
        db = self.seed_v8_database()
        self.build_release()
        self.restart_mode_file.write_text("migrate_on_new")
        self.health_mode_file.write_text("down_on_new")
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"], out["rolled_back"]), (1, "rollback_failed", False))
        self.assertIn("hub.db.pre-v9-2000.bak", out["message"])
        self.assertEqual(db.read_text(), "9 new-writes")
        self.assertEqual(list(self.data_dir.glob("hub.db.failed-*")), [])

    def test_manual_rollback_can_restore_database(self):
        db = self.seed_v8_database()
        self.build_release()
        self.restart_mode_file.write_text("migrate_on_new")
        self.write_conf("STOP_CMD=true\n")
        code, out = self.run_update("update")
        self.assertEqual((code, out["status"]), (0, "updated"), out)

        code, out = self.run_update("rollback", "--restore-db", str(self.data_dir / "missing.bak"))
        self.assertEqual((code, out["status"]), (1, "rollback_failed"))
        self.assertEqual(db.read_text(), "9 new-writes")

        code, out = self.run_update("rollback", "--restore-db", str(self.data_dir / "hub.db.pre-v9-2000.bak"))
        self.assertEqual((code, out["status"], out["running_commit"]), (0, "rolled_back", OLD_COMMIT), out)
        self.assertEqual(db.read_text(), "8 before-update")

    def test_manual_rollback_restores_previous_binary(self):
        self.build_release()
        code, _ = self.run_update("update")
        self.assertEqual(code, 0)
        self.assertEqual(self.running_commit_file.read_text().strip(), NEW_COMMIT)

        code, out = self.run_update("rollback")
        self.assertEqual((code, out["status"], out["rolled_back"], out["running_commit"]),
                         (0, "rolled_back", True, OLD_COMMIT))
        self.assertEqual(subprocess.check_output([str(self.bin_path)], text=True).strip(), OLD_COMMIT)

    def test_fresh_install_requires_flag_and_supports_no_restart(self):
        self.build_release()
        self.bin_path.unlink()

        code, out = self.run_update("update")
        self.assertEqual((code, out["status"]), (1, "config_error"))
        self.assertIn("--install", out["message"])

        code, out = self.run_update("update", "--install", "--no-restart")
        self.assertEqual((code, out["status"]), (0, "installed"))
        self.assertTrue(self.bin_path.exists())
        self.assertTrue(os.access(self.bin_path, os.X_OK))
        self.assertEqual(subprocess.check_output([str(self.bin_path)], text=True).strip(), NEW_COMMIT)

    def test_backup_pruning_keeps_configured_count(self):
        self.write_conf("KEEP_BACKUPS=2\n")
        self.backup_dir.mkdir(parents=True, exist_ok=True)
        for ts in ("20261226010001", "20261226010002", "20261226010003"):
            (self.backup_dir / f"devpulse-hub.{ts}.ffffffff.bak").write_text(ts)
        self.build_release()
        code, _ = self.run_update("update")
        self.assertEqual(code, 0)
        baks = sorted(p.name for p in self.backup_dir.glob("devpulse-hub.*.bak"))
        self.assertEqual(len(baks), 2)
        self.assertNotIn("devpulse-hub.20261226010001.ffffffff.bak", baks)
        self.assertNotIn("devpulse-hub.20261226010002.ffffffff.bak", baks)
        self.assertIn("devpulse-hub.20261226010003.ffffffff.bak", baks)

    def test_aarch64_and_pure_shell_manifest_parsing_without_jq(self):
        self.build_release(arch="aarch64")
        # 构造不含 jq 的 PATH，强制覆盖纯 awk/sed 清单解析路径
        no_jq_dir = self.root / "no-jq-bin"
        no_jq_dir.mkdir()
        for cmd in ("bash", "sh", "env", "cat", "cp", "mv", "rm", "mkdir", "chmod", "ln", "readlink",
                    "dirname", "basename", "date", "tr", "sed", "awk", "grep", "head", "sort",
                    "find", "tar", "gzip", "mktemp", "sleep", "uname", "sha256sum", "shasum", "flock"):
            for d in os.environ["PATH"].split(":"):
                candidate = Path(d) / cmd
                if candidate.is_file() and os.access(candidate, os.X_OK):
                    target = no_jq_dir / cmd
                    if not target.exists():
                        os.symlink(candidate, target)
                    break
        code, out = self.run_update(
            "update", "--arch", "aarch64",
            env_override={"PATH": f"{self.stub_dir}:{no_jq_dir}"},
        )
        self.assertEqual((code, out["status"], out["running_commit"]), (0, "updated", NEW_COMMIT))


if __name__ == "__main__":
    unittest.main()
