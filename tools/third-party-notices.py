#!/usr/bin/env python
"""Write THIRD-PARTY-NOTICES.txt for OxidePanel's shipped programs, offline.

The packages are those the three shipped programs (op-app, op-helper,
oxide-redirect) link on x86_64-pc-windows-msvc: their normal dependencies,
followed transitively, from `cargo metadata --locked --offline`. Dev- and
build-dependencies are left out (build scripts and their tools are not in
the programs); proc-macro crates are kept, since the code they generate is.
OxidePanel's own workspace crates are left out (LICENSE covers them).

For each package: name, version, licence expression, repository, and the
text of every licence or notice file in its source folder in the local
cargo registry (LICENSE*, LICENCE*, COPYING*, NOTICE*, UNLICENSE*, any case,
not source code; every file of a LICENSES/licenses folder; the manifest's
`license-file`), searched four folders deep, leaving out test, example,
bench, fixture and hidden folders. Links are never read: a licence file or
folder that is a symbolic link or junction fails the run. Identical texts
are written once and referenced.

The Rust standard library (std, core, alloc and what they include) is in
every program but not in cargo's metadata: it gets one entry, with the
texts from the installed toolchain's share/doc/rust/licenses folder.

A package that ships no licence file gets, for each identifier in its
expression that has one, the standard text from tools/licence-texts/<SPDX
id>.txt (taken unmodified from crates in the registry: see
docs/INSTALLER.md), and its entry says so. "<copyright holders>" in such a
text is replaced by the package's authors, or, when it names none, by "the
authors of <name>" and its repository (or homepage) URL. A package with
neither a file nor a standard text for any of its licences still fails.

The output is deterministic: sorted, no timestamps, no local paths.

Read-only apart from the output file. Runs cargo with --offline: no network.

It ends by listing, and exits 1 on (writing no file, and removing an old
one), any package with no licence expression, with no licence text found,
with a licence identifier that is not on the permissive list below, with an
AND part none of whose licences has a text among its texts, or with a
licence file that is a link; and on missing Rust toolchain texts. Nothing is decided for such a package: a person
looks at it.

Usage (from anywhere):
  python tools/third-party-notices.py [--out PATH]
Default output: target/release/THIRD-PARTY-NOTICES.txt (beside the programs,
where tools/package.ps1 and installer/oxidepanel.iss take it from).
"""
import argparse
import hashlib
import json
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-msvc"
ROOTS = ("op-app", "op-helper", "oxide-redirect")
PROGRAMS = "oxidepanel.exe, oxidepanel-helper.exe and oxide-redirect.exe"

# Licences whose terms ask only for notices to be kept (no copyleft).
PERMISSIVE = {
    "0BSD", "Apache-2.0", "BSD-1-Clause", "BSD-2-Clause", "BSD-3-Clause",
    "BSL-1.0", "CC0-1.0", "ISC", "MIT", "MIT-0", "Unicode-3.0",
    "Unicode-DFS-2016", "Unlicense", "Zlib",
}
EXCEPTIONS = {"LLVM-exception"}  # after WITH: only widens the grant

NAME = re.compile(r"^(licen[cs]e|copying|notice|unlicense)", re.IGNORECASE)
FOLDER = re.compile(r"^licen[cs]es$", re.IGNORECASE)
# Source code named like a licence (license.rs) is not a licence text.
CODE = {".rs", ".toml", ".json", ".c", ".h", ".cc", ".cpp", ".py", ".js",
        ".ts", ".html", ".htm", ".css", ".yml", ".yaml", ".sh", ".ps1", ".bat",
        ".in", ".lock", ".svg", ".png"}
# Folders whose files are not part of the crate's own code.
SKIP = re.compile(r"^(\..*|target|tests?|testdata|test[-_]data|examples?|"
                  r"bench(es)?|fixtures?|fuzz)$", re.IGNORECASE)
DEPTH = 4
STANDARD = REPO / "tools" / "licence-texts"

# What a licence text says, to tell which licence it is (for AND checks).
FINGERPRINTS = [
    (r"apache license\s+version 2\.0", {"Apache-2.0"}),
    (r"permission is hereby granted, free of charge", {"MIT", "MIT-0"}),
    (r"unicode license v3", {"Unicode-3.0"}),
    (r"unicode, inc\. license agreement", {"Unicode-DFS-2016"}),
    (r"redistribution and use in source and binary forms",
     {"BSD-1-Clause", "BSD-2-Clause", "BSD-3-Clause"}),
    (r"provided ['\u2018]as-is['\u2019], without any express or implied", {"Zlib"}),
    (r"free and unencumbered software released into the public domain", {"Unlicense"}),
    (r"permission to use, copy, modify, and/or distribute this software for any\s+"
     r"purpose with or without fee", {"ISC", "0BSD"}),
    (r"boost software license", {"BSL-1.0"}),
    (r"creative commons legal code|\bcc0 1\.0", {"CC0-1.0"}),
]

# The standard library's holders, as the toolchain's COPYRIGHT-library.html
# names them (checked there on every run).
RUST_HOLDERS = "The Rust Project Developers (see https://thanks.rust-lang.org)"
RUST_TEXTS = ("Apache-2.0", "MIT", "Unicode-3.0")


def metadata():
    cmd = [
        "cargo", "metadata", "--format-version", "1", "--locked", "--offline",
        "--filter-platform", TARGET,
    ]
    r = subprocess.run(cmd, cwd=REPO, capture_output=True)
    if r.returncode != 0:
        sys.exit("cargo metadata failed:\n" + r.stderr.decode("utf-8", "replace"))
    return json.loads(r.stdout)


def linked(meta):
    """The third-party packages the shipped programs link, sorted."""
    pkgs = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    roots = [i for i, p in pkgs.items() if p["name"] in ROOTS and p["source"] is None]
    if len(roots) != len(ROOTS):
        sys.exit(f"expected the workspace packages {ROOTS}, found {len(roots)}")
    seen, todo = set(), list(roots)
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        for d in nodes[i]["deps"]:
            # kind None: a normal dependency ("dev" and "build" are not linked).
            if any(k["kind"] is None for k in d["dep_kinds"]):
                todo.append(d["pkg"])
    third = [pkgs[i] for i in seen if pkgs[i]["source"] is not None]
    return sorted(third, key=lambda p: (p["name"], p["version"]))


def licence_ids(expr):
    """The licence identifiers in an SPDX expression ('/' read as OR)."""
    parts = re.split(r"\s+OR\s+|\s+AND\s+|/|\(|\)", expr)
    ids = []
    for part in parts:
        part = part.strip()
        if not part:
            continue
        lic, _, exc = part.partition(" WITH ")
        ids.append(lic.strip())
        if exc.strip():
            ids.append(exc.strip())
    return ids


def and_parts(expr):
    """The top-level AND parts of an expression, each as its set of licence
    identifiers ('/' read as OR); one part when there is no AND."""
    expr = expr.replace("/", " OR ")
    parts, depth, cur = [], 0, ""
    for tok in re.split(r"(\(|\)|\s+AND\s+)", expr):
        if tok == "(":
            depth += 1
        elif tok == ")":
            depth -= 1
        if re.fullmatch(r"\s+AND\s+", tok or "") and depth == 0:
            parts.append(cur)
            cur = ""
        else:
            cur += tok or ""
    parts.append(cur)
    return [{i for i in licence_ids(p) if i not in EXCEPTIONS} for p in parts if p.strip()]


def recognised(text):
    """The licence identifiers a text reads as."""
    low = " ".join(text.lower().split())
    found = set()
    for pattern, ids in FINGERPRINTS:
        if re.search(pattern, low):
            found |= ids
    return found


def is_link(f):
    return f.is_symlink() or f.is_junction()


def normalise(raw):
    text = raw.decode("utf-8", "replace")
    text = text.lstrip("\ufeff").replace("\r\n", "\n").replace("\r", "\n")
    return "\n".join(line.rstrip() for line in text.split("\n")).strip("\n")


HOLDERS = "<copyright holders>"


def standard_texts(ids, pkg):
    """For a package that ships none: tools/licence-texts/<id>.txt, if there,
    with the copyright holders taken from the package's own metadata."""
    url = pkg.get("repository") or pkg.get("homepage")
    holders = ", ".join(pkg.get("authors") or []) or (
        f"the authors of {pkg['name']}" + (f", {url}" if url else ""))
    out = []
    for i in sorted(set(ids)):
        f = STANDARD / f"{i}.txt"
        if f.is_file() and not is_link(f):
            text = normalise(f.read_bytes())
            filled = HOLDERS in text
            text = text.replace(HOLDERS, holders)
            if text:
                out.append((i, f"standard {i} text", text, filled))
    return out


def licence_files(pkg):
    """(name shown, normalised text) for each licence file, sorted, and the
    licence files or folders that are links (never read)."""
    root = Path(pkg["manifest_path"]).parent
    found, links = {}, []

    def visit(folder, depth, licence_folder):
        for f in folder.iterdir():
            rel = f.relative_to(root).as_posix()
            if is_link(f):
                if licence_folder or NAME.match(f.name) or FOLDER.match(f.name):
                    links.append(rel)
                continue
            if f.is_dir():
                if depth < DEPTH and not SKIP.match(f.name):
                    visit(f, depth + 1, bool(FOLDER.match(f.name)))
            elif f.is_file() and f.suffix.lower() not in CODE and (
                    licence_folder or NAME.match(f.name)):
                found[rel] = f

    visit(root, 1, False)
    if pkg.get("license_file"):
        f = root / pkg["license_file"]
        if is_link(f):
            links.append(pkg["license_file"])
        else:
            f = f.resolve()
            if f.is_file() and f.is_relative_to(root.resolve()):
                found.setdefault(f.relative_to(root.resolve()).as_posix(), f)
    out = []
    for shown in sorted(found, key=str.lower):
        text = normalise(found[shown].read_bytes())
        if text:
            out.append((shown, text))
    return out, sorted(links)


def rust_std():
    """The standard library's entry: version, texts (None if the toolchain's
    licence files are not all there)."""
    def run(*args):
        r = subprocess.run(["rustc", *args], cwd=REPO, capture_output=True, text=True)
        if r.returncode != 0:
            sys.exit(f"rustc {' '.join(args)} failed:\n{r.stderr}")
        return r.stdout.strip()

    version = run("-V").split()[1]
    doc = Path(run("--print", "sysroot")) / "share" / "doc" / "rust"
    copyright_file = doc / "COPYRIGHT-library.html"
    if (not copyright_file.is_file() or is_link(copyright_file)
            or RUST_HOLDERS not in copyright_file.read_text("utf-8", "replace")):
        return version, None
    out = []
    for i in RUST_TEXTS:
        f = doc / "licenses" / f"{i}.txt"
        if not f.is_file() or is_link(f):
            return version, None
        text = normalise(f.read_bytes()).replace("<year> <copyright holders>", RUST_HOLDERS)
        out.append((f"Rust toolchain {i} text", text))
    return version, out


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--out", type=Path,
                    default=REPO / "target" / "release" / "THIRD-PARTY-NOTICES.txt")
    args = ap.parse_args()

    pkgs = linked(metadata())
    no_expr, no_file, not_permissive, and_missing, linked_files = [], [], [], [], []
    ids_count = Counter()
    texts = {}      # hash -> (number, text)
    users = Counter()
    entries = []

    def refs_for(files):
        refs = []
        for shown, text in files:
            h = hashlib.sha256(text.encode("utf-8")).hexdigest()
            if h not in texts:
                texts[h] = (len(texts) + 1, text)
            users[h] += 1
            refs.append(f"[{texts[h][0]}] {shown}")
        return refs

    rust_version, rust_files = rust_std()
    if rust_files is None:
        no_file.append("the Rust standard library: the toolchain's share/doc/rust "
                       "licence files or COPYRIGHT-library.html are missing")
    else:
        entries.append((
            f"Rust standard library {rust_version}",
            "MIT OR Apache-2.0",
            "https://github.com/rust-lang/rust",
            refs_for(rust_files),
            "std, core, alloc and the code they include, built into every program "
            "by the Rust toolchain. Copyright: " + RUST_HOLDERS + ". Its Unicode "
            "tables (library/core/src/unicode) are under Unicode-3.0. The texts are "
            "the toolchain's own (share/doc/rust/licenses); its COPYRIGHT-library.html "
            "lists every notice.",
        ))
    for p in pkgs:
        label = f"{p['name']} {p['version']}"
        expr = (p.get("license") or "").strip()
        if not expr:
            no_expr.append(label)
        ids = licence_ids(expr) if expr else []
        for i in ids:
            if i not in EXCEPTIONS:
                ids_count[i] += 1
        odd = [i for i in ids if i not in PERMISSIVE and i not in EXCEPTIONS]
        if odd:
            not_permissive.append(f"{label}: {expr}")
        files, links = licence_files(p)
        if links:
            linked_files.append(f"{label}: {', '.join(links)}")
        note = None
        if not files:
            std = standard_texts([i for i in ids if i not in EXCEPTIONS], p)
            files = [(shown, text) for _, shown, text, _ in std]
            given = [i for i, _, _, _ in std]
            filled = [i for i, _, _, f in std if f]
            left = sorted({i for i in ids if i not in EXCEPTIONS} - set(given))
            if len(given) == 1:
                what = "the standard text of its declared licence is"
            elif left:
                what = f"the standard texts of {len(given)} of its declared licences are"
            else:
                what = "the standard texts of its declared licences are"
            note = (f"The package contains no licence file, so {what} reproduced: "
                    f"{', '.join(given)}."
                    + (f" Also declared, not reproduced: {', '.join(left)}." if left else "")
                    + (f" The copyright line of the {' and '.join(filled)} text was "
                       "filled in from the package's metadata (its authors, or its "
                       "name and address when it names none)." if filled else ""))
        if not files:
            no_file.append(f"{label}: {expr or '(no expression)'}")
        elif expr and " AND " in f" {expr.replace('(', ' ').replace(')', ' ')} ":
            # Every AND part needs a text of one of its licences.
            have = set().union(*(recognised(t) for _, t in files))
            missing = [" OR ".join(sorted(part)) for part in and_parts(expr)
                       if not part & have]
            if missing:
                and_missing.append(f"{label}: {expr}: no text for {'; '.join(missing)}")
        refs = refs_for(files)
        entries.append((label, expr, p.get("repository") or p.get("homepage"), refs, note))

    rule = "=" * 72
    lines = [
        "OxidePanel: third-party notices",
        rule,
        "",
        f"OxidePanel's programs ({PROGRAMS}) include code from the",
        f"Rust standard library and the {len(pkgs)} packages listed below, each under",
        "the licence named beside it.",
        "OxidePanel itself is under the MIT licence (LICENSE.txt).",
        "",
        "For each package: its version, its licence as published, its repository,",
        "and the licence and notice texts shipped with its source, by number. The",
        "texts follow the list; a text shared by several packages is written once.",
        "",
        rule,
        "Packages",
        rule,
    ]
    for label, expr, repo, refs, note in entries:
        lines += [
            "",
            label,
            f"  Licence:    {expr or '(none given)'}",
            f"  Repository: {repo or '(none given)'}",
        ]
        if note is not None and refs:
            lines.append(f"  Note:       {note}")
        lines.append(f"  Texts:      {', '.join(refs) if refs else '(none found)'}")
    for h, (n, text) in sorted(texts.items(), key=lambda kv: kv[1][0]):
        shared = f" (shared by {users[h]} packages)" if users[h] > 1 else ""
        lines += ["", "", rule, f"[{n}]{shared}", rule, "", text]
    # CRLF throughout, texts included (they were read with LF only).
    body = ("\n".join(lines) + "\n").replace("\n", "\r\n")

    print(f"{len(pkgs)} packages, {len(texts)} distinct texts, "
          f"{len(body.encode('utf-8')):,} bytes")
    print("Licence identifiers (packages naming each, any alternative):")
    for i, c in sorted(ids_count.items(), key=lambda kv: (-kv[1], kv[0])):
        print(f"  {c:4}  {i}")
    failed = False
    for title, items in (
        ("No licence expression", no_expr),
        ("No licence file found", no_file),
        ("Licence not on the permissive list", not_permissive),
        ("AND part with no text of its licence", and_missing),
        ("Licence file or folder that is a link (not read)", linked_files),
    ):
        print(f"{title}: {len(items)}")
        for it in items:
            print(f"  {it}")
        failed |= bool(items)
    if no_file:
        print(f"  (a standard text can be added as {STANDARD.relative_to(REPO).as_posix()}/<SPDX id>.txt)")
    if failed:
        # No file rather than an incomplete one: nothing can ship it.
        args.out.unlink(missing_ok=True)
        print("FAILED: each package above needs a person's decision.", file=sys.stderr)
        return 1
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_bytes(body.encode("utf-8"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
