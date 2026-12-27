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
import sys
import tempfile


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


def write_atomically(path, data):
    """Replace path without following a pre-existing symbolic link."""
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
        os.replace(temporary, path)
    except BaseException:
        try:
            os.remove(temporary)
        except FileNotFoundError:
            pass
        raise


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
            sources.append((manifest, manifest.read_bytes()))
        except OSError as error:
            sys.exit(f"Cannot read manifest {manifest}: {error}")
    # Check every destination before the first write too. A directory or special file at a
    # later `.sig` path must not leave earlier signatures refreshed while this one fails.
    for manifest in manifests:
        destination = pathlib.Path(f"{manifest}.sig")
        if destination.exists() and not destination.is_file() and not destination.is_symlink():
            sys.exit(f"Refusing to replace a non-file signature path: {destination}")
    serialization, _ = crypto()
    key = serialization.load_pem_private_key(key_path.read_bytes(), password=None)
    # Finish all signing before the first write as well: a key failure must not leave a
    # mixture of old and new signatures.
    signed = [(manifest, key.sign(data).hex().encode("ascii")) for manifest, data in sources]
    for manifest, signature in signed:
        # write_atomically replaces a stale `.sig` link itself instead of overwriting its target.
        write_atomically(pathlib.Path(f"{manifest}.sig"), signature)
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
