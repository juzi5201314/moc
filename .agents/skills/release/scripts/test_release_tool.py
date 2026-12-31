"""离线核对发布前的停止条件和发布后的验收条件，不写入 Git 或 GitHub。"""

import argparse
from contextlib import redirect_stdout
from io import StringIO
import json
import unittest
from unittest.mock import patch

import release_tool as tool


NOTES = "## 问题修复\n\n- 修复更新提示。"


def release(tag):
    return {
        "tag_name": tag,
        "draft": False,
        "prerelease": not tool.repo_release.version_key(tag)[3],
        "body": NOTES,
        "assets": [
            {"name": name, "size": 100, "state": "uploaded"}
            for platform in tool.repo_release.PLATFORMS
            for name in tool.repo_release.platform_asset_names(tag, platform)
        ],
    }


class ReleaseToolTests(unittest.TestCase):
    def test_dirty_tree_stops_before_network(self):
        with patch.object(tool, "run_cmd") as run, redirect_stdout(StringIO()):
            run.return_value.stdout = "M  staged\n M unstaged\n?? untracked\n"
            self.assertEqual(tool.cmd_preflight(argparse.Namespace()), 2)
            run.assert_called_once()
            self.assertIn("--untracked-files=all", run.call_args.args[0])

    def test_push_run_requires_both_tag_and_commit(self):
        expected = {"headBranch": "v1.2.3", "headSha": "abc"}
        runs = [dict(expected, headSha="def"), dict(expected, headBranch="v1.2.30"), expected]
        with patch.object(tool, "run_cmd") as run:
            run.return_value.returncode = 0
            run.return_value.stdout = json.dumps(runs)
            self.assertEqual(tool.find_release_runs("v1.2.3", "abc"), [expected])

    def test_latest_only_for_highest_complete_stable(self):
        old, stable, beta = releases = [release(tag) for tag in ("v1.1.0", "v1.2.0", "v1.3.0-beta.1")]
        for item in releases:
            tag = item["tag_name"]
            self.assertEqual(tool.verify_release_metadata(tag, item, releases, "v1.2.0", NOTES), [])
            wrong_latest = "v1.1.0" if item is stable else tag
            self.assertTrue(tool.verify_release_metadata(tag, item, releases, wrong_latest, NOTES))
        self.assertEqual(tool.verify_release_metadata(beta["tag_name"], beta, [beta], None, NOTES), [])

    def test_partial_or_inconsistent_release_cannot_pass(self):
        tag = "v1.2.3"
        valid = release(tag)
        assets = valid["assets"]
        for change in [
            {"draft": True}, {"prerelease": True}, {"body": "其他说明"},
            {"assets": assets[:-1]}, {"assets": [dict(assets[0], size=0), *assets[1:]]},
            {"assets": [dict(assets[0], state="starter"), *assets[1:]]},
        ]:
            with self.subTest(change=change):
                item = {**valid, **change}
                self.assertTrue(tool.verify_release_metadata(tag, item, [item], tag, NOTES))
