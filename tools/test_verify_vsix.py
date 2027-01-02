"""Disposable VSIX packaging tests. SPDX-License-Identifier: GPL-3.0-only"""

from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
import warnings
from zipfile import ZIP_DEFLATED, ZipFile

from verify_vsix import verify


class VerifyVsix(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.client = self.root / "clients/vscode"
        self.vsix = self.root / "example.vsix"
        (self.root / "Cargo.toml").write_text('[package]\nversion = "1.2.3"\n', encoding="utf-8")
        self.entries = {
            "extension.vsixmanifest": b'<PackageManifest xmlns="urn:test"><Metadata><Identity Id="example" Publisher="example" Version="1.2.3"/></Metadata></PackageManifest>',
            "[Content_Types].xml": b"<Types/>",
            "extension/readme.md": b"rewritten links",
        }
        for name, data in {
            "package.json": b'{"name":"example","publisher":"example","version":"1.2.3"}',
            "LICENSE": b"license",
            "extension.js": b"start()",
            "host/feed.js": b"feed()",
            "media/board/accounts.css": b".account {}",
            "media/icon.png": b"\x89PNG",
            "bin/linux-arm64/entomatica": b"\xff" * (1024 * 1024 + 3),
        }.items():
            path = self.client / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            self.entries["extension/" + ("LICENSE.txt" if name == "LICENSE" else name)] = data

    def check(self):
        with ZipFile(self.vsix, "w", compression=ZIP_DEFLATED) as archive:
            for name, data in self.entries.items():
                archive.writestr(name, data)
        return verify(self.root, self.vsix)

    def test_with_and_without_staged_binary(self):
        self.assertIn("1 staged binary", self.check())
        (self.client / "bin/linux-arm64/entomatica").unlink()
        del self.entries["extension/bin/linux-arm64/entomatica"]
        self.assertIn("0 staged binaries", self.check())

    def test_same_size_substitutions(self):
        for name, data in self.entries.items():
            if not name.startswith("extension/") or name.endswith("readme.md"):
                continue
            with self.subTest(name=name):
                self.entries[name] = data[:-1] + b"!"
                with self.assertRaisesRegex(ValueError, "bytes differ"):
                    self.check()
                self.entries[name] = data

    def test_version_and_manifest_identity(self):
        original = self.entries["extension.vsixmanifest"]
        for field in ("Version", "Publisher", "Id"):
            with self.subTest(field=field):
                self.entries["extension.vsixmanifest"] = original.replace(field.encode() + b"=", b"Other=")
                with self.assertRaisesRegex(ValueError, field):
                    self.check()
        (self.root / "Cargo.toml").write_text('[package]\nversion = "0.0.1"\n', encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "versions differ"):
            self.check()

    def test_missing_unexpected_and_duplicate(self):
        self.check()
        with ZipFile(self.vsix, "a") as archive, warnings.catch_warnings():
            warnings.filterwarnings("ignore", message="Duplicate name")
            archive.writestr("extension/extension.js", b"other()")
        with self.assertRaisesRegex(ValueError, "duplicate"):
            verify(self.root, self.vsix)
        self.entries["extension/stale.js"] = b"old()"
        with self.assertRaisesRegex(ValueError, "stale.js"):
            self.check()
        del self.entries["extension/stale.js"], self.entries["extension/host/feed.js"]
        with self.assertRaisesRegex(ValueError, "host/feed.js"):
            self.check()


if __name__ == "__main__":
    unittest.main()
