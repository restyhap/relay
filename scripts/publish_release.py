#!/usr/bin/env python3
"""Publish already-built installers to GitHub and Gitee releases.

Creates the release if missing, updates title/body on an existing release, and
uploads only missing assets. Tokens are read from the environment and never
printed; Gitee tokens embedded in request URLs are redacted from errors.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from pathlib import Path


def redact(value: object, *secrets: str) -> str:
    text = str(value)
    for secret in secrets:
        if secret:
            text = text.replace(secret, "***")
            text = text.replace(urllib.parse.quote(secret), "***")
    return text


def read_body(error: urllib.error.HTTPError) -> str:
    try:
        return error.read().decode("utf-8", "replace")[:800]
    except Exception:
        return ""


def request_json(
    url: str,
    *,
    method: str = "GET",
    token: str | None = None,
    token_prefix: str = "Bearer ",
    headers: dict[str, str] | None = None,
    json_body: object | None = None,
    raw_body: bytes | None = None,
    secrets: tuple[str, ...] = (),
    timeout: int = 120,
) -> object:
    request_headers = dict(headers or {})
    if token:
        request_headers["Authorization"] = token_prefix + token
    data = raw_body
    if json_body is not None:
        data = json.dumps(json_body).encode("utf-8")
        request_headers.setdefault("Content-Type", "application/json")
    request = urllib.request.Request(url, data=data, method=method, headers=request_headers)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            payload = response.read()
            if not payload:
                return None
            return json.loads(payload.decode("utf-8"))
    except urllib.error.HTTPError as error:
        body = read_body(error)
        raise RuntimeError(
            redact(f"HTTP {error.code} {method} {url}: {body}", *secrets)
        ) from None
    except Exception as error:
        raise RuntimeError(redact(f"{method} {url}: {error}", *secrets)) from None


def github_request(
    repo: str,
    token: str,
    path: str,
    *,
    method: str = "GET",
    json_body: object | None = None,
    raw_body: bytes | None = None,
    content_type: str | None = None,
    timeout: int = 120,
) -> object:
    url = f"https://api.github.com/repos/{repo}{path}"
    headers = {
        "Accept": "application/vnd.github+json",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    if content_type:
        headers["Content-Type"] = content_type
    return request_json(
        url,
        method=method,
        token=token,
        headers=headers,
        json_body=json_body,
        raw_body=raw_body,
        secrets=(token,),
        timeout=timeout,
    )


def publish_github(
    repo: str,
    token: str,
    tag: str,
    title: str,
    notes: str,
    assets: list[Path],
) -> str:
    release: dict | None = None
    try:
        found = github_request(repo, token, f"/releases/tags/{urllib.parse.quote(tag)}")
        if isinstance(found, dict):
            release = found
    except RuntimeError as error:
        if "HTTP 404" not in str(error):
            raise

    if release is None:
        created = github_request(
            repo,
            token,
            "/releases",
            method="POST",
            json_body={
                "tag_name": tag,
                "name": title,
                "body": notes,
                "draft": False,
                "prerelease": False,
                "make_latest": "true",
            },
        )
        if not isinstance(created, dict) or not created.get("id"):
            raise RuntimeError(f"GitHub release create returned no id for {tag}")
        release = created
    elif release.get("name") != title or release.get("body") != notes:
        updated = github_request(
            repo,
            token,
            f"/releases/{release['id']}",
            method="PATCH",
            json_body={"name": title, "body": notes},
        )
        if isinstance(updated, dict):
            release = updated

    release_id = int(release["id"])
    existing = {
        str(item.get("name")): int(item.get("size") or 0)
        for item in release.get("assets", [])
        if isinstance(item, dict)
    }
    for asset in sorted(assets, key=lambda path: path.name):
        size = asset.stat().st_size
        if asset.name in existing:
            if existing[asset.name] != size:
                raise RuntimeError(
                    f"GitHub asset {asset.name} already exists with size "
                    f"{existing[asset.name]}, local size {size}"
                )
            print(f"github: keep existing {asset.name} ({size} bytes)", flush=True)
            continue
        query = urllib.parse.urlencode({"name": asset.name})
        uploaded = request_json(
            f"https://uploads.github.com/repos/{repo}/releases/{release_id}/assets?{query}",
            method="POST",
            token=token,
            headers={
                "Accept": "application/vnd.github+json",
                "X-GitHub-Api-Version": "2022-11-28",
                "Content-Type": "application/octet-stream",
            },
            raw_body=asset.read_bytes(),
            secrets=(token,),
            timeout=600,
        )
        if not isinstance(uploaded, dict) or uploaded.get("name") != asset.name:
            raise RuntimeError(f"GitHub upload returned unexpected result for {asset.name}")
        print(f"github: uploaded {asset.name} ({size} bytes)", flush=True)
    return str(release.get("html_url") or f"https://github.com/{repo}/releases/tag/{tag}")


def gitee_publish_request(
    repo: str,
    token: str,
    path: str,
    *,
    method: str = "GET",
    form: dict[str, object] | None = None,
    multipart: tuple[dict[str, str], dict[str, tuple[str, bytes, str]]] | None = None,
    timeout: int = 120,
) -> object:
    base = f"https://gitee.com/api/v5/repos/{repo}{path}"
    headers: dict[str, str] = {}
    data: bytes | None = None
    if multipart is not None:
        fields, files = multipart
        boundary = "----relay" + uuid.uuid4().hex
        chunks: list[bytes] = []
        for key, value in fields.items():
            chunks.extend(
                [
                    f"--{boundary}\r\n".encode(),
                    f'Content-Disposition: form-data; name="{key}"\r\n\r\n'.encode(),
                    str(value).encode("utf-8") + b"\r\n",
                ]
            )
        for key, (filename, content, content_type) in files.items():
            chunks.extend(
                [
                    f"--{boundary}\r\n".encode(),
                    (
                        f'Content-Disposition: form-data; name="{key}"; '
                        f'filename="{filename}"\r\n'
                    ).encode(),
                    f"Content-Type: {content_type}\r\n\r\n".encode(),
                    content,
                    b"\r\n",
                ]
            )
        chunks.append(f"--{boundary}--\r\n".encode())
        data = b"".join(chunks)
        headers["Content-Type"] = f"multipart/form-data; boundary={boundary}"
        url = base
    else:
        encoded = {"access_token": token}
        if form:
            encoded.update(form)
        if method == "GET":
            query = urllib.parse.urlencode(encoded)
            url = f"{base}?{query}" if query else base
        else:
            data = urllib.parse.urlencode(encoded).encode("utf-8")
            headers["Content-Type"] = "application/x-www-form-urlencoded"
            url = base
    return request_json(
        url,
        method=method,
        headers=headers,
        raw_body=data,
        secrets=(token,),
        timeout=timeout,
    )


def publish_gitee(
    repo: str,
    token: str,
    tag: str,
    title: str,
    notes: str,
    assets: list[Path],
) -> str:
    release: dict | None = None
    try:
        found = gitee_publish_request(
            repo, token, f"/releases/tags/{urllib.parse.quote(tag)}"
        )
        if isinstance(found, dict):
            release = found
    except RuntimeError as error:
        if "HTTP 404" not in str(error) and "HTTP 400" not in str(error):
            raise

    if release is None:
        created = gitee_publish_request(
            repo,
            token,
            "/releases",
            method="POST",
            form={
                "tag_name": tag,
                "name": title,
                "body": notes,
                "prerelease": 0,
                "target_commitish": "main",
            },
        )
        if not isinstance(created, dict) or not created.get("id"):
            raise RuntimeError(f"Gitee release create returned no id for {tag}")
        release = created
    elif release.get("name") != title or release.get("body") != notes:
        updated = gitee_publish_request(
            repo,
            token,
            f"/releases/{release['id']}",
            method="PATCH",
            form={"name": title, "body": notes},
        )
        if isinstance(updated, dict):
            release = updated

    release_id = int(release["id"])
    try:
        listed = gitee_publish_request(
            repo, token, f"/releases/{release_id}/attach_files"
        )
        existing = {
            str(item.get("name")): int(item.get("size") or 0)
            for item in (listed if isinstance(listed, list) else [])
            if isinstance(item, dict) and item.get("name")
        }
    except RuntimeError:
        existing = {}
    for asset in sorted(assets, key=lambda path: path.name):
        size = asset.stat().st_size
        if asset.name in existing:
            if existing[asset.name] != size:
                raise RuntimeError(
                    f"Gitee asset {asset.name} already exists with size "
                    f"{existing[asset.name]}, local size {size}"
                )
            print(f"gitee: keep existing {asset.name} ({size} bytes)", flush=True)
            continue
        content_type = (
            "application/octet-stream" if asset.suffix.lower() != ".deb" else "application/vnd.debian.binary-package"
        )
        try:
            uploaded = gitee_publish_request(
                repo,
                token,
                f"/releases/{release_id}/attach_files",
                method="POST",
                multipart=(
                    {"access_token": token},
                    {"file": (asset.name, asset.read_bytes(), content_type)},
                ),
                timeout=300,
            )
        except RuntimeError:
            # Gitee can accept the complete file but leave the HTTP response
            # hanging until the client times out. Re-query the attachment list
            # and treat a matching name+size as success instead of failing CI.
            confirmed = False
            for _ in range(5):
                try:
                    listed = gitee_publish_request(
                        repo, token, f"/releases/{release_id}/attach_files"
                    )
                    sizes = {
                        str(item.get("name")): int(item.get("size") or 0)
                        for item in (listed if isinstance(listed, list) else [])
                        if isinstance(item, dict) and item.get("name")
                    }
                    if sizes.get(asset.name) == size:
                        confirmed = True
                        break
                except RuntimeError:
                    pass
                time.sleep(2)
            if not confirmed:
                raise
            print(
                f"gitee: confirmed after timeout {asset.name} ({size} bytes)",
                flush=True,
            )
            existing[asset.name] = size
            continue
        if not isinstance(uploaded, dict) or uploaded.get("name") != asset.name:
            raise RuntimeError(f"Gitee upload returned unexpected result for {asset.name}")
        existing[asset.name] = size
        print(f"gitee: uploaded {asset.name} ({size} bytes)", flush=True)
    return str(release.get("html_url") or f"https://gitee.com/{repo}/releases/tag/{tag}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--title", required=True)
    parser.add_argument("--notes-file", required=True)
    parser.add_argument("--github-repo")
    parser.add_argument("--gitee-repo")
    parser.add_argument("--assets", nargs="+", required=True)
    args = parser.parse_args()

    notes_path = Path(args.notes_file)
    if not notes_path.is_file():
        raise SystemExit(f"notes file not found: {notes_path}")
    notes = notes_path.read_text(encoding="utf-8")
    assets = [Path(path) for path in args.assets]
    for asset in assets:
        if not asset.is_file() or asset.stat().st_size == 0:
            raise SystemExit(f"missing or empty asset: {asset}")

    if args.github_repo:
        token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
        if not token:
            raise SystemExit("GH_TOKEN/GITHUB_TOKEN is required for GitHub publishing")
        url = publish_github(args.github_repo, token, args.tag, args.title, notes, assets)
        print(f"github_release={url}", flush=True)

    if args.gitee_repo:
        token = os.environ.get("GITEE_ACCESS_TOKEN")
        if not token:
            raise SystemExit("GITEE_ACCESS_TOKEN is required for Gitee publishing")
        url = publish_gitee(args.gitee_repo, token, args.tag, args.title, notes, assets)
        print(f"gitee_release={url}", flush=True)

    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except RuntimeError as error:
        print(f"publish failed: {error}", file=sys.stderr)
        sys.exit(1)
