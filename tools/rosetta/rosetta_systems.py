"""Per-system differences for the ROSETTA research engine: where the games are, which emulator wrapper runs them, how RAM is addressed,
and the wording the model sees. The engine (local_researcher.py, local_experiment.py, rosetta_job.py) is the same for every system;
adding a system means adding a profile here, a disassembler and an emulator wrapper with the md.py interface (run, image, cheat, r8/w8, ram dump).
The Mega Drive profile carries exactly the values the engine always used."""
import copy, json, os

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))   # the research folder this file sits in (tools/..)

PROFILES = {
    'megadrive': dict(id='megadrive', name='Mega Drive', games_dir=None, exts=('.md',), rom_name='game.md',
                      out_dir='megadrive', emu='md', ram_mask=0xFFFF, scan='mdscan.py', cpu='68000', has_auto_leads=True),
    'snes': dict(id='snes', name='Super Nintendo (SNES)', games_dir=None, exts=('.sfc', '.smc'), rom_name='game.sfc',
                 out_dir='snes', emu='snes', ram_mask=0x1FFFF, scan='snesscan.py', cpu='65816', has_auto_leads=False),
}


# Systems that are planned but have no research tools yet (shown as "not supported yet" with the reason).
PLANNED = {'nes': 'not yet', 'mastersystem': 'not yet', 'pcengine': 'not yet', 'amiga': 'not yet', 'psx': 'not yet', 'n64': 'its tools exist separately and are not wired into the Research Centre yet'}


def supported():
    """{system id: (supported, reason)} for the Research Centre. One table: adding a system here (plus its disassembler and emulator wrapper) is all
    the bridge needs; raise BRIDGE_VERSION in rosetta_bridge.py when this table changes."""
    out = {k: (True, '') for k in PROFILES}
    out.update({k: (False, v) for k, v in PLANNED.items() if k not in PROFILES})
    return out


def game_path(gdir, game):
    """The file a job game names: an absolute path as is (the system's games folder may be unset), else a name inside that folder."""
    return game if os.path.isabs(game) else os.path.join(gdir, game)

def games_dir(system):
    """Folder holding this system's game files, from research/game-folders.json ({"snes": "/path"}); None when not set. Bare game names are looked
    up there; a game given as an absolute path (from Blue's library) needs no folder."""
    try: return json.load(open(os.path.join(ROOT, 'research', 'game-folders.json'))).get(system) or None
    except (OSError, ValueError): return None


def profile(system):
    p = dict(PROFILES[system]); p['games_dir'] = games_dir(system)
    return p


_SNES_PROMPT = """You are a careful game archaeologist investigating one Super Nintendo ROM for developer menus, debug modes, level selects,
unused content and leftover test code. There is no automatic branch testing for this system yet: you do the reading and the testing.
How this machine works: the CPU is a 65816. REP/SEP change the accumulator and index width, so after REP #$20 a LDA #imm is 16-bit; pass
m16 or x16 to disassemble when a routine starts in 16-bit mode. ROM is mapped at bank:8000-FFFF (LoROM; the tool tells you the layout),
work RAM is 7E0000-7FFFFF and 0000-1FFF mirrors its first 8 KB, hardware registers are 2100-21FF and 4200-43FF. disassemble takes a CPU
ADDRESS; hexdump, search_text and rom_patches use FILE OFFSETS; search results and references show both.
Techniques that worked on real games (any system):
1. Debug flags: code reads a RAM byte and branches around a debug menu or level select. Find the byte with find_references on the RAM address
   the code loads, write it with ram_writes on the title screen, then press start.
2. Level and room selects: a level-number variable is written by the title or password code; write it in RAM, or change the immediate that sets it.
3. Orphan routines: a routine nothing calls. Point an existing JSR/JSL at it with rom_patches, or write the variables it reads.
4. Button-sequence cheats and passwords compare a short byte table with input; find the table and the comparison, press the buttons.
5. Unused text: strings no pointer reaches. Many SNES games store text in a custom tile order, so search_text may find nothing; then follow
   references and use the picture.
Standard codes can be tested on the untouched ROM: pass Pro Action Replay codes such as 7E0DBE:63 in cheats.
Prove with experiment (same inputs, untouched versus changed; it reports screen difference and memory). A frozen or black screen is not a
result. Disassemble one routine at a time, state a hypothesis (which flag or branch gates the feature), then test it. Never repeat a call.
Hex addresses are copied exactly as printed. A string existing is not a finding; record only what you have seen work, or a lead someone
could follow, and say which."""


def prompt(system, md_prompt):
    return md_prompt if system == 'megadrive' else _SNES_PROMPT


def specs(system, base):
    """The tool list the model sees. Mega Drive: unchanged. Others: same tools, system-specific descriptions and arguments."""
    if system == 'megadrive': return base
    out = copy.deepcopy(base)
    A = {'type': 'string', 'description': 'hexadecimal, e.g. 008000'}
    for t in out:
        f = t['function']
        if f['name'] == 'disassemble':
            f['description'] = '65816 disassembly from a CPU ADDRESS (bank and offset, six hex digits such as 008000). m16/x16 = start in 16-bit accumulator/index mode.'
            f['parameters'] = {'type': 'object', 'properties': {'address': A, 'count': {'type': 'integer'}, 'm16': {'type': 'boolean'}, 'x16': {'type': 'boolean'}},
                               'required': ['address']}
        elif f['name'] == 'find_references':
            f['description'] = ('For a RAM address (7E0000-7FFFFF or 0000-1FFF): code that reads or writes it. For a ROM CPU address: calls, jumps and pointers '
                                'to it. Hits show file offset and CPU address.')
        elif f['name'] == 'hexdump': f['description'] = 'Show ROM bytes at a FILE OFFSET.'
        elif f['name'] == 'search_text': f['description'] = 'Search readable strings in the ROM (regex, case-insensitive). Hits show file offset and CPU address.'
        elif f['name'] == 'experiment':
            f['description'] = ('Run the emulator twice with the same inputs: untouched, then with your changes; compare screens. '
                                'script tokens: w600 (wait 600 frames, 60 per second), start, select, a, b, x, y, l, r, up+a (press), right*60 (hold 60 frames), '
                                'shot (capture; max 4 kept). rom_patches offsets are FILE OFFSETS, hex is the new bytes (EA = NOP). cheats are Pro Action Replay '
                                'codes like 7E0DBE:63. All addresses and RAM values are hexadecimal text; work RAM is 7E0000-7FFFFF.')
    return out


def digest(g):
    """A short, mechanical orientation for systems without an automatic lead finder: header, layout and keyword strings with addresses."""
    import re, snes_dis
    mp = g.map
    lines = [f'ROM layout: {mp["kind"]}{", copier header 512 bytes" if mp["header"] else ""}; internal title {mp["title"]!r}; header checksum {"consistent" if mp["checksum_ok"] else "NOT consistent"}.']
    try:
        reset = int.from_bytes(g.rom[mp['header'] + (0x7FFC if mp['kind'] == 'lorom' else 0xFFFC):][:2], 'little')
        lines.append(f'Reset vector: 00:{reset:04X} (start disassembling the boot code there with disassemble address=00{reset:04X}).')
    except Exception: pass
    key = re.compile(r'debug|test|cheat|level|stage|select|sound|secret|hidden|password|option|mode|map|round|world|area', re.I)
    hits = [f'{o:06X} (cpu {snes_dis.to_cpu(o, mp):06X}) {t[:60]}' for o, t in g.strings if len(t) >= 5 and key.search(t)]
    lines.append(f'{len(hits)} keyword strings' + (':' if hits else '.'))
    lines += hits[:25]
    return '\n'.join(lines)
