"""Sign the four native packages and build the feed understood by both desktops."""

import base64
import json
import os
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path


def decode(text):
    return base64.b64decode(text.strip(), validate=True)


def parse_pubkey_key_id(public):
    header, key = public.decode().splitlines()
    raw = decode(key)
    if not header.startswith("untrusted comment:") or len(raw) != 42 or raw[:2] != b"Ed":
        raise ValueError("Invalid Minisign public key")
    return raw[2:10]


def parse_sig(signature):
    header, data, trusted, _ = decode(signature).decode().splitlines()
    raw = decode(data)
    if not header.startswith("untrusted comment:") or not trusted.startswith("trusted comment: "):
        raise ValueError("Missing Minisign signature headers")
    if len(raw) != 74 or raw[:2] not in (b"Ed", b"ED"):
        raise ValueError("Invalid Minisign signature payload")
    fields = trusted.removeprefix("trusted comment: ").split("\t")
    return raw[2:10], next((f[8:] for f in fields if f.startswith("version:")), None)


def sign(version):
    notes = os.environ["RELEASE_NOTES"]
    if not notes.strip():
        raise ValueError("Missing release notes")
    root = f"https://github.com/{os.environ['GITHUB_REPOSITORY']}/releases/download/v{version}"
    packages = {
        "darwin-aarch64": f"Spark_{version}_aarch64.app.tar.gz",
        "darwin-x86_64": f"Spark_{version}_x64.app.tar.gz",
        "windows-x86_64": f"Spark_{version}_x64-setup.exe",
        "linux-x86_64-tar": f"Spark_{version}_linux_x86_64.tar.gz",
    }
    platforms = {}
    public = decode(os.environ["SPARK_UPDATER_PUBKEY"])
    key_id = parse_pubkey_key_id(public)
    with tempfile.TemporaryDirectory() as tmp:
        secret = Path(tmp, "secret.key")
        pub = Path(tmp, "public.key")
        sig = Path(tmp, "signature")
        secret.write_bytes(decode(os.environ.pop("TAURI_SIGNING_PRIVATE_KEY")))
        password = os.environ.pop("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", "")
        pub.write_bytes(public)
        for target, name in packages.items():
            comment = f"file:{name}\tversion:{version}"
            subprocess.run(["minisign", "-S", "-s", secret, "-m", name, "-x", sig, "-t", comment],
                           input=(password + "\n").encode(), check=True)
            subprocess.run(["minisign", "-V", "-p", pub, "-m", name, "-x", sig], check=True)
            signature = base64.b64encode(sig.read_bytes()).decode()
            if parse_sig(signature) != (key_id, version):
                raise ValueError(f"{name}: wrong signing key or version")
            Path(name + ".sig").write_text(signature)
            platforms[target] = {"url": f"{root}/{name}", "signature": signature}

    latest = dict(version=version, notes=notes, pub_date=datetime.now(timezone.utc).isoformat(),
                  platforms=platforms)
    Path("latest.json").write_text(json.dumps(latest, indent=2) + "\n")


if __name__ == "__main__":
    sign(sys.argv[1])
