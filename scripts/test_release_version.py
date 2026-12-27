#!/usr/bin/env python3
"""Unit tests for ChronoKeep/scripts/release_version.py (scenarios S-1 through S-15)."""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))

import release_version as rv  # noqa: E402


DEFAULT_CARGO_VERSIONS = {
    "gui": "v1.0.5",
    "daemon": "v1.0.5",
    "bridge": "v1.0.5",
}


def make_manifest(release_ver: str, gui_ver: str | None = None, daemon_ver: str | None = None, bridge_ver: str | None = None) -> dict:
    return {
        "release_version": release_ver,
        "components": {
            "gui": {"version": gui_ver or release_ver},
            "daemon": {"version": daemon_ver or release_ver},
            "bridge_dll": {"version": bridge_ver or release_ver},
        },
    }


class TestReleaseVersion(unittest.TestCase):
    def test_s01_workflow_dispatch_beta_explicit_all(self) -> None:
        """S-1: workflow_dispatch on beta with explicit v1.1.0-beta.1 and component=all."""
        res = rv.resolve_release(
            event_name="workflow_dispatch",
            ref="refs/heads/beta",
            ref_name="beta",
            input_component="all",
            input_tag="v1.1.0-beta.1",
            manifest=make_manifest("v1.0.5"),
            cargo_versions=DEFAULT_CARGO_VERSIONS,
        )
        self.assertEqual(res.channel, "beta")
        self.assertEqual(res.target_branch, "beta")
        self.assertTrue(res.is_prerelease)
        self.assertEqual(res.component, "all")
        self.assertEqual(res.release_tag, "v1.1.0-beta.1")
        self.assertEqual(res.component_version, "v1.1.0-beta.1")
        self.assertEqual(res.release_title, "ChronoKeep v1.1.0-beta.1 (Beta)")
        self.assertIn("BETA", res.notes_banner)

    def test_s02_workflow_dispatch_beta_auto_bump_from_stable(self) -> None:
        """S-2: workflow_dispatch on beta with empty tag and stable manifest v1.0.5."""
        manifest = make_manifest("v1.0.5")

        res_all = rv.resolve_release(
            event_name="workflow_dispatch",
            ref="refs/heads/beta",
            ref_name="beta",
            input_component="all",
            input_tag="",
            manifest=manifest,
            cargo_versions=DEFAULT_CARGO_VERSIONS,
        )
        self.assertEqual(res_all.channel, "beta")
        self.assertEqual(res_all.target_branch, "beta")
        self.assertTrue(res_all.is_prerelease)
        self.assertEqual(res_all.release_tag, "v1.0.6-beta.1")
        self.assertEqual(res_all.component_version, "v1.0.6-beta.1")
        self.assertEqual(res_all.release_title, "ChronoKeep v1.0.6-beta.1 (Beta)")

        res_daemon = rv.resolve_release(
            event_name="workflow_dispatch",
            ref="refs/heads/beta",
            ref_name="beta",
            input_component="daemon",
            input_tag="",
            manifest=manifest,
            cargo_versions=DEFAULT_CARGO_VERSIONS,
        )
        self.assertEqual(res_daemon.channel, "beta")
        self.assertEqual(res_daemon.target_branch, "beta")
        self.assertTrue(res_daemon.is_prerelease)
        self.assertEqual(res_daemon.component, "daemon")
        self.assertEqual(res_daemon.release_tag, "v1.0.6-beta.1-daemon")
        self.assertEqual(res_daemon.component_version, "v1.0.6-beta.1")
        self.assertEqual(res_daemon.release_title, "ChronoKeep Daemon v1.0.6-beta.1 (Beta)")

    def test_s03_workflow_dispatch_beta_auto_bump_from_existing_beta(self) -> None:
        """S-3: workflow_dispatch on beta auto-bumps v1.1.0-beta.1 -> beta.2 and beta.9 -> beta.10."""
        res_2 = rv.resolve_release(
            event_name="workflow_dispatch",
            ref="refs/heads/beta",
            ref_name="beta",
            input_component="all",
            input_tag="",
            manifest=make_manifest("v1.1.0-beta.1"),
            cargo_versions=DEFAULT_CARGO_VERSIONS,
        )
        self.assertEqual(res_2.release_tag, "v1.1.0-beta.2")
        self.assertEqual(res_2.component_version, "v1.1.0-beta.2")

        res_10 = rv.resolve_release(
            event_name="workflow_dispatch",
            ref="refs/heads/beta",
            ref_name="beta",
            input_component="all",
            input_tag="",
            manifest=make_manifest("v1.1.0-beta.9"),
            cargo_versions=DEFAULT_CARGO_VERSIONS,
        )
        self.assertEqual(res_10.release_tag, "v1.1.0-beta.10")
        self.assertEqual(res_10.component_version, "v1.1.0-beta.10")
        self.assertEqual(rv.bump_beta_version("v1.1.0-beta.9"), "v1.1.0-beta.10")

    def test_s04_workflow_dispatch_beta_explicit_per_component(self) -> None:
        """S-4: workflow_dispatch on beta per component with explicit suffix/prefix tags."""
        cases = [
            ("daemon", "v1.1.0-beta.2-daemon", "daemon", "v1.1.0-beta.2-daemon", "v1.1.0-beta.2", "ChronoKeep Daemon v1.1.0-beta.2 (Beta)"),
            ("daemon", "daemon-v1.1.0-beta.2", "daemon", "daemon-v1.1.0-beta.2", "v1.1.0-beta.2", "ChronoKeep Daemon v1.1.0-beta.2 (Beta)"),
            ("bridge", "v1.1.0-beta.2-bridge", "bridge", "v1.1.0-beta.2-bridge", "v1.1.0-beta.2", "ChronoKeep DLL v1.1.0-beta.2 (Beta)"),
            ("gui", "v1.1.0-beta.2-gui", "gui", "v1.1.0-beta.2-gui", "v1.1.0-beta.2", "ChronoKeep GUI v1.1.0-beta.2 (Beta)"),
        ]
        for in_comp, in_tag, exp_comp, exp_tag, exp_ver, exp_title in cases:
            with self.subTest(in_comp=in_comp, in_tag=in_tag):
                res = rv.resolve_release(
                    event_name="workflow_dispatch",
                    ref="refs/heads/beta",
                    ref_name="beta",
                    input_component=in_comp,
                    input_tag=in_tag,
                    manifest=make_manifest("v1.1.0-beta.1"),
                    cargo_versions=DEFAULT_CARGO_VERSIONS,
                )
                self.assertEqual(res.channel, "beta")
                self.assertEqual(res.target_branch, "beta")
                self.assertTrue(res.is_prerelease)
                self.assertEqual(res.component, exp_comp)
                self.assertEqual(res.release_tag, exp_tag)
                self.assertEqual(res.component_version, exp_ver)
                self.assertEqual(res.release_title, exp_title)

    def test_s05_push_beta_tag_valid(self) -> None:
        """S-5: push of beta tags on origin/beta resolves to beta prerelease."""
        res_all = rv.resolve_release(
            event_name="push",
            ref="refs/tags/v1.1.0-beta.1",
            ref_name="v1.1.0-beta.1",
            input_component="",
            input_tag="",
            manifest=make_manifest("v1.0.5"),
            cargo_versions=DEFAULT_CARGO_VERSIONS,
            containing_branches=["origin/beta"],
        )
        self.assertEqual(res_all.channel, "beta")
        self.assertEqual(res_all.target_branch, "beta")
        self.assertTrue(res_all.is_prerelease)
        self.assertEqual(res_all.component, "all")
        self.assertEqual(res_all.release_tag, "v1.1.0-beta.1")
        self.assertEqual(res_all.component_version, "v1.1.0-beta.1")

        res_bridge = rv.resolve_release(
            event_name="push",
            ref="refs/tags/v1.1.0-beta.2-bridge",
            ref_name="v1.1.0-beta.2-bridge",
            input_component="",
            input_tag="",
            manifest=make_manifest("v1.1.0-beta.1"),
            cargo_versions=DEFAULT_CARGO_VERSIONS,
            containing_branches=["origin/beta"],
        )
        self.assertEqual(res_bridge.channel, "beta")
        self.assertEqual(res_bridge.target_branch, "beta")
        self.assertTrue(res_bridge.is_prerelease)
        self.assertEqual(res_bridge.component, "bridge")
        self.assertEqual(res_bridge.release_tag, "v1.1.0-beta.2-bridge")
        self.assertEqual(res_bridge.component_version, "v1.1.0-beta.2")
        self.assertEqual(res_bridge.release_title, "ChronoKeep DLL v1.1.0-beta.2 (Beta)")

    def test_s06_workflow_dispatch_main_auto_bump(self) -> None:
        """S-6: workflow_dispatch on main with empty tag auto-bumps v1.0.5 -> v1.0.6."""
        res = rv.resolve_release(
            event_name="workflow_dispatch",
            ref="refs/heads/main",
            ref_name="main",
            input_component="all",
            input_tag="",
            manifest=make_manifest("v1.0.5"),
            cargo_versions=DEFAULT_CARGO_VERSIONS,
        )
        self.assertEqual(res.channel, "stable")
        self.assertEqual(res.target_branch, "main")
        self.assertFalse(res.is_prerelease)
        self.assertEqual(res.component, "all")
        self.assertEqual(res.release_tag, "v1.0.6")
        self.assertEqual(res.component_version, "v1.0.6")
        self.assertEqual(res.release_title, "ChronoKeep v1.0.6")
        self.assertEqual(res.notes_banner, "")

    def test_s07_push_stable_tag(self) -> None:
        """S-7: push of stable tags v1.1.0 and v1.1.0-daemon resolves to main/stable."""
        res_all = rv.resolve_release(
            event_name="push",
            ref="refs/tags/v1.1.0",
            ref_name="v1.1.0",
            input_component="",
            input_tag="",
            manifest=make_manifest("v1.0.5"),
            cargo_versions=DEFAULT_CARGO_VERSIONS,
            containing_branches=["origin/main"],
        )
        self.assertEqual(res_all.channel, "stable")
        self.assertEqual(res_all.target_branch, "main")
        self.assertFalse(res_all.is_prerelease)
        self.assertEqual(res_all.component, "all")
        self.assertEqual(res_all.component_version, "v1.1.0")

        res_daemon = rv.resolve_release(
            event_name="push",
            ref="refs/tags/v1.1.0-daemon",
            ref_name="v1.1.0-daemon",
            input_component="",
            input_tag="",
            manifest=make_manifest("v1.0.5"),
            cargo_versions=DEFAULT_CARGO_VERSIONS,
            containing_branches=["origin/main"],
        )
        self.assertEqual(res_daemon.channel, "stable")
        self.assertEqual(res_daemon.target_branch, "main")
        self.assertFalse(res_daemon.is_prerelease)
        self.assertEqual(res_daemon.component, "daemon")
        self.assertEqual(res_daemon.component_version, "v1.1.0")
        self.assertEqual(res_daemon.release_title, "ChronoKeep Daemon v1.1.0")

    def test_s08_push_beta_tag_branch_isolation(self) -> None:
        """S-8: push of beta tag always targets beta branch and never main."""
        res = rv.resolve_release(
            event_name="push",
            ref="refs/tags/v1.1.0-beta.1",
            ref_name="v1.1.0-beta.1",
            input_component="",
            input_tag="",
            manifest=make_manifest("v1.0.5"),
            cargo_versions=DEFAULT_CARGO_VERSIONS,
            containing_branches=["origin/beta", "origin/develop"],
        )
        self.assertEqual(res.target_branch, "beta")
        self.assertNotEqual(res.target_branch, "main")

    def test_s09_push_beta_tag_not_on_beta_branch_rejected(self) -> None:
        """S-9: push of beta tag when commit is only on origin/main raises ValidationError."""
        with self.assertRaises(rv.ValidationError):
            rv.resolve_release(
                event_name="push",
                ref="refs/tags/v1.1.0-beta.1",
                ref_name="v1.1.0-beta.1",
                input_component="",
                input_tag="",
                manifest=make_manifest("v1.0.5"),
                cargo_versions=DEFAULT_CARGO_VERSIONS,
                containing_branches=["origin/main"],
            )

    def test_s09b_push_stable_tag_not_on_main_branch_rejected(self) -> None:
        """S-9b: push of stable tag when commit is only on beta/develop raises ValidationError."""
        for tag in ("v1.1.0", "v1.1.0-daemon"):
            for branches in (["origin/beta"], ["origin/develop"], ["origin/beta", "origin/develop"], []):
                with self.subTest(tag=tag, branches=branches):
                    with self.assertRaises(rv.ValidationError):
                        rv.resolve_release(
                            event_name="push",
                            ref=f"refs/tags/{tag}",
                            ref_name=tag,
                            input_component="",
                            input_tag="",
                            manifest=make_manifest("v1.0.5"),
                            cargo_versions=DEFAULT_CARGO_VERSIONS,
                            containing_branches=branches,
                        )

        # Accepts local 'main' branch name as well as 'origin/main'
        res_local_main = rv.resolve_release(
            event_name="push",
            ref="refs/tags/v1.1.0",
            ref_name="v1.1.0",
            input_component="",
            input_tag="",
            manifest=make_manifest("v1.0.5"),
            cargo_versions=DEFAULT_CARGO_VERSIONS,
            containing_branches=["main"],
        )
        self.assertEqual(res_local_main.channel, "stable")
        self.assertEqual(res_local_main.target_branch, "main")
        self.assertFalse(res_local_main.is_prerelease)

    def test_s10_workflow_dispatch_beta_rejects_stable_version(self) -> None:
        """S-10: workflow_dispatch on beta with stable v1.1.0 raises ValidationError (AC-04)."""
        with self.assertRaises(rv.ValidationError):
            rv.resolve_release(
                event_name="workflow_dispatch",
                ref="refs/heads/beta",
                ref_name="beta",
                input_component="all",
                input_tag="v1.1.0",
                manifest=make_manifest("v1.0.5"),
                cargo_versions=DEFAULT_CARGO_VERSIONS,
            )

    def test_s11_rejects_invalid_or_non_beta_prerelease_formats(self) -> None:
        """S-11: rejects -rc.1, -alpha.1, -beta.0, -beta.01, -beta, 1.1 on beta dispatch and push tag."""
        invalid_tags = [
            "v1.1.0-rc.1",
            "v1.1.0-alpha.1",
            "v1.1.0-beta.0",
            "v1.1.0-beta.01",
            "v1.1.0-beta",
            "1.1",
        ]
        for bad_tag in invalid_tags:
            with self.subTest(mode="workflow_dispatch", tag=bad_tag):
                with self.assertRaises(rv.ValidationError):
                    rv.resolve_release(
                        event_name="workflow_dispatch",
                        ref="refs/heads/beta",
                        ref_name="beta",
                        input_component="all",
                        input_tag=bad_tag,
                        manifest=make_manifest("v1.0.5"),
                        cargo_versions=DEFAULT_CARGO_VERSIONS,
                    )
            with self.subTest(mode="push", tag=bad_tag):
                with self.assertRaises(rv.ValidationError):
                    rv.resolve_release(
                        event_name="push",
                        ref=f"refs/tags/{bad_tag}",
                        ref_name=bad_tag,
                        input_component="",
                        input_tag="",
                        manifest=make_manifest("v1.0.5"),
                        cargo_versions=DEFAULT_CARGO_VERSIONS,
                        containing_branches=["origin/beta"],
                    )

    def test_s12_workflow_dispatch_main_rejects_beta_version(self) -> None:
        """S-12: workflow_dispatch on main with v1.1.0-beta.1 raises ValidationError (AC-13)."""
        with self.assertRaises(rv.ValidationError):
            rv.resolve_release(
                event_name="workflow_dispatch",
                ref="refs/heads/main",
                ref_name="main",
                input_component="all",
                input_tag="v1.1.0-beta.1",
                manifest=make_manifest("v1.0.5"),
                cargo_versions=DEFAULT_CARGO_VERSIONS,
            )

    def test_s13_workflow_dispatch_disallowed_branches_rejected(self) -> None:
        """S-13: workflow_dispatch on develop or feature/* raises ValidationError."""
        for branch in ("develop", "feature/x"):
            with self.subTest(branch=branch):
                with self.assertRaises(rv.ValidationError):
                    rv.resolve_release(
                        event_name="workflow_dispatch",
                        ref=f"refs/heads/{branch}",
                        ref_name=branch,
                        input_component="all",
                        input_tag="",
                        manifest=make_manifest("v1.0.5"),
                        cargo_versions=DEFAULT_CARGO_VERSIONS,
                    )

    def test_s14_cli_beta_json_and_files_under_cp1252(self) -> None:
        """S-14: CLI resolve --json and file outputs succeed under cp1252 with ASCII-safe JSON."""
        script_path = Path(__file__).resolve().parent / "release_version.py"
        env = os.environ.copy()
        env["PYTHONIOENCODING"] = "cp1252"
        env["PYTHONUTF8"] = "0"

        with tempfile.TemporaryDirectory() as tmp:
            tmpdir = Path(tmp)
            manifest_path = tmpdir / "versions.json"
            env_path = tmpdir / "github.env"
            banner_path = tmpdir / "banner.md"
            manifest_path.write_text(json.dumps(make_manifest("v1.0.5")), encoding="utf-8")

            proc = subprocess.run(
                [
                    sys.executable,
                    str(script_path),
                    "resolve",
                    "--event-name",
                    "workflow_dispatch",
                    "--ref",
                    "refs/heads/beta",
                    "--ref-name",
                    "beta",
                    "--input-component",
                    "all",
                    "--input-tag",
                    "v1.1.0-beta.1",
                    "--manifest",
                    str(manifest_path),
                    "--repo-root",
                    str(tmpdir),
                    "--github-env",
                    str(env_path),
                    "--notes-banner-file",
                    str(banner_path),
                    "--json",
                ],
                capture_output=True,
                env=env,
            )

            self.assertEqual(proc.returncode, 0, msg=proc.stderr.decode("utf-8", errors="replace"))
            self.assertEqual(proc.stderr, b"")

            stdout_ascii = proc.stdout.decode("ascii")
            payload = json.loads(stdout_ascii)
            self.assertEqual(payload["channel"], "beta")
            self.assertIs(payload["is_prerelease"], True)
            self.assertEqual(payload["release_tag"], "v1.1.0-beta.1")
            self.assertEqual(payload["notes_banner"], rv.BETA_NOTES_BANNER)

            self.assertEqual(banner_path.read_text(encoding="utf-8"), rv.BETA_NOTES_BANNER)
            env_text = env_path.read_text(encoding="utf-8")
            self.assertIn("RELEASE_CHANNEL=beta", env_text)
            self.assertIn("TARGET_BRANCH=beta", env_text)
            self.assertIn("IS_PRERELEASE=true", env_text)
            self.assertIn("RELEASE_TAG=v1.1.0-beta.1", env_text)

    def test_s15_cli_validation_error_unicode_under_cp1252(self) -> None:
        """S-15: CLI validation errors containing non-cp1252 Unicode exit cleanly without UnicodeEncodeError."""
        script_path = Path(__file__).resolve().parent / "release_version.py"
        env = os.environ.copy()
        env["PYTHONIOENCODING"] = "cp1252"
        env["PYTHONUTF8"] = "0"

        proc = subprocess.run(
            [
                sys.executable,
                str(script_path),
                "resolve",
                "--event-name",
                "workflow_dispatch",
                "--ref",
                "refs/heads/beta",
                "--ref-name",
                "beta",
                "--input-tag",
                "v1.1.0-beta.1\u26a0\ufe0f\u2192",
            ],
            capture_output=True,
            env=env,
        )

        self.assertEqual(proc.returncode, 1)
        stderr_text = proc.stderr.decode("utf-8", errors="strict")
        self.assertIn("ERROR:", stderr_text)
        self.assertNotIn("UnicodeEncodeError", stderr_text)
        self.assertNotIn("Traceback", stderr_text)


if __name__ == "__main__":
    unittest.main()
