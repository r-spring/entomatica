"""Compare a local VSIX with its source checkout and staged binaries (Python 3.11+).

Run python3 -B tools/verify_vsix.py [path-to-vsix] after packaging.
SPDX-License-Identifier: GPL-3.0-only
"""

import argparse
import json
from pathlib import Path
import tomllib
from xml.etree import ElementTree
from zipfile import BadZipFile, ZipFile


ROOT = Path(__file__).resolve().parents[1]


def source_files(client):
    files = {"extension/package.json": client / "package.json", "extension/LICENSE.txt": client / "LICENSE"}
    for pattern in ("*.js", "host/**/*", "media/**/*", "bin/**/*"):
        for path in client.glob(pattern):
            if path.is_file():
                files["extension/" + path.relative_to(client).as_posix()] = path
    return files


def verify(root, vsix):
    client = root / "clients" / "vscode"
    package = json.loads((client / "package.json").read_bytes())
    cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    version = package["version"]
    if version != cargo["package"]["version"]:
        raise ValueError("Cargo.toml and package.json versions differ")
    files = source_files(client)
    # vsce generates the XML, rewrites relative README links, and renames LICENSE.
    expected = set(files) | {"extension.vsixmanifest", "[Content_Types].xml", "extension/readme.md"}
    with ZipFile(vsix) as archive:
        names = archive.namelist()
        if len(set(names)) != len(names):
            raise ValueError("duplicate entries in VSIX")
        if "extension.vsixmanifest" not in names:
            raise ValueError("missing extension.vsixmanifest")
        manifest = ElementTree.fromstring(archive.read("extension.vsixmanifest"))
        identities = manifest.findall("./{*}Metadata/{*}Identity")
        if len(identities) != 1:
            raise ValueError("expected one VSIX manifest identity")
        for key, value in (("Version", version), ("Id", package["name"]), ("Publisher", package["publisher"])):
            actual = identities[0].get(key)
            if actual != value:
                raise ValueError(f"VSIX {key} is {actual!r}, expected {value!r}")
        missing, extra = expected.difference(names), set(names) - expected
        if missing or extra:
            raise ValueError(f"VSIX file list differs. Missing {sorted(missing)}, unexpected {sorted(extra)}")
        for name, source in sorted(files.items()):
            with archive.open(name) as bundled, source.open("rb") as local:
                while True:
                    block = local.read(1024 * 1024)
                    if bundled.read(1024 * 1024) != block:
                        raise ValueError(f"VSIX bytes differ from source for {name}")
                    if not block:
                        break
    binaries = sum(name.startswith("extension/bin/") for name in files)
    count = "1 staged binary" if binaries == 1 else f"{binaries} staged binaries"
    return f"Verified VSIX v{version} against {len(files)} source files including {count}"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("vsix", nargs="?", type=Path, default=ROOT / "clients/vscode/entomatica.vsix")
    args = parser.parse_args()
    try:
        print(verify(ROOT, args.vsix))
    except (OSError, BadZipFile, ElementTree.ParseError, KeyError, ValueError) as error:
        parser.exit(1, f"VSIX verification failed. {error}\n")
