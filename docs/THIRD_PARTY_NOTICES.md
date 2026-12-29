# Third-party notices (binary distributions)

EmuWiz itself is MIT licensed (see `LICENSE`). Release binaries that statically
include the crates below must ship their licence text.

| Component | Version | Licence | Used for |
| --- | --- | --- | --- |
| `rars` | 0.10.2 (exact pin) | Apache-2.0 (`COPYING` in the crate) | In-process, read-only RAR 1.3-7 reading for CBR manuals (`manual_document::rar_pages`). Built with default features off: no encryption, writer, recovery or threading code is compiled into the product. Its only normal dependencies are `aho-corasick` (MIT OR Unlicense) and `memchr` (MIT OR Unlicense). |
| [`codebreaker`](https://github.com/mlafeldt/codebreaker-rs) | 0.4.0 (exact pin) | MIT OR Apache-2.0 (used under MIT) | Preview-only decryption of PS2 CodeBreaker code lines (`ps2_codebreaker`). `no_std`; its only dependency is `bytemuck`, already in the build. Copyright (c) Mathias Lafeldt. |

Apache-2.0 requires that the licence text accompany redistributed binaries and
that any upstream NOTICE file be carried along; `rars` 0.10.2 ships `COPYING`
and no separate NOTICE file.

The CodeBreaker cipher implementation is by **Mathias Lafeldt**.
`codebreaker-rs`: Copyright (c) Mathias Lafeldt, licensed under
MIT OR Apache-2.0; EmuWiz uses it under MIT. Repository:
https://github.com/mlafeldt/codebreaker-rs. Preserve the upstream MIT licence
text in binary distributions.

Its original C implementation, used only as a differential-test reference,
is [cb2util](https://github.com/mlafeldt/cb2util),
Copyright (C) 2006-2013 Mathias Lafeldt, MIT licensed. The test reference is
not linked into EmuWiz.

## game-tools-collection (Save Editor field tables)

The Nintendo 64, Super Nintendo, Game Boy, Game Boy Color and Game Boy Advance
game definitions in `crates/archivefs-core/src/save_editor/games_*.rs` contain
field names, offsets and checksum rules ported from
[game-tools-collection](https://github.com/RyudoSynbios/game-tools-collection)
(commit `ea24938c403e5e6b54a14d701b791f654080faa5`). No artwork, ROM tools or
other assets were taken; its sample saves were used only to test locally and
are not part of EmuWiz. Its licence:

```text
The MIT License (MIT)

Copyright (c) 2024 RyudoSynbios

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
```

## libretro-database (optional catalogue lists, downloaded on request or by an opt-out setting)

EmuWiz does not ship or bundle these files. It downloads per-system lists from the `redump`,
`tosec` and `no-intro` folders of `https://raw.githubusercontent.com/libretro/libretro-database/master/metadat/`
(HTTPS only, fixed file names) and stores them on that person's computer. This happens in two ways:

- On the person's own press: "Add the libretro lists" on the Catalogues page downloads the lists
  the person ticked, after a preview and a confirmation. These can include Redump lists.
- By itself, while "Add compatible catalogues automatically" is on (it is on unless the person
  switched it off): EmuWiz may add a list from the TOSEC or No-Intro folder for a system the
  person owns, when the list names the file formats the person's files of that system have (for
  example the Sharp X68000 list). Each such addition is reported and can be undone. Lists from the
  Redump folder are never downloaded this way.

- Source: libretro-database, https://github.com/libretro/libretro-database
- Licence: Creative Commons Attribution-ShareAlike 4.0 (CC-BY-SA-4.0),
  https://creativecommons.org/licenses/by-sa/4.0/
- In-app attribution: "libretro-database, CC-BY-SA-4.0" with a link, shown in the card.
- The lists are a community snapshot of Redump data. They are kept separate from official
  Redump data, labelled "via libretro (snapshot of Redump data, not Redump-verified)", and may
  lag behind Redump. EmuWiz never downloads from redump.org game lists automatically.

## Orbis (layout of PlayStation 4 packages)

The places of the entry table and of the stored checksums in
`crates/archivefs-core/src/ps4_package.rs` follow Orbis,
https://github.com/Antti/orbis (commit 21aa0899), MIT OR Apache-2.0; EmuWiz uses it under MIT.
No key and no decryption code of Orbis is part of EmuWiz.

```
MIT License

Copyright (c) 2026 videobitva

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
