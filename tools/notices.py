"""Writes THIRD-PARTY-NOTICES.txt: the licenses of every library inside the released programs.

Run it from the repository's folder after changing dependencies: python tools/notices.py
"""
import json, pathlib, re, subprocess, sys

BUILDS = [("hub", "x86_64-pc-windows-msvc"), ("client", "x86_64-pc-windows-msvc"), ("setup", "x86_64-pc-windows-msvc"),
          ("hub", "x86_64-unknown-linux-gnu"), ("client-linux", "x86_64-unknown-linux-musl")]
NAME = re.compile(r"^(licen[cs]e|copying|copyright|notice|unlicense|ofl|ufl)", re.I)

# Not in the packages themselves; copied from the projects' own repositories.
EXTRA = {n: "egui" for n in ("ecolor", "eframe", "egui", "egui-winit", "egui_glow", "emath", "epaint")} | {"clipboard-win": "clipboard-win", "profiling": "profiling"}


def cargo(*a):
    return subprocess.run(["cargo", *a], check=True, capture_output=True, encoding="utf8").stdout


info = {(p["name"], p["version"]): p for p in json.loads(cargo("metadata", "--format-version", "1", "--locked"))["packages"]}
used = set()
for crate, target in BUILDS:
    tree = cargo("tree", "--locked", "-p", crate, "--target", target, "-e", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}")
    used |= {(m[1], m[2]) for m in re.finditer(r"^(\S+) v(\S+)", tree, re.M)}
used = sorted(k for k in used if info[k]["source"])

texts, missing = {}, []
for k in used:
    root = pathlib.Path(info[k]["manifest_path"]).parent
    files = [f for f in sorted(root.rglob("*")) if f.is_file() and NAME.match(f.name) and f.suffix.lower() not in (".rs", ".h", ".c", ".html", ".json", ".toml")]
    if not files and k[0] in EXTRA:
        files = [pathlib.Path(f"tools/licenses/{EXTRA[k[0]]}.txt")]
    if not files:
        missing.append(k)
    for f in files:
        t = "\n".join(l.rstrip() for l in f.read_text("utf8", "replace").splitlines()).strip()
        # Same words, other line breaks: one copy is enough.
        texts.setdefault(" ".join(t.split()), [t, []])[1].append(k)

for name, f in (("Rust standard library", "rust"), ("musl C library (Linux client)", "musl")):
    texts[name] = [pathlib.Path(f"tools/licenses/{f}.txt").read_text("utf8").strip(), [(name, "")]]

out = ["OneDesk contains the libraries below. Each stays under its own license.", ""]
for k in used:
    p = info[k]
    out.append(f"{k[0]} {k[1]} - {p['license'] or 'see its license file'} - {p['repository'] or 'https://crates.io/crates/' + k[0]}")
if missing:
    out += ["", "These name their license but come without its text. Copyright belongs to their authors:"]
    out += [f"{n} {v} - {info[n, v]['license']} - {', '.join(info[n, v]['authors']) or 'the ' + n + ' authors'}" for n, v in missing]
for t, who in sorted(texts.values(), key=lambda x: x[1][0]):
    out += ["", "=" * 80, ", ".join(dict.fromkeys(f"{n} {v}".strip() for n, v in who)), "=" * 80, "", t]
pathlib.Path("THIRD-PARTY-NOTICES.txt").write_text("\n".join(out) + "\n", "utf8", newline="\n")
print(len(used), "libraries,", len(texts), "license texts, without text:", [f"{n} ({info[n, v]['license']})" for n, v in missing], file=sys.stderr)
