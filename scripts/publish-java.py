#!/usr/bin/env python3
"""Put Liberica JRE 27 (with JavaFX) into the folder our server gives to the prestarter.

Run on the LaunchServer machine, from the LaunchServer working directory:

    python3 publish-java.py updates/java27

For every platform it stores the archive and then `<platform>.json`, after checking
the archive against the size and SHA-256 published for the BellSoft release.
"""
import argparse
import hashlib
import json
import os
import re
import sys
import urllib.parse
import urllib.request

FEATURE = 27
API = "https://api.github.com/repos/bell-sw/Liberica/releases"
PLATFORMS = {
    "windows-amd64": "zip",
    "windows-aarch64": "zip",
    "linux-amd64": "tar.gz",
    "linux-aarch64": "tar.gz",
    "macos-amd64": "tar.gz",
    "macos-aarch64": "tar.gz",
}


def open_url(url):
    return urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "publish-java"}), timeout=60)


def version_key(tag):
    return [int(part) for part in re.findall(r"\d+", tag)]


def find_release(version):
    if version:
        with open_url(f"{API}/tags/{urllib.parse.quote(version)}") as response:
            release = json.load(response)
    else:
        with open_url(f"{API}?per_page=30") as response:
            releases = [
                r for r in json.load(response)
                if not r["draft"] and not r["prerelease"] and version_key(r["tag_name"])[:1] == [FEATURE]
            ]
        if not releases:
            sys.exit(f"No Java {FEATURE} release found, pass --version")
        release = max(releases, key=lambda r: version_key(r["tag_name"]))
    if version_key(release["tag_name"])[:1] != [FEATURE]:
        sys.exit(f"{release['tag_name']} is not Java {FEATURE}")
    return release


def write_atomically(path, data):
    with open(path + ".part", "wb") as file:
        file.write(data)
    os.replace(path + ".part", path)


def publish(release, platform, output):
    tag = release["tag_name"]
    extension = PLATFORMS[platform]
    asset_name = f"bellsoft-jre{tag}-{platform}-full.{extension}"
    asset = next((a for a in release["assets"] if a["name"] == asset_name), None)
    if asset is None:
        sys.exit(f"Release {tag} has no file {asset_name}")
    algorithm, _, expected = (asset.get("digest") or "").partition(":")
    if algorithm != "sha256":
        sys.exit(f"GitHub did not publish a SHA-256 for {asset_name}")

    # No '+' in the name: web servers may treat it as a space.
    filename = f"jre-{tag.replace('+', '_')}-{platform}.{extension}"
    path = os.path.join(output, filename)
    digest, size = hashlib.sha256(), 0
    print(f"Downloading {asset_name}")
    with open_url(asset["browser_download_url"]) as response, open(path + ".part", "wb") as file:
        while chunk := response.read(1024 * 1024):
            file.write(chunk)
            digest.update(chunk)
            size += len(chunk)
    if size != asset["size"] or digest.hexdigest() != expected:
        os.remove(path + ".part")
        sys.exit(f"{asset_name} is damaged, nothing was published for {platform}")
    os.replace(path + ".part", path)

    manifest = {"version": tag, "filename": filename, "size": size, "sha256": expected}
    write_atomically(os.path.join(output, f"{platform}.json"), json.dumps(manifest, indent=2).encode())
    print(f"Published {platform}: {filename}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("output", help="folder served to the prestarter, e.g. updates/java27")
    parser.add_argument("--version", help="BellSoft release tag, e.g. 27.0.1.1+5 (default: newest 27)")
    parser.add_argument("--platform", action="append", choices=PLATFORMS, help="default: all")
    args = parser.parse_args()

    release = find_release(args.version)
    os.makedirs(args.output, exist_ok=True)
    for platform in args.platform or PLATFORMS:
        publish(release, platform, args.output)


if __name__ == "__main__":
    main()
