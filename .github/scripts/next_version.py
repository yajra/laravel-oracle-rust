"""Print the next release version, or nothing if main has no releasable commits."""

import hashlib
import io
import json
import re
import subprocess
import tarfile
import tomllib
from pathlib import Path
from urllib.error import HTTPError


def fetch(url):
    response = subprocess.check_output([
        "curl", "--silent", "--show-error", "--location", "--retry", "3",
        "--max-time", "60", "--write-out", "\n%{http_code}", url,
    ])
    body, _, status = response.rpartition(b"\n")
    if status != b"200":
        raise HTTPError(url, int(status), "Registry download failed", {}, None)
    return body


def latest_version(versions, manifest_major):
    # Yanked versions still occupy their version number on crates.io.
    stable = (
        tuple(map(int, version.split(".")))
        for version in versions
        if re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version)
    )
    return max((version for version in stable if version[0] <= manifest_major), default=None)


def index_path(name):
    name = name.lower()
    if len(name) <= 2:
        return f"{len(name)}/{name}"
    if len(name) == 3:
        return f"3/{name[0]}/{name}"
    return f"{name[:2]}/{name[2:4]}/{name}"


def published_release(name, manifest_major):
    try:
        index = fetch(f"https://index.crates.io/{index_path(name)}")
    except HTTPError as error:
        if error.code != 404:
            raise
        raise SystemExit(
            f"{name} has no crates.io release. Publish the first version from a clean "
            "commit and configure Trusted Publishing before running this workflow."
        ) from None

    checksums = {row["vers"]: row["cksum"] for row in map(json.loads, index.splitlines())}
    latest = latest_version(checksums, manifest_major)
    if latest is None:
        raise SystemExit(f"No compatible stable release of {name} exists on crates.io.")
    version = ".".join(map(str, latest))
    archive = f"{name}-{version}"
    data = fetch(f"https://static.crates.io/crates/{name}/{archive}.crate")
    if hashlib.sha256(data).hexdigest() != checksums[version]:
        raise SystemExit(f"Registry checksum mismatch for {archive}.")
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as crate:
        try:
            git = json.load(crate.extractfile(f"{archive}/.cargo_vcs_info.json"))["git"]
        except KeyError:
            raise SystemExit(f"{archive} has no source commit metadata.") from None
    if git.get("dirty") or not re.fullmatch("[0-9a-f]{40}", git.get("sha1", "")):
        raise SystemExit(f"{archive} must identify a clean Git commit.")
    return latest, git["sha1"]


def next_version(version, messages):
    major, minor, patch = version
    bump = None
    for message in messages:
        subject, _, body = message.partition("\n")
        header = re.fullmatch(r"([\w-]+)(?:\([^)]+\))?(!)?: .+", subject)
        if (header and header[2]) or re.search(r"^BREAKING[ -]CHANGE: .+", body, re.M):
            if major == 0:
                return 0, minor + 1, 0
            return major + 1, 0, 0
        if header and header[1] == "feat":
            bump = (major, minor + 1, 0)
        elif header and header[1] in {"fix", "perf", "revert"} and bump is None:
            bump = (major, minor, patch + 1)
    return bump


if __name__ == "__main__":
    package = tomllib.loads(Path("Cargo.toml").read_text())["package"]
    manifest_major = int(package["version"].split(".")[0])
    version, commit = published_release(package["name"], manifest_major)
    subprocess.run(["git", "merge-base", "--is-ancestor", commit, "HEAD"], check=True)
    history = subprocess.check_output(
        ["git", "log", "-z", "--format=%B", f"{commit}..HEAD"], text=True
    )
    release = next_version(version, history.split("\0"))
    if release:
        print(".".join(map(str, release)))
