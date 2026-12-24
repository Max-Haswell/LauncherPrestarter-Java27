#!/usr/bin/env python3
"""Sign the Java manifests (<platform>.json) so that the prestarter trusts only your files.

  pip install cryptography
  python sign-java.py keygen prestarter-signing.key       # once, prints the public key
  python sign-java.py sign prestarter-signing.key updates/java27

Keep the private key outside of `updates`: LaunchServer publishes everything there.
"""
import argparse
import pathlib
import sys

try:
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
except ImportError:
    sys.exit("Install the library first: pip install cryptography")


def public_hex(key):
    return key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    ).hex()


def keygen(path):
    if path.exists():
        sys.exit(f"{path} already exists, not overwriting it")
    key = Ed25519PrivateKey.generate()
    path.write_bytes(key.private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption(),
    ))
    path.chmod(0o600)
    print(f"Private key saved to {path}. Never share it.")
    print(f"Public key: {public_hex(key)}")


def sign(key_path, folder):
    if folder.resolve() in key_path.resolve().parents:
        sys.exit("The private key is inside the published folder. Move it away first")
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
