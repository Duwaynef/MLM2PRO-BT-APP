#!/usr/bin/env python3
"""Generate the THIRD_PARTY_LICENSES file: the licences of the open-source
crates this app ships with, for the Linux, Windows and macOS builds.

No `cargo-about` and nothing installed: the script uses what the toolchain
already provides —

* `cargo metadata --locked` for the package list, the licence each crate
  declares in its Cargo.toml, and the authors and repository,
* `cargo tree --locked --target <triple> -e normal` for the crates that
  actually ship on each target (the union over the build targets),
* the licence files in the local cargo registry sources
  (`~/.cargo/registry/src/*/name-version/`, one level of subfolders — some
  packages keep them in e.g. `fonts/`) for the licence texts.

A crate whose package contains no licence file is listed with its declared
SPDX licences, authors and repository, and refers to the shared section at
the end: the standard text of each declared licence, printed once, vendored
in `.github/scripts/licenses/`. Nothing is invented here — no copyright line
is ever made up, and a licence text that is not vendored fails the run.

Usage:  generate-third-party-licenses.py [OUTPUT]   (default: THIRD_PARTY_LICENSES)
Run it from the project root; it needs the registry sources populated, which
`cargo build`/`cargo test` do.
"""

import json
import pathlib
import re
import subprocess
import sys

# The build targets the releases ship. macOS ships two architectures; the
# crate set is the same for both, and listing it twice would only duplicate.
TARGETS = [
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
]

# Where the standard texts of the SPDX licences live, one file per licence
# id, as vendored from the SPDX licence list.
LICENCE_DIR = pathlib.Path(__file__).parent / "licenses"

# Licence-file names, in the order they are preferred when a package has
# several. A package may legitimately carry more than one (a dual licence);
# every file that matches is included under its own name. Font packages name
# theirs OFL.txt / UFL.txt / *-mit-license.txt, so the match is on the name
# containing one of these words, not on the name starting with "license".
LICENSE_NAME = re.compile(
    r"(license|licence|copying|unlicense|ofl|ufl)", re.IGNORECASE
)
COPYRIGHT_LINE = re.compile(r"copyright\s*(\(c\)|©|\(C\)|\d{4})", re.IGNORECASE)


def run(args):
    """Run a command, returning its stdout; fail loudly with stderr."""
    # The encoding is explicit: on Windows the locale default (cp1252)
    # cannot decode cargo's UTF-8 output — a crate description carrying
    # "Á" killed the reader thread and left stdout None — and cargo writes
    # UTF-8 to a pipe on every platform.
    proc = subprocess.run(
        args, capture_output=True, text=True, encoding="utf-8"
    )
    if proc.returncode != 0:
        sys.stderr.write(f"{' '.join(args)} failed:\n{proc.stderr}\n")
        sys.exit(1)
    return proc.stdout


def registry_source_dirs():
    """Every cargo registry source directory, so crates are found however the
    index hash names the folder."""
    root = pathlib.Path.home() / ".cargo" / "registry" / "src"
    return [p for p in root.glob("*") if p.is_dir()] if root.is_dir() else []


def find_crate_dir(name, version, sources):
    """The extracted package directory for one crate version, if any."""
    wanted = f"{name}-{version}"
    for src in sources:
        candidate = src / wanted
        if candidate.is_dir():
            return candidate
    return None


def license_files(crate_dir):
    """The licence files a package ships, preferred names first: the package
    root and one level of subfolders (some keep them in e.g. `fonts/`)."""
    if crate_dir is None:
        return []
    found = []
    roots = [crate_dir] + [p for p in sorted(crate_dir.iterdir()) if p.is_dir()]
    for root in roots:
        for path in sorted(root.iterdir()):
            if path.is_file() and LICENSE_NAME.match(path.name):
                found.append(path)

    def rank(path):
        name = path.name.upper()
        if name in ("LICENSE", "LICENSE.TXT"):
            return 0
        if name.startswith("LICENSE"):
            return 1
        if name.startswith("COPYING") or name.startswith("UNLICENSE"):
            return 2
        return 3

    found.sort(key=rank)
    return found


def read_text(path):
    """The file as text, undecodable bytes replaced — a licence file is
    never skipped over one bad byte."""
    return path.read_text(encoding="utf-8", errors="replace")


def copyright_line(paths):
    """The first copyright line among the licence files, if any."""
    for path in paths:
        for line in read_text(path).splitlines():
            if COPYRIGHT_LINE.search(line) and len(line.strip()) > 3:
                return line.strip()
    return None


def spdx_atoms(expression):
    """The licence ids of an SPDX expression: everything that is not an
    operator or a parenthesis, in the order it appears."""
    if not expression:
        return []
    tokens = re.sub(r"[()]", " ", expression).split()
    atoms = []
    for token in tokens:
        if token.upper() in ("OR", "AND"):
            continue
        atom = token.strip("\"'")
        if atom and atom not in atoms:
            atoms.append(atom)
    return atoms


def shipped_crates():
    """The (name, version) pairs that ship on at least one target, plus the
    metadata lookup for each."""
    metadata = json.loads(
        run(["cargo", "metadata", "--locked", "--format-version", "1"])
    )
    packages = {}
    for package in metadata["packages"]:
        # The workspace's own crates are the app, not third-party code.
        if package.get("source") is None:
            continue
        packages[(package["name"], package["version"])] = package

    shipped = set()
    for target in TARGETS:
        tree = run(
            [
                "cargo", "tree", "--locked", "--target", target,
                "-e", "normal", "--prefix", "none",
            ]
        )
        for line in tree.splitlines():
            # "name v1.2.3", sometimes with the workspace path or feature
            # markers in trailing parentheses; the root is the app itself.
            match = re.match(r"^(\S+) v(\S+)", line)
            if not match:
                continue
            key = (match.group(1), match.group(2))
            if key in packages:
                shipped.add(key)
    return packages, shipped


def main():
    out = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "THIRD_PARTY_LICENSES")
    packages, shipped = shipped_crates()
    sources = registry_source_dirs()
    if not sources:
        sys.stderr.write("no cargo registry sources found — run cargo build first\n")
        sys.exit(1)

    lines = [
        "THIRD_PARTY_LICENSES",
        "====================",
        "",
        "Licences of the open-source crates this app ships with, for the Linux,",
        "Windows and macOS builds. Generated by",
        ".github/scripts/generate-third-party-licenses.py from `cargo metadata",
        "--locked`, the dependency graph of each target (`cargo tree`) and the",
        "licence files in the local cargo registry sources. A crate whose",
        "package contains no licence file is listed with its declared SPDX",
        "licences, authors and repository, and refers to the shared section at",
        "the end: the standard text of each declared licence, printed once.",
        "No licence text is invented here, and no copyright line is made up.",
        "The project's own terms are in LICENSE.txt; THIRD_PARTY_NOTICES.md",
        "and FFMPEG-LICENSE.txt are in this licenses folder too.",
        "",
    ]
    missing = 0
    used_atoms = []
    for name, version in sorted(shipped):
        package = packages.get((name, version), {})
        declared = package.get("license") or "not declared"
        crate_dir = find_crate_dir(name, version, sources)
        files = license_files(crate_dir)
        lines.append("-" * 79)
        lines.append(f"{name} v{version}")
        lines.append(f"License (as declared in Cargo.toml): {declared}")
        if files:
            copyright_text = copyright_line(files)
            lines.append(
                f"Copyright: {copyright_text}"
                if copyright_text
                else "Copyright: not stated in the package"
            )
            for path in files:
                lines.append("")
                lines.append(f"--- {path.name} ---")
                lines.append(read_text(path).rstrip())
            continue
        # No licence file in the package: the declared licences, the authors
        # and the repository, and the shared section for the texts.
        missing += 1
        authors = ", ".join(package.get("authors") or [])
        lines.append(f"Authors: {authors}" if authors else "Authors: not stated")
        repository = package.get("repository")
        lines.append(f"Repository: {repository}" if repository else "Repository: not stated")
        atoms = spdx_atoms(declared)
        if atoms:
            for atom in atoms:
                if atom not in used_atoms:
                    used_atoms.append(atom)
            lines.append(
                "No licence file found in the package sources; the standard "
                "text of the declared licence(s) is in the shared section: "
                + ", ".join(atoms)
                + "."
            )
        else:
            lines.append("No licence file found in the package sources.")
        if crate_dir is None:
            lines.append("(The package sources were not in the local registry.)")

    lines.append("")
    lines.append("=" * 79)
    lines.append("SHARED LICENCE TEXTS")
    lines.append("=" * 79)
    lines.append("")
    lines.append(
        "The standard text of every SPDX licence the crates above declare "
        "without a licence file in their package, once each."
    )
    lines.append("")
    for atom in used_atoms:
        vendored = LICENCE_DIR / f"{atom}.txt"
        if not vendored.is_file():
            sys.stderr.write(
                f"no vendored standard text for {atom} "
                f"(expected {vendored})\n"
            )
            sys.exit(1)
        lines.append("-" * 79)
        lines.append(atom)
        lines.append("-" * 79)
        lines.append("")
        lines.append(read_text(vendored).rstrip())
        lines.append("")
    out.write_text("\n".join(lines), encoding="utf-8")
    print(f"wrote {out} ({len(shipped)} crates, {missing} without a licence file)")


if __name__ == "__main__":
    main()
