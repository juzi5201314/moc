"""发布正确性测试：版本排序、完整附件、发布标记与安装失败保留旧程序。"""

import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import tempfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import unittest
from unittest.mock import patch

import release


ROOT = Path(__file__).resolve().parents[1]


class ReleaseTests(unittest.TestCase):
    def test_semver_channels_and_invalid_tags(self):
        ordered = [
            "v0.1.9", "v0.2.0-beta.1", "v0.2.0-beta.2", "v0.2.0-rc.2",
            "v0.2.0-rc.10", "v0.2.0", "v0.10.0",
        ]
        self.assertEqual(sorted(reversed(ordered), key=release.version_key), ordered)
        self.assertEqual(release.version_key("v1.0.0+abc"), release.version_key("v1.0.0+xyz"))
        for invalid in ("1.0.0", "v1", "v01.0.0", "v1.0.0-beta.01", "v1.0.0-", "v1.0.0\n"):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                release.version_key(invalid)

    def test_publish_requires_complete_verified_assets_and_sets_channels(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            for tag, prerelease, latest in [
                ("v2.0.0-beta.1", True, False),
                ("v1.0.0", False, False),
                ("v3.0.0", False, True),
            ]:
                with self.subTest(tag=tag):
                    for old in output.iterdir():
                        old.unlink()
                    for platform in release.PLATFORMS:
                        for name in release.asset_names(tag, platform):
                            path = output / name
                            path.write_bytes("测试产物".encode())
                            (output / (name + ".sha256")).write_text(f"{release.checksum(path)}  {name}\n")
                    remote = [{"tag_name": "v2.0.0", "draft": False, "prerelease": False}]
                    def fake_gh(*args):
                        return json.dumps([remote]) if args[0] == "api" else ""
                    with patch.object(release, "gh", side_effect=fake_gh) as gh, contextlib.redirect_stdout(io.StringIO()):
                        release.publish(tag, output)
                        commands = [call.args for call in gh.call_args_list]
                        self.assertEqual([command[1] for command in commands[1:]], ["create", "upload", "edit"])
                        self.assertIn(f"--prerelease={str(prerelease).lower()}", commands[-1])
                        self.assertIn(f"--latest={str(latest).lower()}", commands[-1])
                        remote.append({"tag_name": tag, "draft": False, "prerelease": prerelease,
                                       "assets": [{"name": path.name} for path in output.iterdir()]})
                        gh.reset_mock()
                        release.publish(tag, output)
                        self.assertEqual([call.args[0] for call in gh.call_args_list], ["api"])
                        first = output / release.asset_names(tag, "linux-x86_64-musl")[0]
                        first.write_bytes("损坏".encode())
                        gh.reset_mock()
                        with self.assertRaises(ValueError):
                            release.publish(tag, output)
                        gh.assert_not_called()

    @unittest.skipIf(os.name == "nt", "Unix 安装脚本测试")
    def test_installer_platforms_checksum_failure_and_existing_update(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            commands = root / "commands"
            commands.mkdir()
            payload = root / "payload"
            payload.write_text(
                "#!/usr/bin/env bash\n"
                "if [[ $1 == --version ]]; then printf 'moc 1.2.3-rc.1\\n'; "
                "elif [[ $1 == update ]]; then printf '已调用更新\\n'; else exit 1; fi\n"
            )
            curl = commands / "curl"
            curl.write_text(f"#!{sys.executable}\n" + r'''
import hashlib, os, pathlib, sys
args = sys.argv[1:]
url = next(arg for arg in args if arg.startswith("https://"))
with open(os.environ["MOC_TEST_REQUESTS"], "a") as log:
    log.write(url + "\n")
if url.endswith("/latest"):
    status = os.environ.get("MOC_TEST_LATEST_STATUS", "200")
    latest = os.environ.get("MOC_TEST_LATEST_URL", "https://github.com/juzi5201314/moc/releases/tag/v1.2.3")
    print(status + "|" + latest, end="")
else:
    data = pathlib.Path(os.environ["MOC_TEST_PAYLOAD"]).read_bytes()
    if url.endswith(".sha256"):
        digest = "0" * 64 if os.environ.get("MOC_TEST_CORRUPT") else hashlib.sha256(data).hexdigest()
        data = (digest + "  " + url.rsplit("/", 1)[1][:-7] + "\n").encode()
    pathlib.Path(args[args.index("-o") + 1]).write_bytes(data)
''')
            uname = commands / "uname"
            uname.write_text('#!/usr/bin/env bash\nif [[ $1 == -s ]]; then echo "$MOC_TEST_OS"; else echo "$MOC_TEST_ARCH"; fi\n')
            for command in (curl, uname):
                command.chmod(0o755)
            env = dict(os.environ, PATH=f"{commands}{os.pathsep}{os.environ['PATH']}",
                       MOC_TEST_PAYLOAD=str(payload), MOC_TEST_REQUESTS=str(root / "requests"))
            for system, arch, platform in [
                ("Linux", "x86_64", "linux-x86_64-musl"),
                ("Linux", "aarch64", "linux-aarch64-musl"),
                ("Darwin", "x86_64", "macos-x86_64"),
                ("Darwin", "arm64", "macos-aarch64"),
            ]:
                with self.subTest(platform=platform):
                    env.update(MOC_TEST_OS=system, MOC_TEST_ARCH=arch)
                    destination = root / platform / "含 空格"
                    command = ["bash", str(ROOT / "distribution/install"), "--install-dir", str(destination)]
                    installed = subprocess.run(command + ["--version", "v1.2.3-rc.1"], env=env, capture_output=True, text=True)
                    self.assertEqual(installed.returncode, 0, installed.stderr)
                    self.assertIn(f"moc-v1.2.3-rc.1-{platform}", (root / "requests").read_text())
                    before = (destination / "moc").read_bytes()
                    damaged = subprocess.run(command + ["--version", "v1.2.3-rc.1"],
                                             env=dict(env, MOC_TEST_CORRUPT="1"), capture_output=True)
                    self.assertNotEqual(damaged.returncode, 0)
                    self.assertEqual((destination / "moc").read_bytes(), before)
                    self.assertEqual(list(destination.glob(".moc-install.*")), [])
                    updated = subprocess.run(command, env=env, capture_output=True, text=True)
                    self.assertEqual(updated.returncode, 0, updated.stderr)
                    self.assertIn("已调用更新", updated.stdout)
            # 首次不指定版本时解析 Latest 重定向，再验证下载的稳定版。
            payload.write_text(payload.read_text().replace("1.2.3-rc.1", "1.2.3"))
            env.update(MOC_TEST_OS="Linux", MOC_TEST_ARCH="x86_64")
            destination = root / "stable"
            installed = subprocess.run(
                ["bash", str(ROOT / "distribution/install"), "--install-dir", str(destination)],
                env=env, capture_output=True, text=True,
            )
            self.assertEqual(installed.returncode, 0, installed.stderr)
            self.assertEqual((destination / "moc").read_bytes(), payload.read_bytes())

    def test_installer_channel_arguments_are_mutually_exclusive(self):
        help_result = subprocess.run(
            ["bash", str(ROOT / "distribution/install"), "--help"],
            capture_output=True, text=True,
        )
        self.assertIn("没有稳定版时自动安装最新 beta", help_result.stdout)
        for arguments in (("--beta", "--rc"), ("--beta", "--version", "v1.0.0"),
                          ("--rc", "--version", "v1.0.0")):
            with self.subTest(arguments=arguments):
                result = subprocess.run(
                    ["bash", str(ROOT / "distribution/install"), *arguments],
                    capture_output=True, text=True,
                )
                self.assertNotEqual(result.returncode, 0)
    @unittest.skipIf(os.name == "nt", "Unix 安装脚本测试")
    def test_installer_beta_and_rc_channels_select_highest_semver(self):
        page_one = [{"tag_name": f"v0.1.{index}"} for index in range(94)]
        page_one.extend([
            {"tag_name": "v3.0.0"},
            {"tag_name": "v2.1.0-beta.2", "prerelease": True},
            {"tag_name": "v2.1.0-beta.10", "prerelease": True},
            {"tag_name": "v2.1.0-rc.9", "prerelease": True},
            {"tag_name": "v9.0.0-beta.99", "draft": True, "prerelease": True},
            {"tag_name": "v8.0.0-beta.01", "prerelease": True},
        ])
        pages = {
            1: page_one,
            2: [
                {"tag_name": "v2.1.0-beta.11", "prerelease": True},
                {"tag_name": "v2.1.0-rc.10", "prerelease": True},
                {"tag_name": "v8.0.0-nightly.1", "prerelease": True},
            ],
        }
        requested_pages = []

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                from urllib.parse import parse_qs, urlparse
                page = int(parse_qs(urlparse(self.path).query)["page"][0])
                requested_pages.append(page)
                body = json.dumps(pages[page]).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                commands = root / "commands"
                commands.mkdir()
                uname = commands / "uname"
                uname.write_text('#!/usr/bin/env bash\nif [[ $1 == -s ]]; then echo Linux; else echo x86_64; fi\n')
                curl = commands / "curl"
                curl.write_text(f"#!{sys.executable}\n" + r'''
import hashlib, pathlib, re, sys
args = sys.argv[1:]
url = next(arg for arg in args if arg.startswith("https://"))
if url.endswith("/releases/latest"):
    print("404|" + url, end="")
    sys.exit(0)
name = url.rsplit("/", 1)[1]
asset = name.removesuffix(".sha256")
version = re.fullmatch(r"moc-(.+)-linux-x86_64-musl", asset).group(1)[1:]
payload = f"#!/usr/bin/env bash\nif [[ $1 == --version ]]; then printf 'moc {version}\\n'; else exit 1; fi\n".encode()
if name.endswith(".sha256"):
    payload = (hashlib.sha256(payload).hexdigest() + "  " + asset + "\n").encode()
pathlib.Path(args[args.index("-o") + 1]).write_bytes(payload)
''')
                for command in (uname, curl):
                    command.chmod(0o755)
                env = dict(
                    os.environ,
                    PATH=f"{commands}{os.pathsep}{os.environ['PATH']}",
                    MOC_RELEASES_API=f"http://127.0.0.1:{server.server_port}/releases",
                    NO_PROXY="127.0.0.1,localhost",
                    no_proxy="127.0.0.1,localhost",
                )
                expected = {"beta": "v2.1.0-beta.11", "rc": "v2.1.0-rc.10"}
                for channel, tag in expected.items():
                    with self.subTest(channel=channel):
                        destination = root / channel
                        result = subprocess.run(
                            ["bash", str(ROOT / "distribution/install"), f"--{channel}", "--install-dir", str(destination)],
                            env=env, capture_output=True, text=True,
                        )
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        self.assertIn(f"moc {tag[1:]}", (destination / "moc").read_text())
                        self.assertIn(f"已安装 {tag}", result.stdout)
                destination = root / "automatic"
                result = subprocess.run(
                    ["bash", str(ROOT / "distribution/install"), "--install-dir", str(destination)],
                    env=env, capture_output=True, text=True,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("moc 2.1.0-beta.11", (destination / "moc").read_text())
                self.assertIn("尚无稳定版，自动安装最新 beta", result.stderr)
                self.assertEqual(requested_pages, [1, 2, 1, 2, 1, 2])
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)


if __name__ == "__main__":
    unittest.main()
