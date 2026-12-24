#!/usr/bin/env python3
"""MacMini 性能看门狗与 cargo-lowprio.sh 联动单元测试（Python 3.9+ stdlib）。"""

from __future__ import annotations

import importlib.util
import json
import os
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any, Dict, List, Sequence, Tuple

REPO_ROOT = Path(__file__).resolve().parents[2]
WATCHDOG_PATH = REPO_ROOT / "scripts" / "macmini-watchdog.py"
CARGO_LOWPRIO_PATH = REPO_ROOT / "scripts" / "cargo-lowprio.sh"

_spec = importlib.util.spec_from_file_location("macmini_watchdog", WATCHDOG_PATH)
assert _spec is not None and _spec.loader is not None
wd = importlib.util.module_from_spec(_spec)
sys.modules["macmini_watchdog"] = wd
_spec.loader.exec_module(wd)


def make_test_config(tmp: Path, **overrides: Any) -> Any:
    cfg = wd.WatchdogConfig(
        config_file=tmp / "watchdog.env",
        log_dir=tmp / "logs",
        state_dir=tmp / "state",
        cargo_config=tmp / "cargo" / "config.toml",
        hermesh_dir=tmp / "hermesh",
        dev_root=tmp / "dev",
        git_repos=[],
        mo_bin=str(tmp / "bin" / "mo"),
        mo_subcommands=["clean", "optimize"],
        hermesh_bin=str(tmp / "bin" / "hermesh"),
        tailscale_bin=str(tmp / "bin" / "Tailscale"),
        safe_path=wd.DEFAULT_SAFE_PATH,
        notify_hermesh_to="Muse",
        webhook_url="",
        enable_osascript_notify=False,
        disk_warn_gib=30.0,
        disk_crit_gib=15.0,
        target_total_warn_gib=15.0,
        archived_target_clean_gib=5.0,
        checkpoint_clean_min=30,
        checkpoint_orphan_days=7,
        checkpoint_active_max_days=14,
        checkpoint_active_keep_latest=2,
        load_warn_ratio=0.85,
        load_crit_ratio=1.0,
        load_recover_ratio=0.60,
        mem_free_warn_pct=20.0,
        mem_free_crit_pct=12.0,
        mem_free_recover_pct=25.0,
        overload_ticks=2,
        recover_ticks=2,
        throttle_cargo_jobs=1,
        pause_ttl_sec=1800,
        alert_cooldown_sec=1800,
        mole_cooldown_sec=3600,
        mole_timeout_sec=60,
        restart_window_sec=600,
        max_restarts_per_window=2,
        ssh_host="127.0.0.1",
        ssh_port=22,
        ssh_try_sudo_n=True,
        check_tailscale=False,
        hermesh_service_label="com.hermesh.app.daemon",
        hermesh_app_path=str(tmp / "Hermesh.app"),
        tailscale_app_path=str(tmp / "Tailscale.app"),
    )
    for k, v in overrides.items():
        setattr(cfg, k, v)
    cfg.log_dir.mkdir(parents=True, exist_ok=True)
    cfg.state_dir.mkdir(parents=True, exist_ok=True)
    return cfg


class WatchdogMoleGuardTests(unittest.TestCase):
    def test_mole_subcommands_allow_clean_and_optimize_forbid_purge(self) -> None:
        self.assertEqual(wd.validate_mole_subcommands(["clean", "optimize"]), ["clean", "optimize"])
        with self.assertRaises(ValueError):
            wd.validate_mole_subcommands(["clean", "purge"])
        with self.assertRaises(ValueError):
            wd.validate_mole_subcommands(["purge"])
        with self.assertRaises(ValueError):
            wd.validate_mole_subcommands(["uninstall"])

    def test_mole_cleanup_runs_hardcoded_bin_and_respects_cooldown(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            fake_mo = tmp / "bin" / "mo"
            fake_mo.parent.mkdir(parents=True, exist_ok=True)
            fake_mo.write_text("#!/bin/sh\necho ok\n", encoding="utf-8")
            fake_mo.chmod(0o755)
            cfg = make_test_config(tmp, mo_bin=str(fake_mo))

            calls: List[List[str]] = []

            def fake_runner(cmd: Sequence[str], **kwargs: Any) -> Tuple[int, str, str]:
                calls.append(list(cmd))
                return 0, "done", ""

            res1 = wd.run_mole_cleanup(cfg, dry_run=False, now=10000.0, runner=fake_runner)
            self.assertEqual(res1["status"], "ok")
            self.assertEqual(calls, [[str(fake_mo), "clean"], [str(fake_mo), "optimize"]])
            self.assertFalse(any("purge" in c for c in calls))

            # 冷却期内不重复调用
            calls.clear()
            res2 = wd.run_mole_cleanup(cfg, dry_run=False, now=10500.0, runner=fake_runner)
            self.assertEqual(res2["status"], "skipped_cooldown")
            self.assertEqual(calls, [])


class WatchdogCleanupTests(unittest.TestCase):
    def test_cleanup_skips_when_active_build_running(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            cfg = make_test_config(tmp)
            target_dir = tmp / "archived_target"
            target_dir.mkdir()
            (target_dir / "artifact.bin").write_bytes(b"0" * 1024)

            res = wd.perform_disk_cleanup(
                cfg,
                targets_info={
                    "items": [
                        {
                            "session_id": "s_arch",
                            "path": str(target_dir),
                            "archived": True,
                            "size_bytes": 1024,
                            "size_gib": 0.001,
                        }
                    ]
                },
                checkpoints_info={"prunable": [{"repo": str(tmp), "ref": "refs/hermesh/checkpoints/s_arch/0"}]},
                active_builds=[{"name": "xcodebuild", "pids": [12345]}],
                dry_run=False,
            )
            self.assertFalse(res["executed"])
            self.assertEqual(res["skipped_reason"], "active_build_running")
            self.assertTrue(target_dir.exists())

    def test_cleanup_only_removes_archived_targets_and_old_checkpoints(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            machine = tmp / "hermesh" / "owner" / "profiles" / "p1" / "machine"
            wt = machine / "worktrees"
            (wt / "s_archived" / "target").mkdir(parents=True)
            (wt / "s_archived" / "target" / "big.o").write_bytes(b"a" * 4096)
            (wt / "s_active" / "target").mkdir(parents=True)
            (wt / "s_active" / "target" / "keep.o").write_bytes(b"b" * 4096)

            # 创建临时 sessions.db
            db = machine / "sessions.db"
            con = sqlite3.connect(str(db))
            con.execute(
                "CREATE TABLE sessions (session_id TEXT PRIMARY KEY, project_id TEXT, status INTEGER, archived INTEGER, pinned INTEGER, last_seq INTEGER, created_at INTEGER, updated_at INTEGER, payload BLOB)"
            )
            con.execute(
                "INSERT INTO sessions VALUES ('s_archived', 'devpulse', 5, 1, 0, 1, 1000, 1000, X'')"
            )
            con.execute(
                "INSERT INTO sessions VALUES ('s_active', 'devpulse', 4, 0, 0, 5, 2000, 2000, X'')"
            )
            con.commit()
            con.close()

            # 创建临时 git 仓与各类型 checkpoint 引用
            repo = tmp / "dev" / "repo1"
            repo.mkdir(parents=True)
            env = os.environ.copy()
            env.update(
                {
                    "GIT_AUTHOR_NAME": "Test",
                    "GIT_AUTHOR_EMAIL": "t@example.com",
                    "GIT_COMMITTER_NAME": "Test",
                    "GIT_COMMITTER_EMAIL": "t@example.com",
                }
            )
            subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True, env=env)
            (repo / "README.md").write_text("hi\n", encoding="utf-8")
            old_ts = int(time.time()) - 30 * 86400
            old_env = env.copy()
            old_env["GIT_AUTHOR_DATE"] = f"{old_ts} +0800"
            old_env["GIT_COMMITTER_DATE"] = f"{old_ts} +0800"
            subprocess.run(["git", "-C", str(repo), "add", "README.md"], check=True, env=old_env)
            subprocess.run(["git", "-C", str(repo), "commit", "-q", "-m", "old"], check=True, env=old_env)
            old_sha = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], text=True).strip()

            # 1) 已归档会话 checkpoint -> 必删
            subprocess.run(["git", "-C", str(repo), "update-ref", "refs/hermesh/checkpoints/s_archived/0", old_sha], check=True)
            # 2) 孤儿超时 checkpoint -> 必删
            subprocess.run(["git", "-C", str(repo), "update-ref", "refs/hermesh/checkpoints/s_orphan/0", old_sha], check=True)
            # 3) 活跃会话 3 个旧 checkpoint -> 保留最新 2 个（/2 和 /1），删除 /0
            for seq in (0, 1, 2):
                subprocess.run(["git", "-C", str(repo), "update-ref", f"refs/hermesh/checkpoints/s_active/{seq}", old_sha], check=True)

            cfg = make_test_config(tmp, git_repos=[repo])
            smap = wd.load_hermesh_session_archive_map(cfg.hermesh_dir)
            targets = wd.scan_worktree_targets(cfg.hermesh_dir, smap, cfg.subprocess_env())
            cps = wd.scan_checkpoint_refs([repo], smap, cfg, cfg.subprocess_env())

            self.assertEqual(targets["count"], 2)
            self.assertEqual(cps["total_refs"], 5)
            self.assertEqual(cps["prunable_count"], 3)

            res = wd.perform_disk_cleanup(cfg, targets, cps, active_builds=[], dry_run=False, run_mole=False)
            self.assertTrue(res["executed"])
            self.assertEqual(res["mole"]["status"], "skipped_disk_healthy")
            self.assertEqual(len(res["removed_targets"]), 1)
            self.assertFalse((wt / "s_archived" / "target").exists())
            self.assertTrue((wt / "s_active" / "target").exists())
            self.assertEqual(res["removed_checkpoints"], 3)

            remain_refs = subprocess.check_output(
                ["git", "-C", str(repo), "for-each-ref", "--format=%(refname)", "refs/hermesh/checkpoints"],
                text=True,
            ).splitlines()
            self.assertEqual(
                sorted(remain_refs),
                [
                    "refs/hermesh/checkpoints/s_active/1",
                    "refs/hermesh/checkpoints/s_active/2",
                ],
            )


class WatchdogOverloadThrottleTests(unittest.TestCase):
    def test_sustained_overload_downgrades_jobs_and_recovers_with_hysteresis(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            cfg = make_test_config(tmp, overload_ticks=2, recover_ticks=2, throttle_cargo_jobs=1)
            cfg.cargo_config.parent.mkdir(parents=True, exist_ok=True)
            cfg.cargo_config.write_text(
                '[build]\njobs = 4 # default\nrustc-wrapper = "/Users/timonx/.local/bin/sccache-wrapper"\nincremental = false\n\n[env]\nSCCACHE_CACHE_SIZE = "20G"\n',
                encoding="utf-8",
            )

            disk_ok = {"avail_gib": 120.0}
            load_high = {"ncpu": 12, "load1": 14.5, "load5": 11.2, "load15": 8.0, "load1_ratio": 1.21, "load5_ratio": 0.93}
            load_low = {"ncpu": 12, "load1": 3.0, "load5": 3.5, "load15": 4.0, "load1_ratio": 0.25, "load5_ratio": 0.29}
            mem_ok = {"pressure_level": 1, "pressure_name": "normal", "free_pct": 65.0}

            def noop_runner(cmd: Sequence[str], **kwargs: Any) -> Tuple[int, str, str]:
                return 1, "", ""

            # 第 1 轮超载：累计 streak=1，尚不暂停
            r1 = wd.evaluate_overload_and_throttle(cfg, disk_ok, load_high, mem_ok, dry_run=False, now=1000.0, runner=noop_runner)
            self.assertEqual(r1["mode"], "normal")
            self.assertEqual(r1["overload_streak"], 1)
            self.assertEqual(wd.read_cargo_build_jobs(cfg.cargo_config), 4)
            self.assertFalse(cfg.pause_flag_file.exists())

            # 第 2 轮超载：触发降 jobs=1 + 写 compile-pause.flag
            r2 = wd.evaluate_overload_and_throttle(cfg, disk_ok, load_high, mem_ok, dry_run=False, now=1180.0, runner=noop_runner)
            self.assertEqual(r2["mode"], "paused")
            self.assertEqual(r2["action"], "engaged_pause")
            self.assertEqual(wd.read_cargo_build_jobs(cfg.cargo_config), 1)
            self.assertIn("SCCACHE_CACHE_SIZE", cfg.cargo_config.read_text(encoding="utf-8"))
            self.assertTrue(cfg.pause_flag_file.exists())
            self.assertEqual(cfg.jobs_override_file.read_text(encoding="utf-8").strip(), "1")

            # 第 3 轮恢复正常（第 1 轮健康）：滞回，不立即解禁
            r3 = wd.evaluate_overload_and_throttle(cfg, disk_ok, load_low, mem_ok, dry_run=False, now=1360.0, runner=noop_runner)
            self.assertEqual(r3["mode"], "paused")
            self.assertEqual(r3["healthy_streak"], 1)
            self.assertTrue(cfg.pause_flag_file.exists())

            # 第 4 轮持续健康：自动恢复 jobs=4 并移除 pause flag
            r4 = wd.evaluate_overload_and_throttle(cfg, disk_ok, load_low, mem_ok, dry_run=False, now=1540.0, runner=noop_runner)
            self.assertEqual(r4["mode"], "normal")
            self.assertEqual(r4["action"], "recovered")
            self.assertEqual(wd.read_cargo_build_jobs(cfg.cargo_config), 4)
            self.assertFalse(cfg.pause_flag_file.exists())
            self.assertFalse(cfg.jobs_override_file.exists())

    def test_cargo_lowprio_script_honors_pause_flag_ttl_and_jobs_override(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            state_dir = tmp / "state"
            state_dir.mkdir()
            fake_cargo = tmp / "fake-cargo"
            fake_cargo.write_text("#!/bin/sh\necho \"RAN jobs=${CARGO_BUILD_JOBS:-unset} args=$*\"\n", encoding="utf-8")
            fake_cargo.chmod(0o755)

            base_env = os.environ.copy()
            base_env["DEVPULSE_CARGO_BIN"] = str(fake_cargo)
            base_env["DEVPULSE_WATCHDOG_STATE_DIR"] = str(state_dir)
            base_env.pop("CARGO_BUILD_JOBS", None)
            base_env.pop("DEVPULSE_CARGO_IGNORE_PAUSE", None)

            # 1) 有效暂停标志 -> 退出码 75
            pause_flag = state_dir / "compile-pause.flag"
            pause_flag.write_text(
                json.dumps({"paused": True, "expires_at_ts": int(time.time()) + 600, "reason": "load1=15/12"}),
                encoding="utf-8",
            )
            p1 = subprocess.run([str(CARGO_LOWPRIO_PATH), "check"], env=base_env, capture_output=True, text=True)
            self.assertEqual(p1.returncode, 75)
            self.assertIn("已拒绝启动新编译", p1.stderr)

            # 2) 紧急绕过标志 + compile-jobs.override -> 放行并注入 jobs=1
            (state_dir / "compile-jobs.override").write_text("1\n", encoding="utf-8")
            bypass_env = base_env.copy()
            bypass_env["DEVPULSE_CARGO_IGNORE_PAUSE"] = "1"
            p2 = subprocess.run([str(CARGO_LOWPRIO_PATH), "check"], env=bypass_env, capture_output=True, text=True)
            self.assertEqual(p2.returncode, 0, msg=p2.stderr)
            self.assertIn("RAN jobs=1 args=check", p2.stdout)

            # 3) 过期暂停标志 -> 自动失效放行
            pause_flag.write_text(
                json.dumps({"paused": True, "expires_at_ts": int(time.time()) - 60, "reason": "old"}),
                encoding="utf-8",
            )
            p3 = subprocess.run([str(CARGO_LOWPRIO_PATH), "test"], env=base_env, capture_output=True, text=True)
            self.assertEqual(p3.returncode, 0, msg=p3.stderr)
            self.assertIn("RAN jobs=1 args=test", p3.stdout)


class WatchdogServiceAndPmsetTests(unittest.TestCase):
    def test_hermeshd_recovery_and_ssh_fallback(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            sock = tmp / "hermesh" / "run" / "hermeshd.sock"
            sock.parent.mkdir(parents=True)
            sock.write_text("", encoding="utf-8")
            cli = tmp / "bin" / "hermesh"
            cli.parent.mkdir(parents=True)
            cli.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            cli.chmod(0o755)

            cfg = make_test_config(tmp, hermesh_bin=str(cli))
            state = {"restarted": False}

            def fake_runner(cmd: Sequence[str], **kwargs: Any) -> Tuple[int, str, str]:
                if cmd[:2] == ["launchctl", "print"]:
                    return (0, "state = running\n", "") if state["restarted"] else (0, "state = not running\n", "")
                if cmd[:2] == ["launchctl", "kickstart"]:
                    state["restarted"] = True
                    return 0, "", ""
                if cmd[0] == str(cli):
                    return (0, "Muse cli c_123\n", "") if state["restarted"] else (1, "", "dial failed")
                if cmd[:2] == ["sudo", "-n"]:
                    return 1, "", "sudo: a password is required"
                return 0, "", ""

            res = wd.check_and_recover_services(
                cfg,
                dry_run=False,
                now=5000.0,
                runner=fake_runner,
                ssh_prober=lambda h, p, t: {"healthy": False, "host": h, "port": p, "banner": "", "error": "refused"},
                sleep_fn=lambda _: None,
            )
            self.assertTrue(res["hermeshd"]["healthy"])
            self.assertTrue(res["hermeshd"]["recovered"])
            self.assertFalse(res["ssh"]["healthy"])
            self.assertTrue(res["ssh"]["recovery_attempted"])

    def test_pmset_audit_is_readonly_and_parses_values(self) -> None:
        sample = """System-wide power settings:
 SleepDisabled\t\t0
Currently in use:
 standby              0
 autorestart          1
 disksleep            10
 sleep                0 (sleep prevented by caffeinate)
 tcpkeepalive         1
 womp                 1
"""
        cmds_called: List[List[str]] = []

        def fake_runner(cmd: Sequence[str], **kwargs: Any) -> Tuple[int, str, str]:
            cmds_called.append(list(cmd))
            return 0, sample, ""

        report = wd.audit_pmset({}, runner=fake_runner)
        self.assertEqual(cmds_called, [["pmset", "-g"]])
        self.assertTrue(report["ok"])
        self.assertEqual(report["missing_critical"], [])
        checks_by_key = {c["key"]: c for c in report["checks"]}
        self.assertEqual(checks_by_key["autorestart"]["status"], "ok")
        self.assertEqual(checks_by_key["womp"]["status"], "ok")
        self.assertEqual(checks_by_key["disksleep"]["status"], "recommended")
        self.assertTrue(any("sudo pmset -a" in c["command"] for c in report["admin_commands"]))

    def test_notification_cooldown_recovery_and_pending_flush(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            cli = tmp / "bin" / "hermesh"
            cli.parent.mkdir(parents=True)
            cli.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            cli.chmod(0o755)
            cfg = make_test_config(tmp, hermesh_bin=str(cli), alert_cooldown_sec=1800)

            sent_subjects: List[str] = []
            hermesh_online = {"ok": False}

            def fake_runner(cmd: Sequence[str], **kwargs: Any) -> Tuple[int, str, str]:
                if cmd[0] == str(cli) and "send" in cmd:
                    subj = cmd[cmd.index("--subject") + 1]
                    if hermesh_online["ok"]:
                        sent_subjects.append(subj)
                        return 0, "sent", ""
                    return 1, "", "daemon down"
                return 0, "", ""

            # 1) 首次告警时 hermeshd 离线 -> 入 pending 队列
            r1 = wd.dispatch_notifications(
                cfg, [{"key": "disk_low", "level": "WARN", "summary": "avail 25GiB"}], dry_run=False, now=1000.0, runner=fake_runner
            )
            self.assertEqual(r1["pending_count"], 1)

            # 2) 冷却期内同告警不重复发送，但 hermeshd 恢复后应补发历史 pending
            hermesh_online["ok"] = True
            r2 = wd.dispatch_notifications(
                cfg, [{"key": "disk_low", "level": "WARN", "summary": "avail 25GiB"}], dry_run=False, now=1200.0, runner=fake_runner
            )
            self.assertEqual(r2["pending_count"], 0)
            self.assertEqual(len(sent_subjects), 1)

            # 3) 告警消除 -> 立即发恢复通知
            r3 = wd.dispatch_notifications(cfg, [], dry_run=False, now=1400.0, runner=fake_runner)
            self.assertEqual(r3["triggered_count"], 1)
            self.assertEqual(len(sent_subjects), 2)


if __name__ == "__main__":
    unittest.main()
