#!/usr/bin/env python3
"""Build local Laravel 0.3.0 crates without modifying the Cargo registry."""

import argparse
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import tarfile
import tempfile
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parent
VERSION = "0.3.0"
# The published archives pinned by this repository's Cargo.lock.
CHECKSUMS = {
    "laravel-rust": "59366132999ea50a4e84ddffdce03be71a457b3da391df31f26067eb5ad11c90",
    "laravel-rust-database": "e3a82b21057aecc5480e1f037c6fb12bc5d97ddbc4408e4e7fc01de76934fd80",
    "laravel-rust-queue": "ee3b222e26d56c15c593dc64ce18f52471b3f24524cf861b256ee1a848318a47",
}


def archive(name):
    filename = f"{name}-{VERSION}.crate"
    cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    cached = next((cargo / "registry/cache").glob(f"*/{filename}"), None)
    if cached:
        data = cached.read_bytes()
    else:
        with urlopen(f"https://static.crates.io/crates/{name}/{filename}", timeout=60) as response:
            data = response.read()
    if hashlib.sha256(data).hexdigest() != CHECKSUMS[name]:
        raise ValueError(f"checksum mismatch for {filename}")
    return data


def extract(name, destination):
    with tarfile.open(fileobj=io.BytesIO(archive(name)), mode="r:gz") as crate:
        for member in crate:
            if not member.isfile():
                continue
            path = PurePosixPath(member.name).relative_to(f"{name}-{VERSION}")
            if ".." in path.parts or "\\" in member.name:
                raise ValueError(f"invalid archive path {member.name}")
            target = destination / name / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(crate.extractfile(member).read())


def install(destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as stage:
        vendor = Path(stage) / "vendor"
        for name in CHECKSUMS:
            extract(name, vendor)
        subprocess.run(
            ["git", "apply", "--no-index", "--whitespace=error-all", str(ROOT / f"laravel-{VERSION}.patch")],
            cwd=vendor,
            env={**os.environ, "GIT_CEILING_DIRECTORIES": stage},
            check=True,
        )
        db = vendor / "laravel-rust-database/src/db"
        shutil.copytree(ROOT / "driver", db / "driver/oracle")
        (db / "builder/compile").mkdir(exist_ok=True)
        shutil.copyfile(ROOT / "builder.rs", db / "builder/compile/oracle.rs")
        if destination.exists() and (not destination.is_dir() or any(destination.iterdir())):
            # Never discard local edits, even when re-running the installer.
            for source in vendor.rglob("*"):
                if source.is_file():
                    current = destination / source.relative_to(vendor)
                    if not current.is_file() or current.read_bytes() != source.read_bytes():
                        raise ValueError(f"{current} differs or is missing. Choose a new destination.")
        else:
            vendor.rename(destination)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", nargs="?", type=Path, default=ROOT / "vendor")
    destination = parser.parse_args().destination.resolve()
    try:
        install(destination)
    except (OSError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Installation failed. {error}\n")
    print("Use these overrides in the application's workspace Cargo.toml.\n")
    print("[patch.crates-io]")
    for name in CHECKSUMS:
        path = Path(os.path.relpath(destination / name)).as_posix()
        print(f'{name} = {{ path = {json.dumps(path, ensure_ascii=False)} }}')


if __name__ == "__main__":
    main()
