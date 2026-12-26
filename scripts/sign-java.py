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


def keygen(path):
    if path.is_symlink() or path.exists():
        sys.exit(f"{path} already exists, not overwriting it")
    serialization, Ed25519PrivateKey = crypto()
    key = Ed25519PrivateKey.generate()
    # Exclusive creation also rejects a dangling symlink instead of following it.
    with path.open("xb") as file:
        file.write(key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        ))
    path.chmod(0o600)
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
    serialization, _ = crypto()
    key = serialization.load_pem_private_key(key_path.read_bytes(), password=None)
    manifests = sorted(folder.glob("*.json"))
    if not manifests:
        sys.exit(f"No manifests (*.json) in {folder}")
    for manifest in manifests:
        signature = key.sign(manifest.read_bytes()).hex()
        pathlib.Path(f"{manifest}.sig").write_text(signature, encoding="ascii")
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
