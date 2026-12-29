"""Helps the release workflow: checks the version, takes the release notes
from CHANGELOG.md, and writes the signed update.json that running copies of
Quire read (src/update.rs).

    release.py check VERSION
    release.py notes VERSION
    release.py sign VERSION FOLDER     (key: $UPDATE_KEY, an Ed25519 PEM)
"""

import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
FILES = {
    "linux-x86_64": "Quire-linux-x86_64.AppImage",
    "windows-x86_64": "Quire-windows-x86_64.zip",
    "macos-aarch64": "Quire-macos-apple-silicon.zip",
}


def notes(version):
    found = []
    inside = False
    for line in (ROOT / "CHANGELOG.md").read_text(encoding="utf-8").splitlines():
        if line.startswith("## "):
            inside = line[3:].split()[:1] == [version]
        elif inside:
            found.append(line)
    text = "\n".join(found).strip()
    if not text:
        sys.exit(f"CHANGELOG.md has no section for {version}")
    return text


def check(version):
    notes(version)
    cargo = re.search(r'^version = "(.*)"', (ROOT / "Cargo.toml").read_text(), re.M).group(1)
    plist = re.findall(r"Version</key><string>(\d+\.\d+\.\d+)<", (ROOT / "packaging/Info.plist").read_text())
    for where, found in [("Cargo.toml", cargo), *(("Info.plist", v) for v in plist)]:
        if found != version:
            sys.exit(f"The tag says {version}, but {where} says {found}")


def sign(version, folder):
    files = []
    for system, name in FILES.items():
        data = (folder / name).read_bytes()
        files.append({"system": system, "name": name, "size": len(data), "sha256": hashlib.sha256(data).hexdigest()})
    text = json.dumps({"version": version, "notes": notes(version), "files": files}, ensure_ascii=False)
    with tempfile.TemporaryDirectory() as private:
        key, message = pathlib.Path(private, "key"), pathlib.Path(private, "message")
        key.touch(mode=0o600)
        key.write_text(os.environ["UPDATE_KEY"].strip() + "\n")
        message.write_bytes(text.encode())
        command = ["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", message]
        signature = subprocess.run(command, check=True, stdout=subprocess.PIPE).stdout
    (folder / "update.json").write_text(json.dumps({"signed": text, "signature": signature.hex()}), encoding="utf-8")


if __name__ == "__main__":
    what, version = sys.argv[1:3]
    if what == "check":
        check(version)
    elif what == "notes":
        print(notes(version))
    elif what == "sign":
        sign(version, pathlib.Path(sys.argv[3]))
    else:
        sys.exit(__doc__)
