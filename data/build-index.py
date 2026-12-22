#!/usr/bin/env python
"""Build data/settings-index.json from the pipe-separated sources in data/src/.

Read-only: it only parses the .psv files and *reads* the registry and files in
the Windows folders to fill `found_on_machine`. It never launches anything,
opens a window, or writes outside data/settings-index.json.

Usage (from the repo root):
  python data/build-index.py [--no-probe]  rebuild the JSON (probing this PC), then the Rust table
  python data/build-index.py --rust-only   rebuild only the Rust table from the existing JSON
  python data/build-index.py --check        fail if the checked-in Rust table is stale

The Rust table (crates/op-core/src/index/table.rs) is what OxidePanel embeds. It
carries the FNV-1a hash of the JSON (CR bytes removed, so line endings do not
matter); a test in op-core fails when the two disagree.
"""
import json
import os
import re
import sys
from collections import Counter, defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
SRC = HERE / "src"
OUT = HERE / "settings-index.json"
RUST_OUT = HERE.parent / "crates" / "op-core" / "src" / "index" / "table.rs"
CATEGORIES = {"network", "apps-startup", "power-system", "personal-devices", "other"}
KINDS = {"ms-settings", "control-panel", "cpl", "msc", "command"}
ADMIN = {"n": "none", "c": "for-changes", "r": "required", "?": "unknown", "": "unknown"}
WINDIR = Path(os.environ.get("SystemRoot", r"C:\Windows"))
SYS32 = WINDIR / "System32"
SETTINGS_DLL = WINDIR / "ImmersiveControlPanel" / "SystemSettings.dll"


def parse_builds(text):
    if not text:
        return None
    lo, _, hi = text.partition("-")
    return {"min": int(lo) if lo else None, "max": int(hi) if hi else None}


def keywords(text, title):
    seen, out = set(), []
    for k in [k.strip().lower() for k in text.split(";")]:
        if k and k not in seen:
            seen.add(k)
            out.append(k)
    return out


def read_rows(path, ncols):
    for n, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        cols = line.split("|")
        if len(cols) != ncols:
            sys.exit(f"{path.name}:{n}: expected {ncols} columns, got {len(cols)}")
        yield cols


def load_entries():
    entries = []
    for name, title, desc, kw, cat, admin, builds, group in read_rows(SRC / "ms-settings.psv", 8):
        entries.append({
            "id": f"ms.{name}", "title": title, "description": desc,
            "keywords": keywords(kw, title), "category": cat,
            "target": {"kind": "ms-settings", "value": f"ms-settings:{name}", "args": []},
            "admin": ADMIN[admin], "builds": parse_builds(builds), "group": group or None,
        })
    for (eid, title, desc, kw, cat, kind, value, args, admin, builds, group, guid) in read_rows(SRC / "classic.psv", 12):
        target = {"kind": kind, "value": value, "args": args.split("^") if args else []}
        if guid:
            target["guid"] = guid
        entries.append({
            "id": eid, "title": title, "description": desc,
            "keywords": keywords(kw, title), "category": cat, "target": target,
            "admin": ADMIN[admin], "builds": parse_builds(builds), "group": group or None,
        })
    return entries


# ---- read-only probes -------------------------------------------------------
def settings_uris():
    """Every ms-settings: page name present in SystemSettings.dll's string table."""
    names = set()
    if not SETTINGS_DLL.exists():
        return None
    data = SETTINGS_DLL.read_bytes()
    for m in re.finditer(rb"(?:m\x00s\x00-\x00s\x00e\x00t\x00t\x00i\x00n\x00g\x00s\x00:\x00)(?:[\x21-\x7e]\x00)+", data):
        names.add(m.group().decode("utf-16le")[len("ms-settings:"):])
    return names


def clsid_names():
    """Map System.ApplicationName -> CLSID for Control Panel items (HKCR\\CLSID)."""
    import winreg
    out = {}
    root = winreg.OpenKey(winreg.HKEY_CLASSES_ROOT, "CLSID")
    i = 0
    while True:
        try:
            sub = winreg.EnumKey(root, i)
        except OSError:
            break
        i += 1
        try:
            with winreg.OpenKey(root, sub) as k:
                v, _ = winreg.QueryValueEx(k, "System.ApplicationName")
                out[v] = sub
        except OSError:
            pass
    return out


def clsid_exists(guid):
    import winreg
    try:
        winreg.CloseKey(winreg.OpenKey(winreg.HKEY_CLASSES_ROOT, "CLSID\\" + guid))
        return True
    except OSError:
        return False


def protocol_registered(scheme):
    import winreg
    try:
        winreg.CloseKey(winreg.OpenKey(winreg.HKEY_CLASSES_ROOT, scheme))
        return True
    except OSError:
        return False


def exe_exists(name):
    return any((d / name).exists() for d in (SYS32, WINDIR, WINDIR / "SysWOW64"))


def probe(entries):
    uris = settings_uris()
    clsids = clsid_names()
    for e in entries:
        t = e["target"]
        kind, value = t["kind"], t["value"]
        found, how = None, "unverified"
        if kind == "ms-settings":
            if uris is not None:
                found = value[len("ms-settings:"):] in uris
                how = "SystemSettings.dll string table (static read; page not opened)"
        elif kind == "control-panel":
            if value in clsids:
                found, how = True, "HKCR\\CLSID System.ApplicationName match"
            elif t.get("guid") and clsid_exists(t["guid"]):
                found, how = True, "HKCR\\CLSID guid exists"
            elif "/page" in t["args"]:
                found, how = None, "unverified (sub-page of a registered item)"
                base = clsids.get(value)
                found = True if base else None
            else:
                found, how = False, "no CLSID registered with this canonical name"
        elif kind in ("cpl", "msc"):
            found = (SYS32 / value).exists()
            how = f"file exists in System32: {value}"
        elif kind == "command":
            if re.match(r"^[a-z][a-z0-9+.-]*:", value) and not re.match(r"^[a-z]:\\", value, re.I):
                scheme = value.split(":")[0]
                found = protocol_registered(scheme)
                how = f"HKCR\\{scheme} protocol registered"
            else:
                found = exe_exists(value)
                how = f"executable exists: {value}"
                if value.lower() == "rundll32.exe" and t["args"]:
                    dll = re.split(r"[ ,]", t["args"][0])[0]
                    if dll.lower().endswith((".dll", ".cpl")):
                        found = found and (SYS32 / dll).exists()
                        how += f" and {dll}"
                if value.lower() == "explorer.exe":
                    how += " (shell target itself not opened)"
        e["found_on_machine"] = found
        e["verification"] = how


def finish(entries):
    # singleton groups carry no information; drop them
    count = Counter(e["group"] for e in entries if e["group"])
    for e in entries:
        if e["group"] and count[e["group"]] < 2:
            e["group"] = None
    return entries


def check(entries):
    ids = Counter(e["id"] for e in entries)
    dup = [i for i, c in ids.items() if c > 1]
    tg = defaultdict(list)
    for e in entries:
        t = e["target"]
        tg[(t["kind"], t["value"].lower(), tuple(t["args"]))].append(e["id"])
    dup_targets = {k: v for k, v in tg.items() if len(v) > 1}
    bad = [e["id"] for e in entries if e["category"] not in CATEGORIES or e["target"]["kind"] not in KINDS]
    if dup or dup_targets or bad:
        sys.exit(f"duplicates ids={dup} targets={dup_targets} bad={bad}")


# ---- Rust table ---------------------------------------------------------------
CATEGORY_RUST = {
    "network": "Network",
    "apps-startup": "AppsAndStartup",
    "power-system": "PowerAndSystem",
    "personal-devices": "PersonalAndDevices",
    "other": "Other",
}
ADMIN_RUST = {"none": "None", "for-changes": "ForChanges", "required": "Required", "unknown": "Unknown"}


def fnv1a64(data):
    h = 0xCBF29CE484222325
    for b in data:
        if b == 0x0D:  # ignore CR so Git's line-ending conversion cannot matter
            continue
        h = ((h ^ b) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def rs(text):
    out = ['"']
    for ch in text:
        if ch in '\\"':
            out.append("\\" + ch)
        elif ch == "\n":
            out.append("\\n")
        elif ord(ch) < 0x20 or ord(ch) == 0x7F:
            out.append("\\u{%x}" % ord(ch))
        else:
            out.append(ch)
    out.append('"')
    return "".join(out)


def rs_opt(text):
    return "None" if text is None else f"Some({rs(text)})"


def rust_target(e):
    t = e["target"]
    kind, value, args = t["kind"], t["value"], t["args"]
    eid = e["id"]
    if kind == "ms-settings":
        return f"T::ms_settings({rs(value)})"
    if kind == "control-panel":
        if not args:
            return f"T::ControlPanelName(ControlPanelName::new({rs(value)}, None))"
        if len(args) == 2 and args[0] == "/page":
            return f"T::ControlPanelName(ControlPanelName::new({rs(value)}, Some({rs(args[1])})))"
        sys.exit(f"{eid}: control-panel args must be [] or ['/page', name], got {args}")
    if kind == "cpl":
        if not args:
            return f"T::Cpl(CplApplet::new({rs(value)}, None))"
        if len(args) == 1 and args[0].startswith(",,"):
            return f"T::Cpl(CplApplet::new({rs(value)}, Some({rs(args[0])})))"
        sys.exit(f"{eid}: cpl args must be [] or [',,N'], got {args}")
    if kind == "msc":
        if args:
            sys.exit(f"{eid}: msc takes no args")
        return f"T::Msc(MscConsole::new({rs(value)}))"
    if kind == "command":
        if re.match(r"^[a-z][a-z0-9-]*:", value):
            if args:
                sys.exit(f"{eid}: a protocol url takes no args")
            return f"T::Protocol(ProtocolUri::new({rs(value)}))"
        lst = ", ".join(rs(a) for a in args)
        return f"T::Program(ProgramCommand::new({rs(value)}, &[{lst}]))"
    sys.exit(f"{eid}: unknown kind {kind}")


def rust_entry(e):
    kw = ", ".join(rs(k) for k in e["keywords"])
    b = e["builds"] or {}
    avail = "V::CheckPresence" if e["found_on_machine"] is False else "V::Always"
    return (
        f"    ix({rs(e['id'])}, {rs(e['title'])}, {rs(e['description'])},\n"
        f"       &[{kw}],\n"
        f"       C::{CATEGORY_RUST[e['category']]}, {rust_target(e)},\n"
        f"       {rs_opt(e['group'])}, A::{ADMIN_RUST[e['admin']]}, {avail}, {b.get('min') or 0}, {b.get('max') or 0}),"
    )


def rust_source():
    raw = OUT.read_bytes()
    doc = json.loads(raw.decode("utf-8"))
    entries = doc["entries"]
    lines = [
        "// @generated by data/build-index.py from data/settings-index.json. Do not edit by hand:",
        "// change data/src/*.psv and run `python data/build-index.py`. A test in op-core fails",
        "// when this file and the JSON disagree.",
        "",
        "use crate::Category as C;",
        "use crate::entry::{AdminNeed as A, Availability as V, SettingTarget as T, ix};",
        "use crate::external::{ControlPanelName, CplApplet, MscConsole, ProgramCommand, ProtocolUri};",
        "use crate::SettingEntry;",
        "",
        f"/// FNV-1a 64 of settings-index.json with carriage returns removed.",
        f"pub const SOURCE_FNV1A64: u64 = 0x{fnv1a64(raw):016x};",
        f"/// Number of entries in the JSON.",
        f"pub const ENTRY_COUNT: usize = {len(entries)};",
        "",
        "pub static ENTRIES: [SettingEntry; ENTRY_COUNT] = [",
    ]
    lines += [rust_entry(e) for e in entries]
    lines += ["];", ""]
    return "\n".join(lines)


def write_rust():
    RUST_OUT.parent.mkdir(parents=True, exist_ok=True)
    RUST_OUT.write_text(rust_source(), encoding="utf-8", newline="\n")
    print(f"wrote {RUST_OUT.relative_to(HERE.parent)}")


def main():
    if "--rust-only" in sys.argv:
        write_rust()
        return
    if "--check" in sys.argv:
        current = RUST_OUT.read_text(encoding="utf-8").replace("\r", "") if RUST_OUT.exists() else ""
        if current != rust_source():
            sys.exit("crates/op-core/src/index/table.rs is stale: run python data/build-index.py --rust-only")
        print("OK")
        return
    entries = load_entries()
    if "--no-probe" not in sys.argv:
        probe(entries)
    else:
        for e in entries:
            e["found_on_machine"], e["verification"] = None, "unverified"
    finish(entries)
    check(entries)
    entries.sort(key=lambda e: (e["target"]["kind"], e["id"]))
    doc = {
        "schema_version": 1,
        "product": "OxidePanel",
        "generated_on_build": None,
        "entries": entries,
    }
    try:
        import winreg
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion") as k:
            doc["generated_on_build"] = int(winreg.QueryValueEx(k, "CurrentBuildNumber")[0])
    except Exception:
        pass
    OUT.write_text(json.dumps(doc, indent=1, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    write_rust()
    print(f"{len(entries)} entries")
    print(dict(Counter(e["target"]["kind"] for e in entries)))
    print(dict(Counter(e["category"] for e in entries)))
    print("found:", dict(Counter(str(e["found_on_machine"]) for e in entries)))
    print("not found:", [e["id"] for e in entries if e["found_on_machine"] is False])


if __name__ == "__main__":
    main()
