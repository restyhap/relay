#!/usr/bin/env python3
"""Mirror a GitHub release's installer assets to the matching Gitee release.

GitHub Actions runners can publish GitHub assets reliably but uploads from
those runners to Gitee can stall. This local helper downloads the GitHub
release assets with parallel range requests, verifies every SHA256 against the
GitHub API digest, and uploads the verified files to Gitee.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from publish_release import publish_gitee  # noqa: E402


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def gh_token() -> str:
    gh = shutil.which("gh") or "/opt/homebrew/bin/gh"
    return subprocess.check_output([gh, "auth", "token"], text=True).strip()


def release_assets(repo: str, tag: str) -> list[dict]:
    request = urllib.request.Request(
        f"https://api.github.com/repos/{repo}/releases/tags/{tag}",
        headers={"User-Agent": "relay-release-mirror"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        release = json.loads(response.read().decode())
    return list(release.get("assets") or [])


def signed_asset_url(repo: str, token: str, asset_id: int) -> str:
    headers = subprocess.check_output(
        [
            "curl",
            "-sS",
            "-I",
            "--max-time",
            "30",
            "-H",
            f"Authorization: Bearer {token}",
            "-H",
            "Accept: application/octet-stream",
            f"https://api.github.com/repos/{repo}/releases/assets/{asset_id}",
        ],
        text=True,
    )
    for line in headers.splitlines():
        if line.lower().startswith("location:"):
            return line.split(":", 1)[1].strip()
    raise RuntimeError(f"GitHub asset {asset_id} returned no signed URL")


def download_asset(repo: str, token: str, asset: dict, destination: Path) -> Path:
    name = str(asset["name"])
    size = int(asset["size"])
    expected = str(asset.get("digest") or "").split(":", 1)[-1]
    if not expected:
        raise RuntimeError(f"GitHub asset {name} has no digest")
    target = destination / name
    if target.exists() and target.stat().st_size == size and sha256(target) == expected:
        print(f"reuse {name} ({size} bytes)", flush=True)
        return target

    url = signed_asset_url(repo, token, int(asset["id"]))
    with open(target, "wb") as handle:
        handle.truncate(size)
    chunk_size = 1024 * 1024
    ranges = [
        (start, min(start + chunk_size - 1, size - 1))
        for start in range(0, size, chunk_size)
    ]

    def fetch(bounds: tuple[int, int]) -> int:
        start, end = bounds
        for attempt in range(4):
            try:
                request = urllib.request.Request(
                    url, headers={"Range": f"bytes={start}-{end}"}
                )
                with urllib.request.urlopen(request, timeout=120) as response:
                    data = response.read()
                if len(data) != end - start + 1:
                    raise RuntimeError(
                        f"range length {len(data)} != {end - start + 1}"
                    )
                fd = os.open(target, os.O_WRONLY)
                try:
                    os.pwrite(fd, data, start)
                finally:
                    os.close(fd)
                return len(data)
            except Exception:
                if attempt == 3:
                    raise
                time.sleep(1 + attempt)
        return 0

    started = time.time()
    with ThreadPoolExecutor(max_workers=32) as pool:
        futures = [pool.submit(fetch, bounds) for bounds in ranges]
        for future in as_completed(futures):
            future.result()
    actual = sha256(target)
    if actual != expected:
        raise RuntimeError(f"sha256 mismatch for {name}: {actual} != {expected}")
    seconds = max(time.time() - started, 0.001)
    print(
        f"verified {name} ({size} bytes, {size / seconds / 1024:.0f} KB/s)",
        flush=True,
    )
    return target


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--github-repo", default="restyhap/relay")
    parser.add_argument("--gitee-repo")
    parser.add_argument("--title")
    parser.add_argument("--notes-file")
    parser.add_argument("--work-dir")
    args = parser.parse_args()

    version = args.tag[1:] if args.tag.startswith("v") else args.tag
    title = args.title or f"Relay {version}"
    notes_file = Path(
        args.notes_file or Path("docs") / "releases" / f"v{version}.md"
    )
    if not notes_file.is_file():
        raise SystemExit(f"notes file not found: {notes_file}")
    notes = notes_file.read_text(encoding="utf-8")
    gitee_token = os.environ.get("GITEE_ACCESS_TOKEN")
    if not gitee_token:
        raise SystemExit("GITEE_ACCESS_TOKEN is required")
    gitee_repo = args.gitee_repo or args.github_repo

    work_dir = (
        Path(args.work_dir)
        if args.work_dir
        else Path(tempfile.mkdtemp(prefix=f"relay-mirror-{version}-"))
    )
    work_dir.mkdir(parents=True, exist_ok=True)
    token = gh_token()
    assets = release_assets(args.github_repo, args.tag)
    if not assets:
        raise SystemExit(f"GitHub release {args.tag} has no assets")
    files: list[Path] = []
    for asset in sorted(assets, key=lambda item: int(item["size"])):
        files.append(download_asset(args.github_repo, token, asset, work_dir))

    url = publish_gitee(
        gitee_repo, gitee_token, args.tag, title, notes, files
    )
    print(f"gitee_release={url}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
