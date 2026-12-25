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
        self.env = {
            **{k: v for k, v in os.environ.items() if not k.startswith("GIT_")},
            "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null",
            "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.com",
            "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.com",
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
        # 假容器：重建时记下传入的提交，健康检查照实上报
        self.running = self.root / "running"
        self.running.write_text(self.head(self.dep))
        self.stub("docker", f'echo "$@" >> "{self.root}/docker.log"; printf %s "$DEVPULSE_BUILD_COMMIT" > "{self.running}"')
        self.live = f"""printf '{{"ok":true,"commit":"%s"}}\\n' "$(cat "{self.running}")" """
        self.stub("curl", self.live)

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

    def write_conf(self, branch):
        self.conf.write_text(
            f"# 注释\nDEPLOY_DIR={self.dep}\nBRANCH={branch}\nLOG_FILE={self.root}/up.log\n"
            f"STATE_DIR={self.root}/state\nHEALTH_TRIES=1\n")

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
        self.assertEqual((code, out["status"], out["remote"]), (1, "check_failed", ""))
        self.assertIn("no-such-branch", out["reason"])

    def test_unreachable_remote_is_a_failure_and_hides_account(self):
        self.git(self.dep, "remote", "set-url", "origin", "ftp://demo-account@127.0.0.1:1/x.git")
        code, out = self.run_cmd("check")
        self.assertEqual((code, out["status"]), (1, "check_failed"))
        self.assertIn("连接远端仓库失败", out["reason"])
        self.assertNotIn("demo-account", json.dumps(out) + (self.root / "up.log").read_text())

    def test_missing_deploy_dir_is_a_failure(self):
        self.conf.write_text(self.conf.read_text().replace(str(self.dep), str(self.root / "nope")))
        code, out = self.run_cmd("check")
        self.assertEqual((code, out["status"]), (1, "check_failed"))

    def test_upgrade_moves_single_branch_clone_to_main(self):
        old = self.head(self.dep)
        self.write_conf("v2-rust")
        self.commit("two")
        code, out = self.run_cmd("upgrade")
        self.assertEqual((code, out["status"]), (0, "up_to_date"))
        self.assertEqual(self.head(self.dep), self.head(self.src))
        self.assertEqual(self.git(self.dep, "branch", "--show-current"), "main")
        self.assertIn(old, self.git(self.dep, "for-each-ref", "refs/devpulse-upgrade"))
        self.assertIn("compose up -d --no-build --pull never", (self.root / "docker.log").read_text())
        self.assertEqual(self.run_cmd("check")[1]["status"], "up_to_date")

    def test_failed_rebuild_or_health_never_reports_up_to_date(self):
        self.commit("two")
        self.stub("docker", "echo boom; exit 1")
        code, out = self.run_cmd("upgrade")
        self.assertEqual((code, out["status"]), (1, "upgrade_failed"))
        self.assertEqual(self.run_cmd("check")[1]["status"], "upgrade_incomplete")
        self.stub("docker", f'printf %s "$DEVPULSE_BUILD_COMMIT" > "{self.running}"')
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

    def test_stuck_index_times_out_before_switch(self):
        self.commit("two")
        self.conf.write_text(self.conf.read_text() + "BUILD_TIMEOUT=2\nHEARTBEAT=1\n")
        self.stub("docker", f'''echo "$@" >> "{self.root}/docker.log"
echo "Updating crates.io index https://user:secret@example.org" >&2
sleep 30''')
        code, out = self.run_cmd("upgrade")
        self.assertEqual((code, out["status"]), (1, "upgrade_failed"))
        self.assertIn("构建 超时", out["reason"])
        self.assertIn("未切换", out["reason"])
        self.assertEqual((self.root / "docker.log").read_text().strip(), "compose build devpulse-hub")
        log = (self.root / "up.log").read_text()
        self.assertIn("Updating crates.io index", log)
        self.assertIn("心跳", log)
        self.assertNotIn("secret", log)
        self.assertEqual(self.run_cmd("check")[1]["status"], "upgrade_incomplete")

    def test_cancel_and_lock(self):
        self.commit("two")
        self.stub("docker", f'''echo "$@" >> "{self.root}/docker.log"
echo waiting
sleep 15''')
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
            self.assertIn("已取消", json.loads(stdout)["reason"])
            self.assertNotIn(" up ", (self.root / "docker.log").read_text())

    def test_switch_timeout_and_unknown_commit_require_recovery_hint(self):
        self.commit("two")
        self.conf.write_text(self.conf.read_text() + "SWITCH_TIMEOUT=1\n")
        self.stub("docker", 'if [ "$2" = up ]; then sleep 30; fi')
        self.assertIn("不自动回滚", self.run_cmd("upgrade")[1]["reason"])
        self.stub("docker", "exit 0")
        self.stub("curl", """echo '{"ok":true,"commit":null}'""")
        self.assertIn("恢复冷备", self.run_cmd("upgrade")[1]["reason"])

        self.running.write_text(self.head(self.src)[:8])
        self.stub("curl", self.live)
        self.assertIn("完整提交", self.run_cmd("upgrade")[1]["reason"])

    def test_prebuilt_image_is_checked_and_never_falls_back_to_build(self):
        self.commit("two")
        self.conf.write_text(self.conf.read_text() + "IMAGE_REPO=ghcr.io/test/devpulse-hub\n")
        image = "ghcr.io/test/devpulse-hub:sha-" + self.head(self.src)
        for mode in ("denied", "wrong", "ok"):
            self.stub("docker", f'''echo "$@" >> "{self.root}/docker.log"
case "$1 $2" in
  "compose config") echo "$DEVPULSE_HUB_IMAGE" ;;
  "pull "*) if [ "{mode}" = denied ]; then exit 1; fi ;;
  "image inspect") if [ "{mode}" = wrong ]; then echo wrong; else echo "$DEVPULSE_BUILD_COMMIT"; fi ;;
  "compose up") printf %s "$DEVPULSE_BUILD_COMMIT" > "{self.running}" ;;
esac''')
            code, out = self.run_cmd("upgrade")
            log = (self.root / "docker.log").read_text()
            self.assertIn("pull " + image, log)
            self.assertNotIn("compose build", log)
            if mode != "ok":
                self.assertEqual(code, 1)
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
        self.assertEqual((code, out["status"]), (1, "upgrade_failed"))
        self.assertIn("本地改动", out["reason"])
        self.assertEqual((self.head(self.dep), (self.dep / "file.txt").read_text()), (before, "本地改动"))


if __name__ == "__main__":
    unittest.main()
