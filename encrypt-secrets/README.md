# Encrypt Secrets

The Rust crate `encrypt-secrets` persists small credentials in an
application's state directory. It uses authenticated XChaCha20-Poly1305
encryption and a random 32-byte key. The library and CLI read the key from
`store.key` on demand. A new store creates the key on its first write. Reads
need the existing key and run without an unlock prompt.

Entries live in mode-`0600` files inside a mode-`0700` directory. The
directory and its files must belong to the runtime user. Any process that can
read both the key and the entries can recover their contents. Keep the key and
entries together in a protected backup, and restore both into the same state
directory. Replacing the application or its binary leaves that directory in
place.

## CLI

The npm and Python packages install the native command for ARM64 and x86-64
on macOS and Linux.

```sh
bunx --package @uniquedivine/encrypt-secrets encrypt-secrets list
npx --package @uniquedivine/encrypt-secrets encrypt-secrets list
uvx --from uniquedivine-encrypt-secrets encrypt-secrets list
```

The standalone command defaults to `$XDG_STATE_HOME/encrypt-secrets` or
`~/.local/state/encrypt-secrets`. If the previous standalone directory is
the only one present, the command keeps using it. Stop any processes using
the old command, then run `encrypt-secrets migrate-default` to move the
directory without decrypting its contents. If both directories exist,
select one with `--store`. Applications that pass `--store` keep their
existing directories.

## Releases

[GitHub Releases](https://github.com/Unique-Divine/jiyuu/releases?q=encrypt-secrets%2Fv)
also provides standalone executables. Choose a binary for your OS and CPU,
verify it against `SHA256SUMS`, and install it as `encrypt-secrets` on your PATH.

Tag the merged commit as `encrypt-secrets/vVERSION`, matching the crate
version. GitHub Actions builds and smoke-tests all four targets before
publishing the native binaries, npm tarballs, wheels, and checksums.

### Registry Setup

Use owner `Unique-Divine`, repository `jiyuu`, and workflow
`encrypt-secrets-release.yml` for both registries. Leave the environment blank.

- On [PyPI](https://pypi.org/manage/account/publishing/), add a pending trusted
  publisher for `uniquedivine-encrypt-secrets`. Then dispatch `publish-pypi`.
- For the first npm release, create a short-lived, stage-only token scoped to
  `@uniquedivine`. Add it to Jiyuu as the Actions secret
  `ENCRYPT_SECRETS_NPM_STAGE_TOKEN` and dispatch `stage-npm`. Approve the four
  platform packages in npm's Staged Packages tab, then approve the command
  package. Revoke the token and remove the Actions secret after approval.
  [npm staged publishing](https://docs.npmjs.com/staged-publishing/)
- Add a trusted publisher with direct publish permission to each of the five
  npm packages. Configure it when the next version is ready. npm expires an
  unvalidated configuration after two days. Use `publish-npm` for subsequent
  versions. [npm trusted publishing](https://docs.npmjs.com/trusted-publishers/)

### Publish or Retry

Dispatch the workflow against the existing release tag so it uses the
archives from that GitHub Release. For npm staging, the default stages all
five packages. On a partial failure, dispatch only the missing packages using
`npm_package`, keeping the command package last.

```sh
gh workflow run encrypt-secrets-release.yml --ref encrypt-secrets/v0.1.0 -f mode=stage-npm
gh workflow run encrypt-secrets-release.yml --ref encrypt-secrets/v0.1.0 -f mode=publish-pypi
gh workflow run encrypt-secrets-release.yml --ref encrypt-secrets/v0.1.0 -f mode=publish-npm
```

The npm publish step skips versions that match the release tarball and fails
if an existing version has different bytes. PyPI skips wheels already uploaded.
Keep the release assets for retries.

## Rust and Python

Rust callers create a `Store` for the application's directory and call
`Store::write` or `Store::read` with an entry name. `Store::read` returns a
buffer that clears its bytes when dropped. Applications choose their own store directory.

Use the same `encrypt-secrets` executable from Python or another runtime.
`put NAME` reads bytes from the caller's stdin pipe, and `get NAME` sends bytes
back through the caller's stdout pipe. `remove NAME` deletes only that
entry and succeeds if it is already absent. The application supplies the directory
with `--store` and passes credentials in the pipe. Keep the returned bytes out
of application logs and tool responses.

```python
from pathlib import Path
from subprocess import PIPE, run


def load_session(helper: Path, store: Path, profile: str) -> bytes:
    result = run(
        [str(helper), "--store", str(store), "get", profile],
        stdin=PIPE,
        stdout=PIPE,
        check=True,
    )
    return result.stdout
```

The implementation uses Unix filesystem permissions and file descriptors.
