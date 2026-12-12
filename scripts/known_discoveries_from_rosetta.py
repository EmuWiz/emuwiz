#!/usr/bin/env python3
"""Build a private Wizzy "known discoveries" list (version 2) from a ROSETTA collection.

Reads the collection read-only and writes ONE json file (never into the repository:
point --output at the EmuWiz data folder, known-discoveries/index.json). Nothing is
executed or applied: the list is for reading, searching and copying only.

  known_discoveries_from_rosetta.py COLLECTION_DIR --output FILE [--published INDEX.json]

Tiers (kept distinct in the app):
  verified        tested by the collection's owner against the exact game file named
  research_note   a finding from the master catalogue (summary; see the notes)
  lead            unresolved: parked, a dead end, an open lead, nothing found yet
  known_untested  published by others, not tested here (the published index)
"""
import argparse
import hashlib
import json
import re
import sys
from pathlib import Path

TIER_ORDER = {"verified": 0, "research_note": 1, "lead": 2, "known_untested": 3}
SYSTEM_NAMES = {
    "megadrive": "Sega - Mega Drive - Genesis", "mega drive": "Sega - Mega Drive - Genesis",
    "snes": "Nintendo - Super Nintendo Entertainment System",
    "ps1": "Sony - PlayStation", "ps2": "Sony - PlayStation 2",
    "zx-spectrum": "Sinclair - ZX Spectrum", "zx spectrum": "Sinclair - ZX Spectrum",
    "amiga": "Commodore - Amiga", "acorn-archimedes": "Acorn - Archimedes",
}
HEX_RE = re.compile(r"^[0-9a-fA-F]{8,64}$")


def system_name(raw):
    return SYSTEM_NAMES.get(raw.strip().lower(), raw.strip())


def norm(text):
    return re.sub(r"[^a-z0-9]", "", text.lower())


def entry(system, game, tier, kind, title, **extra):
    out = {"system": system, "game": game, "tier": tier, "kind": kind, "title": title.strip(),
           "enabled_by_default": False}
    out.update({k: v for k, v in extra.items() if v not in (None, "", [], {})})
    return out


def parse_header(lines):
    """`# key: value` lines -> ({key: value}, [free comment lines])."""
    meta, free = {}, []
    for line in lines:
        body = line[1:].strip()
        match = re.match(r"^([A-Za-z0-9 ]{2,24}):\s*(.*)$", body)
        if match:
            key = match.group(1).strip().lower()
            meta[key] = (meta[key] + " " + match.group(2)) if key in meta else match.group(2)
        elif body:
            free.append(body)
    return meta, free


def split_rosetta_title(raw):
    """`ROSETTA: Mega Drive, Game (USA), SHA-1 abc` or `ROSETTA: Game, Mega Drive` -> (system, game)."""
    raw = re.sub(r",?\s*SHA-?1\s+[0-9a-fA-F]+\s*$", "", raw.strip())
    for key in sorted(SYSTEM_NAMES, key=len, reverse=True):
        if raw.lower().startswith(key + ","):
            return system_name(key), raw[len(key) + 1:].strip()
        if raw.lower().endswith("," + key) or raw.lower().endswith(", " + key):
            return system_name(key), raw[: raw.lower().rfind(key)].rstrip(", ").strip()
    return "", raw


TESTED_RE = re.compile(r"\b(tested|verified)\b", re.I)
NEGATIVE_RE = re.compile(r"(unverified|untested|not tested|not verified)", re.I)


def from_cht_or_txt(path):
    text = path.read_text(encoding="utf-8", errors="replace")
    lines = text.splitlines()
    head = [ln for ln in lines if ln.startswith("#")]
    meta, free = parse_header(head)
    if not meta and not head:
        return from_plain_txt(path, lines)
    # The newer files: `# ROSETTA: system, game, SHA-1 x`, `# SHA-1 x`, `# SHA-256 x`.
    title_system, title_game, kept = "", "", []
    for line in free:
        m = re.match(r"^ROSETTA:\s*(.*)$", line)
        h = re.match(r"^SHA-?(1|256)[ :]+([0-9a-fA-F]{8,64})\s*$", line)
        if m:
            title_system, title_game = split_rosetta_title(m.group(1))
        elif h:
            meta["sha1" if h.group(1) == "1" else "sha256"] = h.group(2).lower()
        else:
            kept.append(line)
    free = kept
    game = meta.get("game") or title_game or path.stem
    system = system_name(meta.get("system") or title_system or (path.parts[-4] if len(path.parts) > 4 else ""))
    tested = meta.get("tested") or meta.get("core tested") or ""
    claim = " ".join(free + list(meta.values()))
    if not tested and TESTED_RE.search(claim) and not NEGATIVE_RE.search(claim):
        tested = "stated in the file's own notes"
    tier = "verified" if tested else "research_note"
    revision = meta.get("revision", "")
    sha1, sha256 = meta.get("sha1", ""), meta.get("sha256", "")
    notes = [f"{k}: {v}" for k, v in meta.items()
             if k not in {"game", "system", "revision", "sha1", "sha256", "match"}]
    notes += free
    out = []
    ident = dict(revision=revision, sha1=sha1, sha256=sha256, tested=tested)
    if notes:
        out.append(entry(system, game, tier, "instruction", f"{game}: how to use", text="\n".join(notes), **ident))
    cheats = {}
    for line in lines:
        m = re.match(r'^cheat(\d+)_(desc|code)\s*=\s*"?(.*?)"?\s*$', line)
        if m:
            cheats.setdefault(int(m.group(1)), {})[m.group(2)] = m.group(3)
    for index in sorted(cheats):
        c = cheats[index]
        out.append(entry(system, game, tier, "code", c.get("desc") or f"Cheat {index + 1}",
                         native={"format": "retroarch_cht", "code": c.get("code", "")}, **ident,
                         limitations="Shown for reading and copying. To use it, import the .cht file "
                                     "through Cheats: it is installed only for the exact game file."))
    return out


def from_plain_txt(path, lines):
    first = [ln.strip() for ln in lines[:4]]
    system, game = "", path.stem
    if first and "/" in first[0]:
        raw_system, rest = first[0].split("/", 1)
        system, game = system_name(raw_system), re.sub(r",\s*[A-Z]{2,}-[\w -]+$", "", rest.strip())
    sha1 = next((ln.split()[1] for ln in first if ln.upper().startswith("SHA-1")), "")
    sha256 = next((ln.split()[1] for ln in first if ln.upper().startswith("SHA-256")), "")
    body = [ln for ln in lines[3:] if ln.strip()]
    if not body:
        return []
    title = body[0]
    tier = "verified" if "verified" in title.lower() else "research_note"
    return [entry(system, game, tier, "instruction", title, text="\n".join(body[1:]) or title,
                  revision=first[0].split("/", 1)[-1].strip() if first else "", sha1=sha1, sha256=sha256)]


def from_notes_json(path):
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict) or data.get("format") != 1:
        return []
    system, game = system_name(data.get("system", "")), data.get("game", path.stem)
    rev = data.get("revision", {})
    ident = dict(revision=rev.get("name", ""), sha1=rev.get("sha1", ""))
    out = []
    for d in data.get("discoveries", []):
        act = d.get("activate", {})
        lines = []
        for key in ("steps", "codes"):
            for item in act.get(key, []) or []:
                lines.append(item if isinstance(item, str) else json.dumps(item))
        for key in ("note", "file-in-disc", "offset", "expected", "write"):
            if act.get(key):
                lines.append(f"{key}: {act[key]}")
        for key in ("hint", "risks"):
            if d.get(key):
                lines.append(f"{key}: {d[key]}")
        kind = {"buttons": "button_sequence", "memory": "memory", "cheat-codes": "code",
                "patch-copy": "patch"}.get(act.get("kind"), "instruction")
        tested = d.get("tested") or ""
        tier = "verified" if tested else ("lead" if d.get("status") == "unverified_lead" else "research_note")
        out.append(entry(system, game, tier, kind,
                         d.get("reveal") or d.get("rumour") or d.get("id", "Discovery"),
                         text="\n".join(lines), tested=tested, origin=d.get("origin"), **ident))
    return out


def authoritative_sha1(root, cells):
    """The complete SHA-1 for a catalogue row, only from the SHA1 file inside the revision
    folder the row itself names (systems/<system>/<game>/<sha8>/). No folder, no file, or a
    file that does not start with the folder's digits: nothing (the short hash stays partial)."""
    for cell in cells:
        m = re.search(r"(systems/[^\s|`]+?/([0-9a-fA-F]{8}))/", cell + "/")
        if m:
            sha_file = root / m.group(1) / "SHA1"
            try:
                token = sha_file.read_text().split()[0].lower()
            except (OSError, IndexError):
                return ""
            if re.fullmatch(r"[0-9a-f]{40}", token) and token.startswith(m.group(2).lower()):
                return token
    return ""


def from_catalogue_md(path, root=None):
    out = []
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        if not line.startswith("|") or line.startswith("|---") or line.startswith("| Exp"):
            continue
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) < 7:
            continue
        _, system, game, revision, status, headline, leads = cells[:7]
        sha = re.search(r"\b([0-9a-f]{8})\b", revision)
        full_sha1 = authoritative_sha1(root, cells) if root else ""
        ident = dict(system=system_name(system), game=game, revision=revision,
                     sha1=full_sha1 or (sha.group(1) if sha else ""))
        low = status.lower()
        if low.startswith("verified"):
            tier = "verified"
        elif any(w in low for w in ("dead end", "parked", "paused", "not examined", "nothing found", "unverified")):
            tier = "lead"
        else:
            tier = "research_note"
        if "nothing found" in low and headline.startswith("0 finding"):
            continue
        file_name = re.sub(r"\s*[0-9a-f]{8}\s*$", "", revision).strip()
        if "(" not in file_name or norm(file_name)[:6] != norm(game)[:6]:
            file_name = ""
        out.append(entry(ident["system"], game, tier, "note", f"{game}: {status}", file_name=file_name,
                         text=f"{headline}\nOpen leads: {leads}" if leads and leads != "-" else headline,
                         revision=revision, sha1=ident["sha1"], tested=status if tier == "verified" else ""))
    return out


def from_system_notes(root, names_by_hash):
    """LEADS.txt / NOTES.txt / FINDINGS.txt under systems/<system>/<game>/<rev>/: read as written."""
    out = []
    base = root / "systems"
    if not base.is_dir():
        return out
    for path in sorted(base.rglob("*.txt")):
        if path.name.upper() not in {"LEADS.TXT", "NOTES.TXT", "FINDINGS.TXT"}:
            continue
        parts = path.relative_to(base).parts
        rev = next((p for p in parts if re.fullmatch(r"[0-9a-fA-F]{8}", p)), "")
        system = system_name(parts[0])
        game = names_by_hash.get(rev.lower()) or parts[1].replace("-", " ").title()
        body = path.read_text(encoding="utf-8", errors="replace").strip()[:4000]
        if body:
            tier = "lead" if path.name.upper() == "LEADS.TXT" else "research_note"
            out.append(entry(system, game, tier, "note", f"{game}: {path.stem.lower()}", text=body,
                             sha1=rev.lower(), revision=rev))
    return out


def promote_verified(entries, verified_hashes):
    """A finding the master catalogue marks verified for this exact revision hash is verified."""
    for e in entries:
        if e["tier"] == "research_note" and e["kind"] in {"instruction", "code", "button_sequence", "memory"} \
                and e.get("sha1", "")[:8].lower() in verified_hashes:
            e["tier"] = "verified"
            e["tested"] = e.get("tested") or "verified in the master catalogue"
    return entries


PUBLISHED_TIERS = {
    "published_untested": "known_untested",
    "documented_not_verified": "research_note",
    "rediscovered": "research_note",
    "unverified_lead": "lead",
    "unresolved": "lead",
    "verified_in_retroarch": "verified",
    "verified_in_emulator": "verified",
    "verified_in_emulator_partly": "verified",
    "not_reproduced": "lead",
    "blocked": "lead",
}
TEXT_FORMATS = {"button_sequence", "password", "text", "menu_path", "keyboard", "ini_setting"}


MYSTERY_KEYS = ("what_we_know", "attempted", "revision", "next_leads", "solved_by", "contributions")


def clean_text(value):
    """A string or a short list of strings, size-capped; anything else is dropped."""
    if isinstance(value, str):
        return value[:2000]
    if isinstance(value, list):
        return [v[:2000] for v in value if isinstance(v, str)][:16]
    return None


def clean_mystery(block):
    if not isinstance(block, dict):
        return None
    out = {k: clean_text(block.get(k)) for k in MYSTERY_KEYS}
    out = {k: v for k, v in out.items() if v not in (None, "", [])}
    return out or {"what_we_know": ""}


def clean_provenance(block):
    if not isinstance(block, dict) or not isinstance(block.get("class"), str):
        return None
    return {"class": block["class"][:40], "reuse": clean_text(block.get("reuse")) or []}


def launch_with_own_hash(e):
    """The launch block, with the row's own full ROM hash filled in when the
    block omits it. A block whose hash disagrees with the row's is refused
    (no launch block at all): the data is never guessed between."""
    launch = e.get("launch")
    if not isinstance(launch, dict):
        return None
    full = lambda v: v.lower() if isinstance(v, str) and re.fullmatch(r"[0-9a-fA-F]{40}", v) else None
    own, inner = full(e.get("rom_sha1")), full(launch.get("rom_sha1"))
    if own and inner and own != inner:
        return None
    if not inner and own:
        launch = dict(launch, rom_sha1=own)
    return launch


def from_published(path):
    """The v1 hand-over: untested published codes plus researched entries (any status it knows)."""
    out = []
    for e in json.loads(path.read_text(encoding="utf-8")).get("entries", []):
        tier = PUBLISHED_TIERS.get(e.get("status"))
        if not tier:
            continue
        native = e.get("native") or {}
        code, fmt = native.get("code", ""), native.get("format", "")
        lines = [e["activation"]] if e.get("activation") else []
        as_text = bool(code) and fmt in TEXT_FORMATS
        if as_text:
            lines.append(f"{fmt.replace('_', ' ').title()}: {code}")
        source = e.get("source")
        if isinstance(source, dict) and source.get("name"):
            lines.append("Source: " + source["name"] + (f" ({source['url']})" if source.get("url") else ""))
        files = e.get("applies_to_files") or []
        out.append(entry(e["system"], e["game"], tier,
                         "code" if code and not as_text else ("instruction" if as_text else "note"),
                         e.get("title", ""), category=e.get("category"),
                         native=native if code and not as_text else None,
                         text="\n".join(lines), limitations=e.get("limitations"),
                         identity_note=e.get("identity_note"),
                         revision=e.get("source_region_or_version") if e.get("source_region_or_version") != "not stated" else "",
                         file_name=files[0] if len(files) == 1 else "",
                         sha1=e.get("rom_sha1") or (e.get("launch") or {}).get("rom_sha1"),
                         tested=(e.get("launch") or {}).get("verified_with")
                         or ("verified in the emulator core" if tier == "verified" else ""),
                         status=e.get("status") if tier == "verified" else None,
                         evidence=[n for n in (e.get("evidence") or []) if isinstance(n, str)],
                         origin_id=e.get("id"),
                         loading=e.get("loading"), exploration=e.get("exploration"),
                         launch=launch_with_own_hash(e),
                         rank=e.get("rank") if isinstance(e.get("rank"), (int, float)) else None,
                         compat_issue=clean_text(e.get("compat_issue")) if isinstance(e.get("compat_issue"), str) else None,
                         mystery=clean_mystery(e.get("mystery")) if "mystery" in e else None,
                         provenance=clean_provenance(e.get("provenance"))))
    return out


def collect(root, published):
    found = []
    disc = root / "discoveries"
    for path in sorted(disc.rglob("*")):
        rel = path.relative_to(disc).parts
        if not path.is_file() or rel[0] in {"export", "published"} or path.name in {"README.md", "FORMAT-NOTES.md"}:
            continue
        try:
            if path.suffix in (".cht", ".txt"):
                found += from_cht_or_txt(path)
            elif path.suffix == ".json" and rel[0] != "catalogue":
                found += from_notes_json(path)
        except (OSError, ValueError, KeyError, AttributeError, TypeError) as error:
            print(f"skipped {path}: {error}", file=sys.stderr)
    names, verified = {}, set()
    if (root / "CATALOGUE.md").is_file():
        rows = from_catalogue_md(root / "CATALOGUE.md", root)
        for row in rows:
            if row.get("sha1"):
                # Consumers (system-notes folders, promote_verified) identify a revision by its 8-digit prefix, so key by the
                # prefix even when the row now carries a complete SHA-1 from its SHA1 file.
                key = row["sha1"].lower()[:8]
                names.setdefault(key, row["game"])
                if row["tier"] == "verified":
                    verified.add(key)
        found += rows
    found += from_system_notes(root, names)
    found = promote_verified(found, verified)
    if published and published.is_file():
        found += from_published(published)
    return found


def dedupe(entries):
    """Drop only exact repeats (same system, game, revision, kind, title, text/code)."""
    seen, out, ids = {}, [], set()
    for e in sorted(entries, key=lambda x: TIER_ORDER[x["tier"]]):
        key = (norm(e["system"]), norm(e["game"]), e.get("sha1", "")[:8], e["kind"], norm(e["title"]),
               norm(e.get("text", "") + (e.get("native") or {}).get("code", "")))
        if key in seen:
            continue
        seen[key] = True
        # A published entry keeps its own id (its evidence/<id>/ folder is named
        # by it); anything else, or a repeated or unsafe id, gets a derived one.
        origin = e.pop("origin_id", None)
        keep = (isinstance(origin, str) and re.fullmatch(r"[A-Za-z0-9_.-]{1,64}", origin)
                and origin not in (".", "..") and origin not in ids)
        e["id"] = origin if keep else hashlib.sha256("|".join(map(str, key)).encode()).hexdigest()[:12]
        ids.add(e["id"])
        out.append(e)
    return out


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("collection", type=Path)
    ap.add_argument("--output", type=Path, required=True)
    ap.add_argument("--published", type=Path, help="published index.json (the untested entries)")
    args = ap.parse_args(argv)
    published = args.published or args.collection / "discoveries" / "export" / "index.json"
    entries = dedupe(collect(args.collection, published))
    if args.output.exists():
        sys.exit(f"{args.output} exists; refusing to overwrite (move it away first)")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps({"version": 2, "entries": entries}, ensure_ascii=False))
    counts = {}
    for e in entries:
        counts[e["tier"]] = counts.get(e["tier"], 0) + 1
    print(json.dumps({"entries": len(entries), "tiers": counts}))


if __name__ == "__main__":
    main()
