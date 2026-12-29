#!/usr/bin/env python3
"""Put Liberica JRE 27 (with JavaFX) into the folder our server gives to the prestarter.

Run on the LaunchServer machine, from the LaunchServer working directory.

Publish an unpacked Java that you already have (it is only read, never changed):

    python3 publish-java.py --from-folder updates/jre-27.0.1.1 updates/java27

Or download Liberica from BellSoft, checked against the published size and SHA-256:

    python3 publish-java.py updates/java27

Both store the archive first and then `<platform>.json`.
"""
import argparse
import gzip
import hashlib
import json
import os
import re
import shutil
import stat
import sys
import tarfile
import tempfile
import urllib.error
import urllib.parse
import urllib.request
import zipfile

FEATURE = 27
# GitHub includes every asset in a release-list response. BellSoft currently returns tens of
# megabytes for 100 releases, so keep a generous hard bound instead of rejecting the real API.
MAX_API_JSON_BYTES = 64 * 1024 * 1024
MAX_METADATA_BYTES = 64 * 1024
API = "https://api.github.com/repos/bell-sw/Liberica/releases"
PLATFORMS = {
    "windows-amd64": "zip",
    "windows-aarch64": "zip",
    "linux-amd64": "tar.gz",
    "linux-aarch64": "tar.gz",
    "macos-amd64": "tar.gz",
    "macos-aarch64": "tar.gz",
}


class HTTPSRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Do not let an HTTPS release/asset URL redirect to plaintext HTTP."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if urllib.parse.urlparse(newurl).scheme.lower() != "https":
            raise urllib.error.URLError(f"Refusing insecure Java download redirect: {newurl}")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def open_url(url):
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme.lower() != "https" or not parsed.netloc:
        raise ValueError(f"Only an HTTPS Java download URL is allowed: {url}")
    opener = urllib.request.build_opener(HTTPSRedirectHandler)
    return opener.open(urllib.request.Request(url, headers={"User-Agent": "publish-java"}), timeout=60)


def read_bounded(reader, limit, description):
    """Read at most `limit` bytes, including when a stream returns short reads."""
    chunks = []
    size = 0
    while size <= limit:
        chunk = reader.read(min(1024 * 1024, limit + 1 - size))
        if not chunk:
            break
        size += len(chunk)
        if size > limit:
            raise ValueError(f"{description} is larger than {limit} bytes")
        chunks.append(chunk)
    return b"".join(chunks)


def read_json(response, limit, description):
    return json.loads(read_bounded(response, limit, description))


def version_key(tag):
    """Return a stable release's numeric base and build as a comparable key.

    Build metadata is not another component of the Java base version: ``27+36`` is older than
    ``27.0.1+11``, and ``27.0.1+11`` is older than ``27.0.1.1+5``. Qualified tags are deliberately
    excluded from automatic selection; an explicit ``--version`` can still publish them.
    """
    match = re.fullmatch(
        r"(?P<base>\d+(?:\.\d+)*)(?:[._+-](?P<build>\d+))?",
        tag,
    )
    if match is None:
        return None
    base = tuple(int(part) for part in match.group("base").split("."))
    build = int(match.group("build")) if match.group("build") is not None else -1
    return base, build


def valid_java_version(version):
    """Match the version grammar accepted by the prestarter manifest validator."""
    if not isinstance(version, str) or re.fullmatch(r"[A-Za-z0-9._+-]+", version) is None:
        return False
    parts = re.split(r"[.+_-]", version)
    feature = parts[0]
    # Keep the same non-empty-component grammar as Manifest::validate in the Rust client.
    return all(parts) and feature.isdigit() and int(feature) == FEATURE


def find_release(version):
    if version:
        # Validate before using the value in a URL. In particular, a slash must never be able
        # to change the API path and select a different release.
        if not valid_java_version(version):
            sys.exit(f"{version} is not a valid Java {FEATURE} version")
        with open_url(f"{API}/tags/{urllib.parse.quote(version, safe='')}") as response:
            release = read_json(response, MAX_API_JSON_BYTES, "GitHub release response")
    else:
        with open_url(f"{API}?per_page=100") as response:
            candidates = []
            for release in read_json(response, MAX_API_JSON_BYTES, "GitHub releases response"):
                if not isinstance(release, dict) or release.get("draft") or release.get("prerelease"):
                    continue
                tag = release.get("tag_name")
                if not valid_java_version(tag):
                    continue
                key = version_key(tag)
                if key is not None and key[0][0] == FEATURE:
                    candidates.append((key, release))
        if not candidates:
            sys.exit(f"No Java {FEATURE} release found, pass --version")
        release = max(candidates, key=lambda item: item[0])[1]
    if not valid_java_version(release["tag_name"]):
        sys.exit(f"{release['tag_name']} is not a valid Java {FEATURE} version")
    return release


def close_fd(fd):
    """Best-effort close while handling another exception."""
    try:
        os.close(fd)
    except OSError:
        pass


def temporary_output(path):
    """Create a fresh regular file beside path, never following an old `.part` link.

    `mkstemp` uses owner-only permissions; published files must instead remain readable by
    the web server, as ordinary files created with the process umask would be. Remove the
    legacy temporary path itself (not its target) so no stale link remains published.
    """
    path = os.fspath(path)
    try:
        os.remove(path + ".part")
    except FileNotFoundError:
        pass
    directory = os.path.dirname(path) or "."
    prefix = "." + os.path.basename(path) + "."
    fd, temporary = tempfile.mkstemp(prefix=prefix, suffix=".part", dir=directory)
    try:
        if hasattr(os, "fchmod"):
            os.fchmod(fd, 0o644)
        else:
            os.chmod(temporary, 0o644)
    except BaseException:
        close_fd(fd)
        try:
            remove_if_exists(temporary)
        except OSError:
            pass
        raise
    return fd, temporary


def remove_if_exists(path):
    try:
        os.remove(path)
    except FileNotFoundError:
        pass


def write_atomically(path, data):
    fd, temporary = temporary_output(path)
    try:
        try:
            file = os.fdopen(fd, "wb")
        except BaseException:
            close_fd(fd)
            raise
        with file:
            file.write(data)
        os.replace(temporary, path)
    except BaseException:
        remove_if_exists(temporary)
        raise


def release_asset(release, platform):
    """Find and validate one asset without writing anything to the output folder."""
    tag = release["tag_name"]
    if not valid_java_version(tag):
        sys.exit(f"Invalid Java version in release: {tag}")
    extension = PLATFORMS[platform]
    asset_name = f"bellsoft-jre{tag}-{platform}-full.{extension}"
    asset = next((a for a in release["assets"] if a["name"] == asset_name), None)
    if asset is None:
        sys.exit(f"Release {tag} has no file {asset_name}")
    algorithm, _, expected = (asset.get("digest") or "").partition(":")
    if algorithm != "sha256":
        sys.exit(f"GitHub did not publish a SHA-256 for {asset_name}")
    if len(expected) != 64 or any(character not in "0123456789abcdefABCDEF" for character in expected):
        sys.exit(f"GitHub published an invalid SHA-256 for {asset_name}")
    size = asset.get("size")
    if isinstance(size, bool) or not isinstance(size, int) or size < 0:
        sys.exit(f"GitHub published an invalid size for {asset_name}")
    url = asset.get("browser_download_url")
    parsed = urllib.parse.urlparse(url) if isinstance(url, str) else None
    if parsed is None or parsed.scheme != "https" or not parsed.netloc:
        sys.exit(f"GitHub published an unsafe download URL for {asset_name}")
    return asset, asset_name, expected.lower()


def publish(release, platform, output):
    tag = release["tag_name"]
    extension = PLATFORMS[platform]
    asset, asset_name, expected = release_asset(release, platform)

    # No '+' in the name: web servers may treat it as a space. Include the complete
    # checksum so a failed manifest update cannot leave an old manifest pointing at
    # a different archive with the same filename.
    filename = f"jre-{tag.replace('+', '_')}-{platform}-{expected}.{extension}"
    path = os.path.join(output, filename)
    digest, size = hashlib.sha256(), 0
    print(f"Downloading {asset_name}")
    fd, temporary = temporary_output(path)
    try:
        try:
            file = os.fdopen(fd, "wb")
        except BaseException:
            close_fd(fd)
            raise
        # Open the output first so a network failure also closes its descriptor.
        with file, open_url(asset["browser_download_url"]) as response:
            while chunk := response.read(1024 * 1024):
                if size + len(chunk) > asset["size"]:
                    raise ValueError(f"{asset_name} is larger than its declared size")
                file.write(chunk)
                digest.update(chunk)
                size += len(chunk)
        if size != asset["size"] or digest.hexdigest() != expected:
            raise ValueError(f"{asset_name} is damaged, nothing was published for {platform}")
        os.replace(temporary, path)
    except ValueError as error:
        remove_if_exists(temporary)
        sys.exit(str(error))
    except BaseException:
        remove_if_exists(temporary)
        raise

    manifest = {"version": tag, "filename": filename, "size": size, "sha256": expected}
    write_atomically(os.path.join(output, f"{platform}.json"), json.dumps(manifest, indent=2).encode())
    print(f"Published {platform}: {filename}")


def read_release_file(folder):
    """Return the Java home inside the folder and the properties from its `release` file."""
    for home in (folder, os.path.join(folder, "Contents", "Home")):
        path = os.path.join(home, "release")
        # Metadata is not allowed to be a link: otherwise reading it can disclose a file
        # outside the selected runtime before the archive validation gets a chance to run.
        if os.path.isfile(path) and not os.path.islink(path):
            with open(path, "rb") as file:
                data = read_bounded(file, MAX_METADATA_BYTES, "Java release metadata")
            pairs = (
                line.strip().split("=", 1)
                for line in data.decode("utf-8").splitlines()
                if "=" in line
            )
            return home, {key: value.strip('"') for key, value in pairs}
    found = ", ".join(sorted(os.listdir(folder))[:20])
    sys.exit(f"{folder} is not an unpacked Java (no `release` file). It contains: {found}")


def folder_platform(properties):
    # OpenJDK commonly writes the concrete Windows version (for example "Windows 10")
    # rather than just "Windows". Use the same normalization as the prestarter's release
    # metadata check, including the ARM64 spelling used by some JDK distributions.
    os_name = properties.get("OS_NAME", "").strip().lower()
    if os_name == "windows" or os_name.startswith("windows "):
        system = "windows"
    elif os_name == "linux":
        system = "linux"
    elif os_name in {"darwin", "mac os x", "macos"}:
        system = "macos"
    else:
        system = None
    arch = {
        "x86_64": "amd64",
        "amd64": "amd64",
        "aarch64": "aarch64",
        "arm64": "aarch64",
    }.get(properties.get("OS_ARCH", "").strip().lower())
    platform = f"{system}-{arch}"
    if platform not in PLATFORMS:
        sys.exit("Cannot detect the platform of this Java, pass --platform")
    return platform


def validate_archive_destination(path):
    """Reject an existing output that could alias another directory entry."""
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        return
    if not stat.S_ISREG(info.st_mode) or info.st_nlink > 1:
        raise ValueError(f"Refusing to overwrite a non-regular or hard-linked archive: {path}")


def validate_source_tree(folder, extension):
    """Reject links and special files that could publish data outside the Java folder.

    ZIP files are written as regular files by this project, so a symlink would silently copy
    its target (including a target outside `folder`). Tar keeps links, but an absolute or
    escaping link is not portable to the extraction directory. Internal relative tar links
    remain supported for normal Java layouts. Hard links can alias a file outside the source
    just as surely as a symlink, so they are rejected too. FIFOs, devices and sockets are never
    valid Java payload and must be rejected instead of being archived or opened.
    """
    folder = os.path.normpath(os.fspath(folder))
    try:
        source_info = os.lstat(folder)
    except FileNotFoundError as error:
        raise ValueError(f"Java source is not a folder: {folder}") from error
    if not stat.S_ISDIR(source_info.st_mode):
        raise ValueError(f"Java source must be a real folder, not a link: {folder}")
    root = os.path.realpath(folder)
    for directory, dirs, files in os.walk(folder, followlinks=False):
        for name in dirs + files:
            path = os.path.join(directory, name)
            info = os.lstat(path)
            if stat.S_ISLNK(info.st_mode):
                if extension == "zip":
                    raise ValueError(f"Symbolic links are not supported in ZIP archives: {path}")
                if os.path.isabs(os.readlink(path)):
                    raise ValueError(f"Absolute symbolic links are not supported: {path}")
                target = os.path.realpath(path)
                try:
                    inside = os.path.commonpath([root, target]) == root
                except ValueError:
                    inside = False
                if not inside:
                    raise ValueError(f"Symbolic link points outside the Java folder: {path} -> {target}")
            elif stat.S_ISREG(info.st_mode) and info.st_nlink > 1:
                raise ValueError(f"Hard-linked files are not supported in Java archives: {path}")
            elif not (stat.S_ISDIR(info.st_mode) or stat.S_ISREG(info.st_mode)):
                raise ValueError(f"Special files are not supported in Java archives: {path}")


def make_archive(folder, path, extension):
    """Pack the folder under a single `jre/` directory. Unchanged files give identical archives."""
    if extension not in ("zip", "tar.gz"):
        raise ValueError(f"Unsupported archive extension: {extension}")
    validate_archive_destination(path)
    folder_real = os.path.realpath(folder)
    path_real = os.path.realpath(path)
    try:
        output_inside_source = os.path.commonpath([folder_real, path_real]) == folder_real
    except ValueError:
        output_inside_source = False
    if output_inside_source:
        raise ValueError("The archive output must be outside the Java source folder")
    validate_source_tree(folder, extension)
    if extension == "zip":
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            for root, dirs, files in os.walk(folder):
                dirs.sort()
                relative = os.path.relpath(root, folder)
                if relative != ".":
                    # Keep empty directories too, with fixed metadata rather than the source mtime.
                    info = zipfile.ZipInfo(
                        "jre/" + relative.replace(os.sep, "/") + "/",
                        date_time=(1980, 1, 1, 0, 0, 0),
                    )
                    info.create_system = 3
                    info.compress_type = zipfile.ZIP_STORED
                    info.external_attr = ((stat.S_IFDIR | 0o755) << 16) | 0x10
                    archive.writestr(info, b"")
                for name in sorted(files):
                    source = os.path.join(root, name)
                    arcname = "jre/" + os.path.relpath(source, folder).replace(os.sep, "/")
                    info = zipfile.ZipInfo(arcname, date_time=(1980, 1, 1, 0, 0, 0))
                    info.create_system = 3
                    info.compress_type = zipfile.ZIP_DEFLATED
                    # Keep the regular-file type and ordinary permission bits only. In
                    # particular, never publish setuid/setgid bits from a working folder.
                    source_mode = os.lstat(source).st_mode
                    info.external_attr = ((stat.S_IFREG | (source_mode & 0o777)) << 16)
                    # Stream the file instead of loading a runtime into memory. Fixed ZipInfo
                    # metadata makes mtime-only changes invisible in the resulting archive.
                    with open(source, "rb") as input_file, archive.open(info, "w") as output_file:
                        shutil.copyfileobj(input_file, output_file, 1024 * 1024)
        return

    def fix_mode(info):
        # A Java copied through Windows loses the executable bits.
        parts = info.name.split("/")
        info.mode = stat.S_IMODE(info.mode) & 0o777
        if info.isfile() and ("bin" in parts or parts[-1] == "jspawnhelper"):
            info.mode |= 0o755
        info.uid = info.gid = 0
        info.uname = info.gname = ""
        info.mtime = 0
        info.pax_headers = {}
        return info

    with open(path, "wb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w") as archive:
            archive.add(folder, "jre", filter=fix_mode)


def publish_folder(folder, output, platform=None):
    if not os.path.isdir(folder):
        sys.exit(f"No such folder: {folder}")
    # Validate before reading release metadata as well: a release symlink must never be used
    # to read a file outside the selected Java folder.
    try:
        validate_source_tree(folder, "tar.gz")
    except ValueError as error:
        sys.exit(str(error))
    source_real = os.path.realpath(folder)
    output_real = os.path.realpath(output)
    try:
        output_inside_source = os.path.commonpath([source_real, output_real]) == source_real
    except ValueError:
        output_inside_source = False
    if output_inside_source:
        sys.exit("the output folder must be outside the Java folder")
    home, properties = read_release_file(folder)
    version = properties.get("JAVA_VERSION", "")
    if not valid_java_version(version):
        sys.exit(f"Java {FEATURE} with a safe version is required, this folder has '{version}'")
    platform = platform or folder_platform(properties)
    java = "javaw.exe" if platform.startswith("windows") else "java"
    if not os.path.isfile(os.path.join(home, "bin", java)):
        sys.exit(f"bin/{java} is missing for {platform}")
    if "javafx.controls" not in properties.get("MODULES", "").split():
        print("WARNING: JavaFX is not listed in this Java, the launcher needs a build with JavaFX")

    os.makedirs(output, exist_ok=True)
    extension = PLATFORMS[platform]
    print(f"Packing {folder} for {platform}, this takes a while")
    fd, temporary = temporary_output(os.path.join(output, f"{platform}.{extension}"))
    try:
        try:
            os.close(fd)
        except BaseException:
            close_fd(fd)
            raise
        make_archive(folder, temporary, extension)

        digest = hashlib.sha256()
        with open(temporary, "rb") as file:
            while chunk := file.read(1024 * 1024):
                digest.update(chunk)
        sha256, size = digest.hexdigest(), os.path.getsize(temporary)
        # The complete checksum in the name keeps players on the old manifest from getting a
        # different file. Keep '+' out of URLs, as in the downloaded-asset publisher above.
        # Do not shorten this digest: two archives with the same short prefix would otherwise
        # share a filename while their manifests and contents disagree.
        filename_version = version.replace("+", "_")
        filename = f"jre-{filename_version}-{platform}-{sha256}.{extension}"
        os.replace(temporary, os.path.join(output, filename))
    except ValueError as error:
        remove_if_exists(temporary)
        sys.exit(str(error))
    except BaseException:
        remove_if_exists(temporary)
        raise

    manifest = {"version": version, "filename": filename, "size": size, "sha256": sha256}
    write_atomically(os.path.join(output, f"{platform}.json"), json.dumps(manifest, indent=2).encode())
    print(f"Published {platform}: {filename}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("output", help="folder served to the prestarter, e.g. updates/java27")
    parser.add_argument("--from-folder", help="publish this unpacked Java instead of downloading")
    parser.add_argument("--version", help="BellSoft release tag, e.g. 27.0.1.1+5 (default: newest 27)")
    parser.add_argument("--platform", action="append", choices=PLATFORMS, help="default: all")
    args = parser.parse_args()

    if args.from_folder:
        if args.version or len(args.platform or []) > 1:
            parser.error("--from-folder publishes one Java: no --version, at most one --platform")
        output, source = os.path.realpath(args.output), os.path.realpath(args.from_folder)
        try:
            output_inside_source = os.path.commonpath([output, source]) == source
        except ValueError:
            # Different Windows drives have no common path and cannot contain one another.
            output_inside_source = False
        if output_inside_source:
            parser.error("the output folder must be outside the Java folder")
        publish_folder(args.from_folder, args.output, (args.platform or [None])[0])
        return

    release = find_release(args.version)
    os.makedirs(args.output, exist_ok=True)
    platforms = list(args.platform or PLATFORMS)
    # Validate the complete selection before the first download: a missing later asset must
    # not leave a partially refreshed set of platforms behind.
    for platform in platforms:
        release_asset(release, platform)
    for platform in platforms:
        publish(release, platform, args.output)


if __name__ == "__main__":
    main()
