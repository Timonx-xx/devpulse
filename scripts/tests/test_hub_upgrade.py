"""Hub 更新脚本测试：用本地临时仓库和假的 docker / curl，不碰真实容器与外网。

运行：python3 scripts/tests/test_hub_upgrade.py
"""
import json
import os
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "deploy/hub/devpulse-upgrade.sh"


class HubUpgradeTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.meminfo = self.root / "meminfo"
        self.write_meminfo(total_mb=8192, avail_mb=4096)
        self.env = {
            **{k: v for k, v in os.environ.items() if not k.startswith("GIT_")},
            "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null",
            "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.com",
            "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.com",
            "DEVPULSE_MEMINFO_FILE": str(self.meminfo),
        }
        self.src, self.dep = self.root / "src", self.root / "deploy"
        self.git(self.root, "init", "-q", "-b", "v2-rust", str(self.src))
        self.commit("one")
        # 旧部署：只克隆了后来被删除的旧分支
        self.git(self.root, "clone", "-q", "--single-branch", "-b", "v2-rust", str(self.src), str(self.dep))
        self.git(self.src, "branch", "-m", "v2-rust", "main")
        self.conf = self.root / "upgrade.conf"
        self.write_conf("main")
        self.bin = self.root / "bin"
        self.bin.mkdir()
        # 假容器：默认支持镜像优先路径与显式编译路径，重建时记下传入的提交
        self.running = self.root / "running"
        self.running.write_text(self.head(self.dep))
        self.stub("docker", self.default_docker_stub())
        self.live = f"""printf '{{"ok":true,"commit":"%s"}}\\n' "$(cat "{self.running}")" """
        self.stub("curl", self.live)

    def default_docker_stub(self):
        return f'''echo "$@" >> "{self.root}/docker.log"
case "$1 $2" in
  "compose config") echo "$DEVPULSE_HUB_IMAGE" ;;
  "pull "*) exit 0 ;;
  "image inspect") echo "$DEVPULSE_BUILD_COMMIT" ;;
  "compose build") printf 'jobs=%s codegen=%s\\n' "$CARGO_BUILD_JOBS" "$CARGO_CODEGEN_UNITS" > "{self.root}/build.env" ;;
  "compose up") printf %s "$DEVPULSE_BUILD_COMMIT" > "{self.running}" ;;
esac'''

    def write_meminfo(self, total_mb, avail_mb, swap_mb=0):
        self.meminfo.write_text(
            f"MemTotal:       {total_mb * 1024} kB\n"
            f"MemFree:        {avail_mb * 1024} kB\n"
            f"MemAvailable:   {avail_mb * 1024} kB\n"
            f"SwapFree:       {swap_mb * 1024} kB\n"
        )

    def git(self, cwd, *args):
        return subprocess.run(["git", *args], cwd=cwd, env=self.env, check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, text):
        (self.src / "file.txt").write_text(text)
        self.git(self.src, "add", ".")
        self.git(self.src, "commit", "-q", "-m", text)

    def stub(self, name, body):
        path = self.bin / name
        path.write_text(f"#!/bin/sh\n{body}\n")
        path.chmod(0o755)

    def write_conf(self, branch, extra=""):
        self.conf.write_text(
            f"# 注释\nDEPLOY_DIR={self.dep}\nBRANCH={branch}\nLOG_FILE={self.root}/up.log\n"
            f"STATE_DIR={self.root}/state\nHEALTH_TRIES=1\n{extra}")

    def run_cmd(self, cmd):
        env = {**self.env, "PATH": f"{self.bin}:{self.env['PATH']}", "DEVPULSE_UPGRADE_CONF": str(self.conf)}
        r = subprocess.run(["bash", str(SCRIPT), cmd], env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(len(r.stdout.strip().splitlines()), 1, r.stdout + r.stderr)
        return r.returncode, json.loads(r.stdout)

    def head(self, repo):
        return self.git(repo, "rev-parse", "HEAD")

    def test_defaults_to_main_without_branch_setting(self):
        self.conf.write_text("".join(l for l in self.conf.read_text().splitlines(True) if not l.startswith("BRANCH")))
        self.commit("two")
        code, out = self.run_cmd("check")
        self.assertEqual((code, out["status"], out["branch"]), (0, "update_available", "main"))
        self.assertEqual(out["remote"], self.head(self.src))

    def test_legacy_branch_is_migrated_with_backup(self):
        for old in ("v2-rust", "origin/v2-rust", '"v2-rust"  # 旧分支'):
            with self.subTest(old=old):
                for stale in self.root.glob("upgrade.conf.bak-*"):
                    stale.unlink()
                self.write_conf(old)
                before = self.conf.read_text()
                _, out = self.run_cmd("check")
                self.assertEqual((out["status"], out["branch"]), ("up_to_date", "main"))
                self.assertIn("\nBRANCH=main\n", self.conf.read_text())
                self.assertEqual([b.read_text() for b in self.root.glob("upgrade.conf.bak-*")], [before])
                self.assertIn("改为跟踪 main", (self.root / "up.log").read_text())

    def test_empty_remote_version_is_a_failure(self):
        self.write_conf("no-such-branch")
        code, out = self.run_cmd("check")
        self.assertEqual((code, out["status"], out["remote"], out["error_class"]), (1, "check_failed", "", "校验"))
        self.assertIn("no-such-branch", out["reason"])

    def test_unreachable_remote_is_a_failure_and_hides_account(self):
        self.git(self.dep, "remote", "set-url", "origin", "ftp://demo-account@127.0.0.1:1/x.git")
        code, out = self.run_cmd("check")
        self.assertEqual((code, out["status"], out["error_class"]), (1, "check_failed", "网络"))
        self.assertIn("连接远端仓库失败", out["reason"])
        self.assertNotIn("demo-account", json.dumps(out) + (self.root / "up.log").read_text())

    def test_missing_deploy_dir_is_a_failure(self):
        self.conf.write_text(self.conf.read_text().replace(str(self.dep), str(self.root / "nope")))
        code, out = self.run_cmd("check")
        self.assertEqual((code, out["status"]), (1, "check_failed"))

    def test_upgrade_defaults_to_image_mode_even_without_image_repo_in_conf(self):
        old = self.head(self.dep)
        self.write_conf("v2-rust")
        self.commit("two")
        new_rev = self.head(self.src)
        code, out = self.run_cmd("upgrade")
        self.assertEqual((code, out["status"]), (0, "up_to_date"))
        self.assertEqual(self.head(self.dep), new_rev)
        self.assertEqual(self.git(self.dep, "branch", "--show-current"), "main")
        self.assertIn(old, self.git(self.dep, "for-each-ref", "refs/devpulse-upgrade"))
        dlog = (self.root / "docker.log").read_text()
        self.assertIn(f"pull ghcr.io/timonx-xx/devpulse-hub:sha-{new_rev}", dlog)
        self.assertNotIn("compose build", dlog)
        self.assertIn("compose up -d --no-build --pull never", dlog)
        self.assertEqual(self.run_cmd("check")[1]["status"], "up_to_date")

    def test_failed_rebuild_or_health_never_reports_up_to_date(self):
        self.commit("two")
        self.stub("docker", "echo boom; exit 1")
        code, out = self.run_cmd("upgrade")
        self.assertEqual((code, out["status"]), (1, "upgrade_failed"))
        self.assertEqual(self.run_cmd("check")[1]["status"], "upgrade_incomplete")
        self.stub("docker", self.default_docker_stub())
        self.stub("curl", "exit 7")
        self.assertEqual(self.run_cmd("upgrade")[1]["status"], "upgrade_failed")
        self.stub("curl", self.live)
        self.assertEqual(self.run_cmd("upgrade")[1]["status"], "up_to_date")
        self.assertEqual(self.run_cmd("check")[1]["status"], "up_to_date")

    def test_same_commit_but_old_program_is_not_up_to_date(self):
        # 手动 git pull 过：源码最新、容器 healthy，但程序还是旧的
        for body, hint in (("""echo '{"ok":true,"features":["owner"]}'""", "旧程序"),
                           ("""echo '{"ok":true,"commit":"0123456789abcdef"}'""", "01234567"), ("exit 7", "连不上")):
            with self.subTest(hint=hint):
                self.stub("curl", body)
                _, out = self.run_cmd("check")
                self.assertEqual(out["status"], "upgrade_incomplete")
                self.assertIn(hint, out["reason"])
        # 重建后仍不是新程序：不得报成功
        self.stub("curl", """echo '{"ok":true,"features":["owner"]}'""")
        self.assertEqual(self.run_cmd("upgrade")[1]["status"], "upgrade_failed")
        self.stub("curl", self.live)
        self.assertEqual(self.run_cmd("upgrade")[1]["status"], "up_to_date")
        self.assertIn("compose up -d --no-build --pull never", (self.root / "docker.log").read_text())
        # 自行构建、没有传入提交：无从核对，不拦截
        self.stub("curl", """echo '{"ok":true,"commit":null}'""")
        self.assertEqual(self.run_cmd("check")[1]["status"], "up_to_date")

    def test_build_mode_requires_explicit_allow_source_build_switch(self):
        self.commit("two")
        self.write_conf("main", "UPGRADE_MODE=build\n")
        code, out = self.run_cmd("upgrade")
        self.assertEqual((code, out["status"], out["error_class"]), (1, "upgrade_failed", "配置"))
        self.assertIn("ALLOW_SOURCE_BUILD=true", out["reason"])
        self.assertFalse((self.root / "docker.log").exists())

    def test_build_mode_memory_precheck_blocks_low_ram_and_passes_jobs_limit(self):
        self.commit("two")
        self.write_conf("main", "UPGRADE_MODE=build\nALLOW_SOURCE_BUILD=true\nCARGO_BUILD_JOBS=2\nCARGO_CODEGEN_UNITS=1\nMIN_BUILD_MEM_MB=2048\n")
        # 1) 内存不足（1024 MiB < 2048 MiB）：直接报 OOM 拒绝硬编，绝不调用 docker compose build
        self.write_meminfo(total_mb=2048, avail_mb=1024)
        code, out = self.run_cmd("upgrade")
        self.assertEqual((code, out["status"], out["error_class"]), (1, "upgrade_failed", "OOM"))
        self.assertIn("[OOM]", out["reason"])
        self.assertIn("可用内存不足", out["reason"])
        self.assertIn("分类：OOM", (self.root / "up.log").read_text())
        self.assertFalse((self.root / "docker.log").exists())

        # 2) 内存充足（4096 MiB >= 2048 MiB）：允许编译并透传 CARGO_BUILD_JOBS / CARGO_CODEGEN_UNITS
        self.write_meminfo(total_mb=8192, avail_mb=4096)
        code, out = self.run_cmd("upgrade")
        self.assertEqual((code, out["status"]), (0, "up_to_date"))
        self.assertEqual((self.root / "build.env").read_text().strip(), "jobs=2 codegen=1")
        self.assertIn("compose build devpulse-hub", (self.root / "docker.log").read_text())

    def test_build_sigkill_137_is_classified_as_oom_not_timeout(self):
        self.commit("two")
        self.write_conf("main", "UPGRADE_MODE=build\nALLOW_SOURCE_BUILD=true\nBUILD_TIMEOUT=60\n")
        self.stub("docker", f'''echo "$@" >> "{self.root}/docker.log"
echo "rustc killed by SIGKILL" >&2
exit 137''')
        code, out = self.run_cmd("upgrade")
        self.assertEqual((code, out["status"], out["error_class"]), (1, "upgrade_failed", "OOM"))
        self.assertIn("[OOM]", out["reason"])
        self.assertIn("SIGKILL/OOM", out["reason"])
        self.assertNotIn("超时", out["reason"])
        self.assertNotIn("compose up", (self.root / "docker.log").read_text())
        self.assertIn("分类：OOM", (self.root / "up.log").read_text())

    def test_stuck_index_times_out_before_switch_and_classifies_network(self):
        self.commit("two")
        self.write_conf("main", "UPGRADE_MODE=build\nALLOW_SOURCE_BUILD=true\nBUILD_TIMEOUT=2\nHEARTBEAT=1\n")
        self.stub("docker", f'''echo "$@" >> "{self.root}/docker.log"
echo "Updating crates.io index https://user:secret@example.org" >&2
sleep 30''')
        code, out = self.run_cmd("upgrade")
        self.assertEqual((code, out["status"], out["error_class"]), (1, "upgrade_failed", "网络"))
        self.assertIn("构建 超时", out["reason"])
        self.assertIn("未切换", out["reason"])
        self.assertEqual((self.root / "docker.log").read_text().strip(), "compose build devpulse-hub")
        log = (self.root / "up.log").read_text()
        self.assertIn("Updating crates.io index", log)
        self.assertIn("心跳", log)
        self.assertIn("分类：网络", log)
        self.assertNotIn("secret", log)
        self.assertEqual(self.run_cmd("check")[1]["status"], "upgrade_incomplete")

    def test_cancel_and_lock(self):
        self.commit("two")
        self.stub("docker", f'''echo "$@" >> "{self.root}/docker.log"
case "$1 $2" in
  "compose config") echo "$DEVPULSE_HUB_IMAGE" ;;
  "pull "*) echo waiting; sleep 15 ;;
esac''')
        env = {**self.env, "PATH": f"{self.bin}:{self.env['PATH']}", "DEVPULSE_UPGRADE_CONF": str(self.conf)}
        with subprocess.Popen(["bash", str(SCRIPT), "upgrade"], env=env, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True) as proc:
            log = self.root / "up.log"
            for _ in range(100):
                if log.exists() and "waiting" in log.read_text():
                    break
                time.sleep(.05)
            self.assertIn("waiting", log.read_text())
            self.assertIn("请勿重复", self.run_cmd("check")[1]["reason"])
            self.assertIn("请勿重复", self.run_cmd("upgrade")[1]["reason"])
            proc.terminate()
            stdout, _ = proc.communicate(timeout=5)
            parsed = json.loads(stdout)
            self.assertEqual(parsed["error_class"], "取消")
            self.assertIn("已取消", parsed["reason"])
            self.assertNotIn(" up ", (self.root / "docker.log").read_text())

    def test_switch_timeout_and_unknown_commit_require_recovery_hint(self):
        self.commit("two")
        self.conf.write_text(self.conf.read_text() + "SWITCH_TIMEOUT=1\n")
        self.stub("docker", '''case "$1 $2" in
  "compose config") echo "$DEVPULSE_HUB_IMAGE" ;;
  "pull "*) exit 0 ;;
  "image inspect") echo "$DEVPULSE_BUILD_COMMIT" ;;
  "compose up") sleep 30 ;;
esac''')
        self.assertIn("不自动回滚", self.run_cmd("upgrade")[1]["reason"])
        self.stub("docker", '''case "$1 $2" in
  "compose config") echo "$DEVPULSE_HUB_IMAGE" ;;
  "pull "*) exit 0 ;;
  "image inspect") echo "$DEVPULSE_BUILD_COMMIT" ;;
  "compose up") exit 0 ;;
esac''')
        self.stub("curl", """echo '{"ok":true,"commit":null}'""")
        out = self.run_cmd("upgrade")[1]
        self.assertEqual(out["error_class"], "校验")
        self.assertIn("恢复冷备", out["reason"])

        self.running.write_text(self.head(self.src)[:8])
        self.stub("curl", self.live)
        out = self.run_cmd("upgrade")[1]
        self.assertEqual(out["error_class"], "校验")
        self.assertIn("完整提交", out["reason"])

    def test_prebuilt_image_failure_classifications_and_never_falls_back_to_build(self):
        self.commit("two")
        self.conf.write_text(self.conf.read_text() + "IMAGE_REPO=ghcr.io/test/devpulse-hub\n")
        image = "ghcr.io/test/devpulse-hub:sha-" + self.head(self.src)
        cases = [
            ("denied", "echo 'Error response from daemon: Head ... denied' >&2; exit 1", "权限"),
            ("net", "echo 'dial tcp 140.82.114.4:443: i/o timeout' >&2; exit 1", "网络"),
            ("missing", "echo 'manifest unknown' >&2; exit 1", "校验"),
            ("wrong_rev", "exit 0", "校验"),
            ("ok", "exit 0", ""),
        ]
        for mode, pull_cmd, expected_class in cases:
            with self.subTest(mode=mode):
                if (self.root / "docker.log").exists():
                    (self.root / "docker.log").unlink()
                self.stub("docker", f'''echo "$@" >> "{self.root}/docker.log"
case "$1 $2" in
  "compose config") echo "$DEVPULSE_HUB_IMAGE" ;;
  "pull "*) {pull_cmd} ;;
  "image inspect") if [ "{mode}" = wrong_rev ]; then echo wrong; else echo "$DEVPULSE_BUILD_COMMIT"; fi ;;
  "compose up") printf %s "$DEVPULSE_BUILD_COMMIT" > "{self.running}" ;;
esac''')
                code, out = self.run_cmd("upgrade")
                log = (self.root / "docker.log").read_text()
                self.assertIn("pull " + image, log)
                self.assertNotIn("compose build", log)
                if mode != "ok":
                    self.assertEqual(code, 1)
                    self.assertEqual(out["error_class"], expected_class)
                    self.assertIn(f"[{expected_class}]", out["reason"])
                    self.assertIn("未切换", out["reason"])
                    self.assertNotIn("compose up", log)
                else:
                    self.assertEqual(out["status"], "up_to_date")
                    self.assertIn("compose up -d --no-build --pull never", log)

    def test_local_changes_block_upgrade_untouched(self):
        self.commit("two")
        (self.dep / "file.txt").write_text("本地改动")
        before = self.head(self.dep)
        code, out = self.run_cmd("upgrade")
        self.assertEqual((code, out["status"], out["error_class"]), (1, "upgrade_failed", "配置"))
        self.assertIn("本地改动", out["reason"])
        self.assertEqual((self.head(self.dep), (self.dep / "file.txt").read_text()), (before, "本地改动"))


if __name__ == "__main__":
    unittest.main()
