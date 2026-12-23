#!/usr/bin/env python3
"""Recoge los textos traducibles y actualiza los catálogos de traducción.

Textos: los @tr("…") de ui/*.slint y los t!("…") / n("…") de src/*.rs.
Escribe lang/yt-mpv.pot y pone al día lang/<idioma>/LC_MESSAGES/yt-mpv.po
(conserva lo traducido y quita lo que ya no se usa).

Uso: python3 lang/update-po.py [idioma nuevo…]
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
LANG = ROOT / "lang"
DOMAIN = "yt-mpv"
LIT = r'"((?:[^"\\]|\\.)*)"'
PATTERNS = {
    "ui": re.compile(r"@tr\(\s*" + LIT),
    "src": re.compile(r"(?:(?<![\w:])(?:t!|n)|i18n::n)\(\s*" + LIT),
}


def collect():
    found = {}
    for folder, pattern in PATTERNS.items():
        for path in sorted((ROOT / folder).glob("*.slint" if folder == "ui" else "*.rs")):
            text = path.read_text()
            cut = text.find("#[cfg(test)]")
            if cut >= 0:
                text = text[:cut]
            for m in pattern.finditer(text):
                line = text.count("\n", 0, m.start()) + 1
                found.setdefault(m.group(1), []).append(f"{folder}/{path.name}:{line}")
    return found


def read_po(path):
    """msgid → msgstr (tal cual, con sus escapes)."""
    entries, current, field = [], None, None
    for raw in path.read_text().splitlines():
        line = raw.strip()
        m = re.match(r'(msgid|msgstr) "(.*)"$', line)
        if m:
            field = m.group(1)
            if field == "msgid":
                current = [m.group(2), ""]
                entries.append(current)
            else:
                current[1] = m.group(2)
        elif line.startswith('"') and current is not None and field:
            current[0 if field == "msgid" else 1] += line[1:-1]
        else:
            field = None
    return {k: v for k, v in entries if k}


def entry(msgid, msgstr, refs):
    out = [f"#: {' '.join(refs[:3])}"]
    if "{" in msgid:
        out.append("#, rust-format")
    out += [f'msgid "{msgid}"', f'msgstr "{msgstr}"', ""]
    return "\n".join(out)


def header(lang):
    lines = ['msgid ""', 'msgstr ""', '"Content-Type: text/plain; charset=UTF-8\\n"']
    if lang:
        lines.append(f'"Language: {lang}\\n"')
    return "\n".join(lines) + "\n\n"


def main():
    found = collect()
    (LANG / f"{DOMAIN}.pot").write_text(header(None) + "\n".join(entry(k, "", v) for k, v in found.items()))
    langs = {p.name for p in LANG.iterdir() if (p / "LC_MESSAGES").is_dir()} | set(sys.argv[1:])
    for lang in sorted(langs):
        path = LANG / lang / "LC_MESSAGES" / f"{DOMAIN}.po"
        old = read_po(path) if path.exists() else {}
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(header(lang) + "\n".join(entry(k, old.get(k, ""), v) for k, v in found.items()))
        missing = sum(1 for k in found if not old.get(k))
        print(f"{lang}: {len(found)} textos, {missing} sin traducir")


if __name__ == "__main__":
    main()
