"""The installed production dependency tree of the graph UI.

`prod_tree(ui_dir)` reads `package.json` and `node_modules` and returns the
tree in the shape `npm ls --omit=dev --all --json` printed:

    {"dependencies": {name: {"version": v, "dependencies": {...}}, ...}}

It needs no package manager, so the license scripts work on a tree that
`bun install` wrote. Packages that are declared but not installed (unmet
optional dependencies and peers) are left out.
"""
import json
import os

# npm lists installed peers under the package that asks for them.
FIELDS = ("dependencies", "optionalDependencies", "peerDependencies")


def _manifest(pkg_dir):
    try:
        with open(os.path.join(pkg_dir, "package.json"), encoding="utf-8") as fh:
            return json.load(fh)
    except (OSError, ValueError):
        return None


def _resolve(ui_dir, from_dir, name):
    """Node resolution: the nearest node_modules/<name> at or above from_dir."""
    top = os.path.abspath(ui_dir)
    current = os.path.abspath(from_dir)
    while True:
        candidate = os.path.join(current, "node_modules", *name.split("/"))
        if os.path.isfile(os.path.join(candidate, "package.json")):
            return candidate
        if current == top:
            return None
        current = os.path.dirname(current)


def _children(ui_dir, pkg_dir, meta, done, active):
    out = {}
    for field in FIELDS:
        for name in meta.get(field) or {}:
            if name in out:
                continue
            child_dir = _resolve(ui_dir, pkg_dir, name)
            if child_dir is None:
                continue
            node = _node(ui_dir, child_dir, done, active)
            if node is not None:
                out[name] = node
    return out


def _node(ui_dir, pkg_dir, done, active):
    real = os.path.realpath(pkg_dir)
    if real in done:
        return done[real]
    meta = _manifest(pkg_dir)
    if meta is None or not meta.get("version"):
        return None
    if real in active:
        # A dependency cycle: the package is already being expanded above.
        return {"version": meta["version"]}
    active.add(real)
    node = {"version": meta["version"],
            "dependencies": _children(ui_dir, pkg_dir, meta, done, active)}
    active.discard(real)
    done[real] = node
    return node


def prod_tree(ui_dir):
    meta = _manifest(ui_dir)
    if meta is None:
        return {}
    # devDependencies are build tooling and are left out, as --omit=dev did.
    root = {field: meta.get(field) for field in FIELDS[:2]}
    return {"dependencies": _children(ui_dir, ui_dir, root, {}, set())}
