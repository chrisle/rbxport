"""Check the packaged app's Intel code against local macOS 10.13 SDK v2 text stubs."""

import argparse
from collections import Counter
from functools import lru_cache
from pathlib import Path
import plistlib
import re
import subprocess
import tempfile

import yaml


def inspect_app(app):
    contents = app / "Contents"
    with (contents / "Info.plist").open("rb") as file:
        info = plistlib.load(file)
    binary = contents / "MacOS" / info["CFBundleExecutable"]

    with tempfile.TemporaryDirectory() as directory:
        thin = Path(directory) / "x86_64"
        subprocess.check_call(["xcrun", "lipo", binary, "-thin", "x86_64", "-output", thin])
        return inspect_intel(info, thin)


def inspect_intel(info, binary):
    def run(*args):
        return subprocess.check_output(["xcrun", *args, binary], text=True)

    if info["LSMinimumSystemVersion"] != "10.13.6" or not re.search(
        r"^\s*(?:version|minos) 10\.13\.6$", run("vtool", "-show-build"), re.M
    ):
        raise SystemExit("Expected 10.13.6 in both Info.plist and Mach-O")

    paths = re.findall(r"^\s+(/.*)$", run("dyld_info", "-linked_dylibs"), re.M)
    libraries = {Path(path).name.split(".")[0]: path for path in paths}
    imports = re.findall(
        r"^\s+(\S+)\s+\(from ([^)]+)\)", run("dyld_info", "-imports"), re.M
    )
    # Fail closed if a change to dyld_info's output hides any symbols.
    if not imports or Counter(s for s, _ in imports) != Counter(run("nm", "-uj").splitlines()):
        raise SystemExit("Could not account for every undefined symbol")
    if len(libraries) != len(paths):
        raise SystemExit("Ambiguous library names")
    return libraries, imports


def audit(app, sdk):
    libraries, imports = inspect_app(app)

    @lru_cache(maxsize=None)
    def stub(path):
        file = sdk / (path.lstrip("/").removesuffix(".dylib") + ".tbd")
        text = file.read_text()
        if not text.startswith("--- !tapi-tbd-v2"):
            raise SystemExit(f"Expected a 10.13 SDK v2 stub at {file}")
        doc = yaml.safe_load(text.split("\n", 1)[1])
        if "x86_64" not in doc["archs"]:
            raise SystemExit(f"No x86_64 slice in {file}")
        symbols, reexports = set(), set()
        for group in doc.get("exports", []):
            if "x86_64" not in group["archs"]:
                continue
            reexports.update(group.get("re-exports", []))
            for key in ("symbols", "weak-def-symbols", "thread-local-symbols"):
                symbols.update(group.get(key, []))
            for name in group.get("objc-classes", []):
                symbols.update(("_OBJC_CLASS_$" + name, "_OBJC_METACLASS_$" + name))
            symbols.update("_OBJC_IVAR_$" + name for name in group.get("objc-ivars", []))
        return symbols, reexports

    def exports(path):
        symbols, seen, pending = set(), set(), {path}
        while pending:
            current = pending.pop()
            seen.add(current)
            names, others = stub(current)
            symbols.update(names)
            pending.update(others - seen)
        return symbols

    available = {name: exports(path) for name, path in libraries.items()}
    missing = [f"{lib}: {sym}" for sym, lib in imports if sym not in available.get(lib, ())]
    print(f"{app}: x86_64 10.13.6, {len(imports)} imports, {len(missing)} unsupported")
    if missing:
        raise SystemExit("\n".join(missing))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path)
    parser.add_argument("sdk", type=Path, help="Path to MacOSX10.13.sdk")
    args = parser.parse_args()
    audit(args.app, args.sdk)
