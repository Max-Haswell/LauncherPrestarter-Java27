#!/usr/bin/env python3
"""Sign the Java manifests (<platform>.json) so that the prestarter trusts only your files.

  pip install cryptography
  python sign-java.py keygen prestarter-signing.key       # once, prints the public key
  python sign-java.py sign prestarter-signing.key updates/java27

Keep the private key outside of `updates`: LaunchServer publishes everything there.
"""
import argparse
import os
import pathlib
import stat
import sys
import tempfile


MAX_MANIFEST_BYTES = 64 * 1024
MAX_PRIVATE_KEY_BYTES = 64 * 1024
MAX_SIGNATURE_BYTES = 4096


def crypto():
    try:
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    except ImportError:
        sys.exit("Install the library first: pip install cryptography")
    return serialization, Ed25519PrivateKey


def public_hex(key):
    serialization, _ = crypto()
    return key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    ).hex()


def close_fd(fd):
    """Best-effort close while handling another exception."""
    try:
        os.close(fd)
    except OSError:
        pass


def read_bounded(path, limit, description):
    """Read a small control file without allowing an unbounded allocation."""
    with path.open("rb") as file:
        data = file.read(limit + 1)
    if len(data) > limit:
        raise OSError(f"{description} is larger than {limit} bytes: {path}")
    return data


def require_unlinked_regular(path, description):
    """Require a regular file with no other hard link to the same inode."""
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink > 1:
        raise OSError(f"{description} must be a regular file without hard links: {path}")


def stage_output(path, data):
    """Write a complete output beside path, without replacing path yet."""
    path = pathlib.Path(path)
    fd, temporary = tempfile.mkstemp(
        prefix=f".{path.name}.", suffix=".tmp", dir=path.parent
    )
    try:
        try:
            # Signatures are published files, not private keys. Set the mode while fd is open.
            if hasattr(os, "fchmod"):
                os.fchmod(fd, 0o644)
            else:
                os.chmod(temporary, 0o644)
            file = os.fdopen(fd, "wb")
        except BaseException:
            close_fd(fd)
            raise
        with file:
            file.write(data)
    except BaseException:
        try:
            os.remove(temporary)
        except FileNotFoundError:
            pass
        raise
    return temporary


def write_atomically(path, data):
    """Replace path without following a pre-existing symbolic link."""
    temporary = stage_output(path, data)
    try:
        os.replace(temporary, path)
    except BaseException:
        try:
            os.remove(temporary)
        except FileNotFoundError:
            pass
        raise


def signature_state(path):
    """Remember a directory entry so a multi-file signing failure can be undone."""
    path = pathlib.Path(path)
    try:
        info = path.lstat()
    except FileNotFoundError:
        return ("absent", None, None)
    if stat.S_ISLNK(info.st_mode):
        return ("symlink", os.readlink(path), None)
    if not stat.S_ISREG(info.st_mode):
        raise OSError(f"Refusing to replace a non-file signature path: {path}")
    with path.open("rb") as file:
        contents = file.read(MAX_SIGNATURE_BYTES + 1)
    if len(contents) > MAX_SIGNATURE_BYTES:
        raise OSError(f"Refusing to read an oversized signature file: {path}")
    return ("file", contents, stat.S_IMODE(info.st_mode))


def restore_signature(path, state):
    """Best-effort restoration of one signature after a later replace failed."""
    kind, contents, mode = state
    if kind == "absent":
        try:
            os.remove(path)
        except FileNotFoundError:
            pass
        return
    if kind == "symlink":
        # Do not follow a link while restoring it. The old target is restored as a link itself.
        try:
            os.remove(path)
        except FileNotFoundError:
            pass
        os.symlink(contents, path)
        return
    write_atomically(path, contents)
    if mode is not None:
        os.chmod(path, mode)


def keygen(path):
    if path.is_symlink() or path.exists():
        sys.exit(f"{path} already exists, not overwriting it")
    serialization, Ed25519PrivateKey = crypto()
    key = Ed25519PrivateKey.generate()
    # Create the private key with its final permissions. Opening first and chmodding later
    # leaves a briefly readable (or permanently readable after a chmod failure) key.
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    fd = os.open(path, flags, 0o600)
    try:
        try:
            file = os.fdopen(fd, "wb")
        except BaseException:
            close_fd(fd)
            raise
        with file:
            file.write(key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            ))
    except BaseException:
        # O_EXCL guarantees that this is a newly created path, never a previous key.
        try:
            os.remove(path)
        except OSError:
            pass
        raise
    print(f"Private key saved to {path}. Never share it.")
    print(f"Public key: {public_hex(key)}")


def key_is_inside_folder(key_path, folder):
    """Check both the path spelling and its resolved target, including symlinks."""
    lexical_folder = pathlib.Path(os.path.abspath(folder))
    resolved_folder = folder.resolve()
    lexical_key = pathlib.Path(os.path.abspath(key_path))
    resolved_key = key_path.resolve()
    return any(
        key == folder_path or folder_path in key.parents
        for folder_path in (lexical_folder, resolved_folder)
        for key in (lexical_key, resolved_key)
    )


def sign(key_path, folder):
    if key_is_inside_folder(key_path, folder):
        sys.exit("The private key is inside the published folder. Move it away first")
    try:
        require_unlinked_regular(key_path, "Private key")
    except OSError as error:
        sys.exit(str(error))
    manifests = sorted(folder.glob("*.json"))
    if not manifests:
        sys.exit(f"No manifests (*.json) in {folder}")
    # A manifest link could read a private key or another file outside the published folder.
    # Read and validate every input before writing any signature, so a bad later input cannot
    # leave a partially refreshed set of signatures. Directories and special files are not
    # manifests either; reading them could fail only after earlier signatures were written.
    sources = []
    for manifest in manifests:
        if manifest.is_symlink() or not manifest.is_file():
            sys.exit(f"Refusing to sign a manifest that is not a regular file: {manifest}")
        try:
            require_unlinked_regular(manifest, "Manifest")
            sources.append((manifest, read_bounded(manifest, MAX_MANIFEST_BYTES, "Manifest")))
        except OSError as error:
            sys.exit(f"Cannot read manifest {manifest}: {error}")
    # Check and remember every destination before the first write. A directory, an unreadable
    # file, or a special file at a later `.sig` path must not leave earlier signatures changed.
    destinations = []
    for manifest in manifests:
        destination = pathlib.Path(f"{manifest}.sig")
        try:
            old_state = signature_state(destination)
        except OSError as error:
            sys.exit(str(error))
        destinations.append((manifest, destination, old_state))
    serialization, _ = crypto()
    key = serialization.load_pem_private_key(
        read_bounded(key_path, MAX_PRIVATE_KEY_BYTES, "Private key"),
        password=None,
    )
    # Finish all signing and staging before the first replacement as well: a key, read, or
    # disk failure must not leave a mixture of old and new signatures.
    signed = [(manifest, key.sign(data).hex().encode("ascii")) for manifest, data in sources]
    staged = []
    try:
        for (manifest, signature), (_, destination, old_state) in zip(signed, destinations):
            staged.append((destination, old_state, stage_output(destination, signature)))
    except BaseException:
        for _, _, temporary in staged:
            try:
                os.remove(temporary)
            except FileNotFoundError:
                pass
        raise

    committed = []
    try:
        for item in staged:
            destination, _, temporary = item
            # os.replace replaces a stale `.sig` link itself instead of overwriting its target.
            os.replace(temporary, destination)
            committed.append(item)
    except BaseException as error:
        recovery_errors = []
        for destination, old_state, _ in reversed(committed):
            try:
                restore_signature(destination, old_state)
            except BaseException as recovery:
                recovery_errors.append(f"{destination}: {recovery}")
        for _, _, temporary in staged:
            try:
                os.remove(temporary)
            except FileNotFoundError:
                pass
        if recovery_errors:
            raise RuntimeError(
                f"{error}; could not restore earlier signatures: {'; '.join(recovery_errors)}"
            ) from error
        raise

    for manifest, _ in signed:
        print(f"Signed {manifest}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("keygen").add_argument("key", type=pathlib.Path)
    command = commands.add_parser("sign")
    command.add_argument("key", type=pathlib.Path)
    command.add_argument("folder", type=pathlib.Path)
    args = parser.parse_args()
    if args.command == "keygen":
        keygen(args.key)
    else:
        sign(args.key, args.folder)


if __name__ == "__main__":
    main()
