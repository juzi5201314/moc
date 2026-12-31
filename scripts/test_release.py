"""发布正确性测试：版本排序、完整附件、发布标记与安装失败保留旧程序。"""

import contextlib
import io
import json
import os
from pathlib import Path
import shutil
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
    def test_package_supports_default_release_and_custom_profile(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            original_cwd = Path.cwd()
            try:
                os.chdir(root)
                for profile in ("release", "dist"):
                    with self.subTest(profile=profile):
                        binary = root / "target" / release.PLATFORMS["linux-x86_64-musl"] / profile / "moc"
                        binary.parent.mkdir(parents=True, exist_ok=True)
                        binary.write_text("#!/usr/bin/env bash\nprintf 'moc 1.2.3\\n'\n", encoding="utf-8")
                        binary.chmod(0o755)
                        out = root / f"out-{profile}"
                        with contextlib.redirect_stdout(io.StringIO()):
                            if profile == "release":
                                release.package("v1.2.3", "linux-x86_64-musl", out)
                            else:
                                release.package("v1.2.3", "linux-x86_64-musl", out, profile=profile)
                        release.verify_platform_assets("v1.2.3", "linux-x86_64-musl", out)
            finally:
                os.chdir(original_cwd)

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

    def test_platform_assets_publish_incrementally_and_finalize_only_when_complete(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            output = root / "all"
            output.mkdir()
            remote = [{
                "tag_name": "v2.0.0",
                "draft": False,
                "prerelease": False,
                "assets": [
                    {"name": name}
                    # 历史版本还包含 Linux 和 Windows ARM64，补发旧版不能抢走 Latest。
                    for platform in (*release.PLATFORMS, "linux-aarch64-musl", "windows-aarch64-msvc")
                    for name in release.platform_asset_names("v2.0.0", platform)
                ],
            }]
            remote.append({"tag_name": "v4.0.0", "draft": False, "prerelease": False, "assets": []})
            uploads = []
            edits = []

            def fake_gh(*args):
                if args[0] == "api":
                    return json.dumps([remote])
                if args[1] == "create":
                    remote.append({"tag_name": args[2], "draft": True, "prerelease": False, "assets": []})
                elif args[1] == "upload":
                    uploads.append(args)
                    target = next(item for item in remote if item["tag_name"] == args[2])
                    target["assets"].extend({"name": Path(name).name} for name in args[3:] if not name.startswith("--"))
                elif args[1] == "edit":
                    edits.append(args)
                    target = next(item for item in remote if item["tag_name"] == args[2])
                    target["draft"] = "--draft=false" not in args
                    target["prerelease"] = "--prerelease=true" in args
                return ""

            for tag, prerelease, latest in [
                ("v2.1.0-beta.1", True, False),
                ("v1.0.0", False, False),
                ("v3.0.0", False, True),
            ]:
                for path in output.iterdir():
                    path.unlink()
                for platform in release.PLATFORMS:
                    for name in release.asset_names(tag, platform):
                        path = output / name
                        path.write_bytes(f"{tag} {platform}".encode())
                        (output / (name + ".sha256")).write_text(
                            f"{release.checksum(path)}  {name}\n", encoding="ascii"
                        )

                with patch.object(release, "gh", side_effect=fake_gh), contextlib.redirect_stdout(io.StringIO()):
                    release.prepare(tag)
                    for index, platform in enumerate(release.PLATFORMS):
                        platform_output = root / platform
                        platform_output.mkdir(exist_ok=True)
                        for path in platform_output.iterdir():
                            path.unlink()
                        for name in release.asset_names(tag, platform):
                            source = output / name
                            (platform_output / name).write_bytes(source.read_bytes())
                            (platform_output / (name + ".sha256")).write_bytes((output / (name + ".sha256")).read_bytes())
                        release.publish_platform(tag, platform, platform_output)
                        if index == 0:
                            current = next(item for item in remote if item["tag_name"] == tag)
                            self.assertFalse(current["draft"])
                            self.assertEqual(
                                {asset["name"] for asset in current["assets"]},
                                release.platform_asset_names(tag, platform),
                            )
                            with self.assertRaises(ValueError):
                                release.finalize(tag)
                    release.publish_platform(tag, "linux-x86_64-musl", root / "linux-x86_64-musl")
                    release.finalize(tag)

                current = next(item for item in remote if item["tag_name"] == tag)
                self.assertFalse(current["draft"])
                self.assertEqual(current["prerelease"], prerelease)
                self.assertEqual(
                    {asset["name"] for asset in current["assets"]},
                    {name for platform in release.PLATFORMS for name in release.platform_asset_names(tag, platform)},
                )
                self.assertIn(f"--latest={str(latest).lower()}", edits[-1])
                tag_uploads = [call for call in uploads if call[2] == tag]
                self.assertEqual(len(tag_uploads), len(release.PLATFORMS))
                self.assertIn("--clobber", tag_uploads[0])
                self.assertTrue(all("--clobber" not in call for call in tag_uploads[1:]))

            damaged = root / "linux-x86_64-musl" / release.asset_names("v3.0.0", "linux-x86_64-musl")[0]
            damaged.write_bytes(b"damaged")
            with self.assertRaises(ValueError):
                release.verify_platform_assets("v3.0.0", "linux-x86_64-musl", root / "linux-x86_64-musl")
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
                    abandoned = destination / ".moc-install.1234abcd"
                    live = destination / f".moc-install.{os.getpid()}.1234abcd"
                    recent = destination / ".moc-install.abc12345"
                    for folder in (abandoned, live, recent):
                        folder.mkdir()
                        (folder / "moc").write_bytes(b"partial")
                    for folder in (abandoned, live):
                        os.utime(folder, (1, 1))
                    (destination / ".moc-install.12345678").symlink_to(live, target_is_directory=True)
                    updated = subprocess.run(command, env=env, capture_output=True, text=True)
                    self.assertEqual(updated.returncode, 0, updated.stderr)
                    self.assertIn("已调用更新", updated.stdout)
                    self.assertFalse(abandoned.exists())
                    self.assertTrue((live / "moc").is_file())
                    self.assertTrue((recent / "moc").is_file())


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

    def test_windows_installer_selects_beta_across_release_pages(self):
        pwsh = shutil.which("pwsh") or shutil.which("pwsh.exe")
        if not pwsh:
            self.skipTest("需要 PowerShell")
        command = r'''
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Stop'
function Invoke-RestMethod($Uri) {
    $numbers = switch -Wildcard ($Uri) {
        '*&page=1' { 1..100 }
        '*&page=2' { 102, 101 }
        default { throw $Uri }
    }
    $releases = foreach ($n in $numbers) {
        $tag = "v1.0.0-beta.$n"
        $file = "moc-$tag-$platform.exe"
        [pscustomobject]@{ tag_name = $tag; draft = $false; assets = @(@{name = $file}, @{name = "$file.sha256"}) }
    }
    # 与 Invoke-RestMethod 一致，整页数组作为单个管道对象返回。
    return ,$releases
}
function Invoke-WebRequest($Uri) { throw [OperationCanceledException]::new($Uri) }
$dir = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
try {
    $installer = Get-Content -Raw -Encoding UTF8 ./distribution/install.ps1
    & ([scriptblock]::Create($installer)) -InstallDir $dir
} catch [OperationCanceledException] {
    $_.Exception.Message
} finally {
    if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
}
'''
        result = subprocess.run(
            [pwsh, "-NoProfile", "-NonInteractive", "-Command", command],
            cwd=ROOT, capture_output=True, encoding="utf-8", timeout=15,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("/v1.0.0-beta.102/moc-v1.0.0-beta.102-windows-", result.stdout)

    @unittest.skipIf(os.name == "nt", "Unix 安装脚本测试")
    def test_installers_choose_highest_semver_with_current_platform_assets(self):
        def release(tag, complete=True, draft=False, binary_only=False):
            name = f"moc-{tag}-linux-x86_64-musl"
            assets = []
            if complete or binary_only:
                assets.append({"name": name})
            if complete:
                assets.append({"name": name + ".sha256"})
            return {"tag_name": tag, "draft": draft, "prerelease": "-" in tag, "assets": assets}

        page_one = [{"tag_name": f"v0.1.{index}"} for index in range(93)]
        page_one.extend([
            release("v3.0.0", complete=False),
            release("v2.9.0"),
            release("v2.1.0-beta.2"),
            release("v2.1.0-beta.10"),
            release("v2.1.0-rc.9"),
            release("v9.0.0-beta.99", draft=True),
            release("v8.0.0-beta.01"),
        ])
        pages = {
            1: page_one,
            2: [
                release("v2.1.0-beta.11", complete=False, binary_only=True),
                release("v2.1.0-rc.10"),
                release("v8.0.0-nightly.1"),
                release("v4.0.0", complete=False, binary_only=True),
            ],
        }
        no_stable_pages = {
            1: [release("v2.1.0-beta.11", complete=False), release("v2.1.0-beta.10")],
        }
        requested_pages = []

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                from urllib.parse import parse_qs, urlparse
                parsed = urlparse(self.path)
                page = int(parse_qs(parsed.query)["page"][0])
                requested_pages.append((parsed.path, page))
                source = no_stable_pages if parsed.path.endswith("/no-stable") else pages
                body = json.dumps(source[page]).encode()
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
                expected = {"beta": "v2.1.0-beta.10", "rc": "v2.1.0-rc.10"}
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

                stable_dir = root / "stable"
                stable = subprocess.run(
                    ["bash", str(ROOT / "distribution/install"), "--install-dir", str(stable_dir)],
                    env=env, capture_output=True, text=True,
                )
                self.assertEqual(stable.returncode, 0, stable.stdout + stable.stderr)
                self.assertIn("moc 2.9.0", (stable_dir / "moc").read_text())

                automatic_dir = root / "automatic"
                env["MOC_RELEASES_API"] = f"http://127.0.0.1:{server.server_port}/releases/no-stable"
                automatic = subprocess.run(
                    ["bash", str(ROOT / "distribution/install"), "--install-dir", str(automatic_dir)],
                    env=env, capture_output=True, text=True,
                )
                self.assertEqual(automatic.returncode, 0, automatic.stdout + automatic.stderr)
                self.assertIn("moc 2.1.0-beta.10", (automatic_dir / "moc").read_text())
                self.assertIn("尚无稳定版，自动安装最新 beta", automatic.stderr)
                self.assertEqual(
                    requested_pages,
                    [("/releases", 1), ("/releases", 2)] * 3 + [("/releases/no-stable", 1)],
                )
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)


if __name__ == "__main__":
    unittest.main()
